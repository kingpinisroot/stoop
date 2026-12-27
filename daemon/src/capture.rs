//! Picture stream over PipeWire. It lives exactly as long as the portal session.
//!
//! Only formats without DMA-BUF modifiers are offered. Mutter then delivers MemFd buffers; DMA-BUF
//! is error-prone on NVIDIA without explicit sync (Mutter #5119).

use std::{
    os::fd::OwnedFd,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::future::select_all;
use jpeg_encoder::{ColorType, Encoder};
use pipewire as pw;
use pw::spa::{
    buffer::{
        ChunkFlags,
        meta::{MetaVideoCrop, Metadata},
    },
    param::{
        ParamType,
        format::{FormatProperties, MediaSubtype, MediaType},
        video::{VideoFormat, VideoInfoRaw},
    },
    pod::{Pod, Property, Value, object, property, serialize::PodSerializer},
    utils::{Direction, Fraction, Id, Rectangle, SpaTypes},
};
use tokio::{
    sync::watch,
    task::{JoinHandle as Work, spawn_blocking},
    time::timeout,
};

use crate::{kill::Kill, log};

const MAX_FPS: u32 = 30;
/// If only so few pixels change from one picture to the next, the picture counts as calm.
/// Otherwise a blinking text cursor alone would hold up every screenshot.
const CALM_PIXELS: usize = 600;
/// Even a picture that has been calm for long enough waits this long, unless an input came before: a little more
/// than one frame, so that what just started to move, like a window that minimizes, is still noticed.
const GRACE: Duration = Duration::from_millis(40);
/// Color of the marker (`COLOR` in ui/src/marker.rs), how far a channel may be off after scaling, how many such pixels
/// are not chance, and how far from its center they can be on a dense screen
const MARKER: [u8; 3] = [0xB0, 0x5C, 0xF0];
const OFF: u8 = 6;
const MARKED: usize = 20;
const MARKER_REACH: u32 = 60;
/// The marker is gone from the screen before anybody asks, only the stream lags behind. After this time it is
/// something else in the same color.
const LAG: Duration = Duration::from_millis(700);

/// The newest pictures of all streams, side by side from left to right.
#[derive(Clone)]
pub struct View(Vec<Arc<Frame>>);

impl View {
    pub fn size(&self) -> (u32, u32) {
        (self.0.iter().map(|frame| frame.width).sum(), self.0.iter().map(|frame| frame.height).max().unwrap_or(0))
    }

    /// Where the picture of each stream is, in pixels: left edge, width and height.
    pub fn areas(&self) -> impl Iterator<Item = (u32, u32, u32)> {
        self.0.iter().scan(0, |right, frame| {
            let left = *right;
            *right += frame.width;
            Some((left, frame.width, frame.height))
        })
    }

    /// The number of the stream under a pixel, and the place in its own picture. Below a smaller one there is nothing.
    #[cfg(feature = "input")]
    pub fn find(&self, x: f64, y: f64) -> Option<(usize, f64, f64)> {
        self.areas().enumerate().find_map(|(stream, (left, width, height))| {
            let x = x - f64::from(left);
            ((0.0..f64::from(width)).contains(&x) && (0.0..f64::from(height)).contains(&y)).then_some((stream, x, y))
        })
    }

    /// The number of the stream and the fractions of its area on the desktop, for the center of a pixel.
    #[cfg(feature = "input")]
    pub fn spot(&self, x: f64, y: f64) -> Option<(usize, f64, f64)> {
        let (stream, x, y) = self.find(x, y)?;
        let frame = &self.0[stream];
        let at = |at: f64, start: u32, size: u32| (at + f64::from(start) + 0.5) / f64::from(size);
        Some(match &frame.window {
            None => (stream, at(x, 0, frame.width), at(y, 0, frame.height)),
            // Its shadow and its round corners belong to the picture, but behind them is another window.
            Some(_) if frame.data[(y as usize * frame.width as usize + x as usize) * 4 + 3] < 128 => return None,
            Some(window) => (stream, at(x, window.x, window.of.0), at(y, window.y, window.of.1)),
        })
    }

    /// The 120x60 pixels around a point, less at the edge of its picture.
    #[cfg(feature = "input")]
    pub fn around(&self, x: f64, y: f64) -> Vec<[u8; 4]> {
        self.find(x, y).map(|(stream, x, y)| self.0[stream].around(x as u32, y as u32)).unwrap_or_default()
    }

    fn calm_since(&self) -> Instant {
        self.0.iter().map(|frame| frame.calm_since).max().expect("there is at least one stream")
    }

    /// Whether the control center still shows its marker around one of these pixels.
    fn is_marked(&self, spots: &[(f64, f64)]) -> bool {
        spots.iter().any(|&(x, y)| {
            let found = self.areas().zip(&self.0).find(|((left, width, _), _)| (f64::from(*left)..f64::from(left + width)).contains(&x));
            found.is_some_and(|((left, ..), frame)| frame.is_marked(x as u32 - left, y as u32))
        })
    }

    fn is_same(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).all(|(a, b)| Arc::ptr_eq(a, b))
    }

    /// One picture of everything. With a single stream that is its own, without a copy.
    fn whole(&self) -> Arc<Frame> {
        let [first, _, ..] = &self.0[..] else { return self.0[0].clone() };
        let (width, height) = self.size();
        let mut data = vec![0; width as usize * height as usize * 4];
        for (frame, (left, ..)) in self.0.iter().zip(self.areas()) {
            let (row, left) = (frame.width as usize * 4, left as usize * 4);
            for (to, from) in data.chunks_exact_mut(width as usize * 4).zip(frame.data.chunks_exact(row)) {
                let to = &mut to[left..left + row];
                to.copy_from_slice(from);
                if frame.color != first.color {
                    to.as_chunks_mut::<4>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
                }
            }
        }
        Arc::new(Frame { calm_since: self.calm_since(), width, height, color: first.color, data, window: None })
    }
}

pub struct Frame {
    /// Since when nothing notable has moved.
    calm_since: Instant,
    pub width: u32,
    pub height: u32,
    color: ColorType,
    data: Vec<u8>,
    /// Only for a window: which part of the stream it is.
    #[cfg_attr(not(feature = "input"), expect(dead_code))]
    window: Option<Cut>,
}

/// GNOME streams a window in a corner of an area as big as the screen. What lies next to it is not the window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cut {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    /// Size of the whole area
    of: (u32, u32),
}

impl Cut {
    fn new(crop: Option<&MetaVideoCrop>, of: (u32, u32)) -> Option<Self> {
        let region = crop?.meta_region();
        let (at, size) = (region.position(), region.size());
        let (x, y) = (u32::try_from(at.x).ok()?, u32::try_from(at.y).ok()?);
        Self::within(x, y, size.width, size.height, of)
    }

    fn within(x: u32, y: u32, width: u32, height: u32, of: (u32, u32)) -> Option<Self> {
        // While a window grows, its stream may still be too small for it.
        let (width, height) = (width.min(of.0.checked_sub(x)?), height.min(of.1.checked_sub(y)?));
        (width > 0 && height > 0).then_some(Self { x, y, width, height, of })
    }
}

impl Frame {
    /// The picture as JPEG with at most this many pixels, plus its width and height.
    pub fn jpeg(&self, quality: u8, max_pixels: u32) -> Result<(Vec<u8>, u32, u32), String> {
        let (width, height) = fit(self.width, self.height, max_pixels);
        let small;
        let data = if (width, height) == (self.width, self.height) {
            &self.data
        } else {
            small = shrink(&self.data, (self.width as usize, self.height as usize), (width as usize, height as usize));
            &small
        };
        let mut out = Vec::with_capacity(data.len() / 12);
        Encoder::new(&mut out, quality).encode(data, width as u16, height as u16, self.color).map_err(|e| e.to_string())?;
        Ok((out, width, height))
    }

    fn is_marked(&self, x: u32, y: u32) -> bool {
        let rows = y.saturating_sub(MARKER_REACH)..(y + MARKER_REACH).min(self.height);
        let (from, to) = (x.saturating_sub(MARKER_REACH).min(self.width), (x + MARKER_REACH).min(self.width));
        let [r, g, b] = MARKER;
        let marker = if self.color == ColorType::Bgra { [b, g, r] } else { MARKER };
        let is_marker = |pixel: &&[u8; 4]| pixel.iter().zip(marker).all(|(a, b)| a.abs_diff(b) <= OFF);
        let pixels = self.data.as_chunks::<4>().0;
        let row = |row| &pixels[(row * self.width + from) as usize..(row * self.width + to) as usize];
        rows.flat_map(row).filter(is_marker).take(MARKED).count() == MARKED
    }

    /// The 120x60 pixels around a point, less at the edge of the picture.
    #[cfg(feature = "input")]
    pub fn around(&self, x: u32, y: u32) -> Vec<[u8; 4]> {
        let rows = y.saturating_sub(30)..(y + 30).min(self.height);
        let (from, to) = (x.saturating_sub(60), (x + 60).min(self.width));
        let pixels = self.data.as_chunks::<4>().0;
        rows.flat_map(|row| &pixels[(row * self.width + from) as usize..(row * self.width + to) as usize]).copied().collect()
    }
}

/// The largest size in the same aspect ratio with at most `max_pixels`. It never enlarges.
fn fit(width: u32, height: u32, max_pixels: u32) -> (u32, u32) {
    let scale = (f64::from(max_pixels) / (f64::from(width) * f64::from(height))).sqrt();
    if scale >= 1.0 {
        return (width, height);
    }
    let side = |size: u32| ((f64::from(size) * scale).round() as u32).max(1);
    (side(width), side(height))
}

/// Shrinks a picture with four bytes per pixel. Each new pixel is the average of the area it
/// covers. Dropping pixels would tear apart thin text.
fn shrink(data: &[u8], (width, height): (usize, usize), (to_width, to_height): (usize, usize)) -> Vec<u8> {
    let (columns, rows) = (shares(width, to_width), shares(height, to_height));
    let mut out = Vec::with_capacity(to_width * to_height * 4);
    let mut sums = vec![0u16; width * 4];
    for (first, weights) in rows {
        sums.fill(0);
        for (row, &weight) in data.chunks_exact(width * 4).skip(first).zip(&weights) {
            for (sum, &byte) in sums.iter_mut().zip(row) {
                *sum += u16::from(byte) * weight;
            }
        }
        let pixels = sums.as_chunks::<4>().0;
        for (first, weights) in &columns {
            let mut sum = [1u32 << 15; 4];
            for (pixel, &weight) in pixels[*first..].iter().zip(weights) {
                for (sum, &part) in sum.iter_mut().zip(pixel) {
                    *sum += u32::from(part) * u32::from(weight);
                }
            }
            out.extend(sum.map(|sum| (sum >> 16) as u8));
        }
    }
    out
}

/// For each new pixel of an axis: the first old pixel under it and how much it and the following ones contribute.
/// The shares always add up to 256, otherwise the picture would get lighter or darker.
fn shares(from: usize, to: usize) -> Vec<(usize, Vec<u16>)> {
    let share = |new: usize| {
        // In units of 1/to of an old pixel, so everything works out in integers.
        let (start, end) = (new * from, (new + 1) * from);
        let old = start / to..end.div_ceil(to);
        let covered = |until: usize| ((until * to).clamp(start, end) - start) * 256 / from;
        (old.start, old.map(|i| (covered(i + 1) - covered(i)) as u16).collect())
    };
    (0..to).map(share).collect()
}

/// Whether two cutouts show something different. One percent difference is still allowed, for example
/// for a blinking text cursor.
#[cfg(feature = "input")]
pub fn differs(before: &[[u8; 4]], now: &[[u8; 4]]) -> bool {
    before.len() != now.len() || before.iter().zip(now).filter(|(a, b)| a != b).count() * 100 > before.len()
}

/// Largest number of pixels and JPEG quality.
#[derive(Clone, Copy)]
pub struct Size {
    pub max_pixels: u32,
    pub quality: u8,
}

/// JPEG as Base64, its width and height.
type Encoded = Result<(String, u32, u32), String>;

fn encode(view: View, size: Size) -> Work<Encoded> {
    spawn_blocking(move || {
        let (jpeg, width, height) = view.whole().jpeg(size.quality, size.max_pixels)?;
        Ok((STANDARD.encode(jpeg), width, height))
    })
}

/// A screenshot whose picture may still be encoding.
pub struct Shot {
    pub view: View,
    /// Whether nothing moved anymore.
    pub settled: bool,
    pub encoded: Work<Encoded>,
}

/// How long a screenshot waits for a calm picture.
pub struct Wait {
    pub calm: Duration,
    pub react: Duration,
    pub max: Duration,
    /// There was a marker around these pixels. It must not be in the picture.
    pub marks: Vec<(f64, f64)>,
}

type Frames = watch::Sender<Option<Arc<Frame>>>;

/// The streams of a session. All of them live and end together.
pub struct Capture(Vec<Stream>);

struct Stream {
    frames: watch::Receiver<Option<Arc<Frame>>>,
    quit: pw::channel::Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Stream {
    fn start(fd: OwnedFd, node: u32, is_window: bool) -> Result<Self, String> {
        let (tx, frames) = watch::channel(None);
        let (quit, quit_rx) = pw::channel::channel();
        let thread = std::thread::Builder::new()
            .name("stoopd-pipewire".into())
            .spawn(move || {
                if let Err(e) = run(fd, node, is_window, tx, quit_rx) {
                    log!("PipeWire: {e}");
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { frames, quit, thread: Mutex::new(Some(thread)) })
    }
}

impl Capture {
    /// Starts all streams, each with its own connection and node, and waits for the first picture of each.
    /// For a window, no picture counts without its exact place in the stream.
    pub async fn start(nodes: Vec<(OwnedFd, u32)>, is_window: bool, kill: Kill) -> Result<Self, String> {
        // If one of them does not start, the ones before it end with this.
        let mut capture = Self(Vec::new());
        for (fd, node) in nodes {
            capture.0.push(Stream::start(fd, node, is_window)?);
        }
        tokio::spawn({
            let (quits, ended) = (capture.0.iter().map(|stream| stream.quit.clone()).collect::<Vec<_>>(), capture.ended());
            async move {
                tokio::select! { _ = kill.wait() => {}, _ = ended => {} }
                // Also when only one of them broke: the others must not go on alone.
                for quit in quits {
                    let _ = quit.send(());
                }
            }
        });
        let first = async {
            for stream in &capture.0 {
                let mut frames = stream.frames.clone();
                frames.wait_for(Option::is_some).await.map_err(|_| "the PipeWire stream ended before the first frame")?;
            }
            Ok(())
        };
        let ready = timeout(Duration::from_secs(5), first).await.unwrap_or(Err("no frame within 5 s"));
        if let Err(why) = ready {
            capture.stop().await;
            return Err(why.into());
        }
        Ok(capture)
    }

    /// A stream without PipeWire. `work` is what its thread does until it ends.
    #[cfg(all(test, feature = "input"))]
    pub fn fake(work: impl FnOnce() + Send + 'static) -> Self {
        let thread = Mutex::new(Some(std::thread::spawn(work)));
        Self(vec![Stream { frames: watch::channel(None).1, quit: pw::channel::channel().0, thread }])
    }

    /// Two gray screens of 100x100 pixels side by side. They live as long as the second value.
    #[cfg(all(test, feature = "input"))]
    pub fn still() -> (Self, impl Send + Sync + 'static) {
        let frame =
            || Frame { calm_since: Instant::now(), width: 100, height: 100, color: ColorType::Bgra, data: vec![90; 40_000], window: None };
        let screens = [(); 2].map(|_| watch::channel(Some(Arc::new(frame()))));
        let stream =
            |frames: &watch::Receiver<_>| Stream { frames: frames.clone(), quit: pw::channel::channel().0, thread: Mutex::default() };
        (Self(screens.iter().map(|(_, frames)| stream(frames)).collect()), screens)
    }

    /// Returns as soon as one of the picture streams ends.
    pub fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        let ends = self.0.iter().map(|stream| {
            let mut frames = stream.frames.clone();
            Box::pin(async move { while frames.changed().await.is_ok() {} })
        });
        let ends = select_all(ends.collect::<Vec<_>>());
        async move { drop(ends.await) }
    }

    /// What is on the screen right now, calm or not.
    pub fn view(&self) -> Option<View> {
        self.0.iter().map(|stream| stream.frames.borrow().clone()).collect::<Option<_>>().map(View)
    }

    /// Newest picture, once nothing has moved for `calm`. The second value says whether that happened
    /// before `max`. Without input, the time before this call counts too, except for [`GRACE`]. If input came
    /// before, something must have changed since then or `react` must have passed. Otherwise the picture
    /// sometimes still showed the state before the click.
    #[cfg(any(feature = "input", test))]
    pub async fn frame(&self, input: Option<Instant>, wait: &Wait) -> Result<(View, bool), String> {
        self.settle(input, wait, |_| {}).await
    }

    /// Like `frame`, but the picture is encoded while the rest of the calm time still runs. If something moves
    /// after all, that work is lost and the new picture is encoded.
    pub async fn shot(&self, input: Option<Instant>, wait: &Wait, size: Size) -> Result<Shot, String> {
        let mut early = None;
        let (view, settled) = self.settle(input, wait, |view| early = Some((view.clone(), encode(view.clone(), size)))).await?;
        let encoded = match early {
            Some((same, encoded)) if same.is_same(&view) => encoded,
            _ => encode(view.clone(), size),
        };
        Ok(Shot { view, settled, encoded })
    }

    /// Calls `likely` at most once, with the picture that will probably be the result. That is after half of the
    /// calm time: right after a click the first change is rarely the last one, and half is enough to encode.
    async fn settle(&self, input: Option<Instant>, wait: &Wait, likely: impl FnOnce(&View)) -> Result<(View, bool), String> {
        let mut streams: Vec<_> = self.0.iter().map(|stream| stream.frames.clone()).collect();
        let start = Instant::now();
        let mut likely = Some(likely);
        loop {
            let now = streams.iter_mut().map(|frames| frames.borrow_and_update().clone());
            let view = View(now.collect::<Option<_>>().ok_or("no frame yet")?);
            // All of them have to be calm, but one is enough for a reaction.
            let calm_since = view.calm_since();
            let calm_at = match input {
                Some(_) => calm_since.max(start) + wait.calm,
                None => (calm_since + wait.calm).max(start + GRACE.min(wait.calm)),
            };
            let react_at = input.filter(|at| calm_since < *at).map(|at| at + wait.react);
            let ready_at = react_at.map_or(calm_at, |at| at.max(calm_at));
            // The picture itself says it best. How long GNOME takes until it is in the stream depends on the computer.
            let clean_at = view.is_marked(&wait.marks).then_some(start + LAG);
            let ready_at = clean_at.map_or(ready_at, |at| at.max(ready_at));
            let end = clean_at.map_or(start + wait.max, |at| at.max(start + wait.max));
            let now = Instant::now();
            if now >= ready_at {
                return Ok((view, true));
            }
            if now >= end {
                return Ok((view, false));
            }
            // Without a reaction to the input yet, this is hardly the final picture.
            let likely_at = calm_at - wait.calm / 2;
            let likely_at = clean_at.map_or(likely_at, |at| at.max(likely_at));
            let is_due = react_at.is_none() && now >= likely_at;
            if let Some(likely) = likely.take_if(|_| is_due) {
                likely(&view);
            }
            let next = if likely.is_some() && react_at.is_none() { likely_at } else { ready_at };
            let changed = select_all(streams.iter_mut().map(|frames| Box::pin(frames.changed())));
            if let Ok((Err(_), ..)) = timeout(next.min(end).saturating_duration_since(now), changed).await {
                return Err("the video stream has ended".into());
            }
        }
    }

    pub async fn stop(&self) {
        for stream in &self.0 {
            let _ = stream.quit.send(());
        }
        for stream in &self.0 {
            let thread = stream.thread.lock().unwrap().take();
            if let Some(thread) = thread {
                let _ = spawn_blocking(move || thread.join()).await;
            }
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.quit.send(());
    }
}

fn run(fd: OwnedFd, node: u32, is_window: bool, frames: Frames, quit: pw::channel::Receiver<()>) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_fd_rc(fd, None)?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "stoopd",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
            // Never fall back to a webcam when the screen node disappears.
            "node.dont-fallback" => "true",
            "node.dont-reconnect" => "true",
        },
    )?;

    // The order matters: the listener must be dropped before the stream (pipewire-rs #123).
    // Rust drops local variables in reverse order, so it sits below.
    let mut spare = Vec::new();
    let _listener = stream
        .add_local_listener_with_user_data(VideoInfoRaw::default())
        .state_changed({
            let mainloop = mainloop.clone();
            move |_, _, old, new| {
                log!("PipeWire: {old:?} -> {new:?}");
                if matches!(new, pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected) {
                    mainloop.quit();
                }
            }
        })
        .param_changed(move |stream, format, id, param| {
            if let Some(param) = param.filter(|_| id == ParamType::Format.as_raw())
                && format.parse(param).is_ok()
            {
                let (size, max) = (format.size(), format.max_framerate());
                log!("PipeWire: {:?} {}x{}, at most {}/{} fps", format.format(), size.width, size.height, max.num, max.denom);
                let crop = wanted_crop();
                if is_window && let Err(e) = stream.update_params(&mut [Pod::from_bytes(&crop).expect("our own request is valid")]) {
                    log!("PipeWire: {e}");
                }
            }
        })
        .process(move |stream, format| {
            // Only the newest picture counts, older ones are returned right away when overwritten.
            let mut newest = None;
            while let Some(buffer) = stream.dequeue_buffer() {
                newest = Some(buffer);
            }
            let Some(mut buffer) = newest else { return };
            let size = format.size();
            let window = Cut::new(buffer.find_meta(), (size.width, size.height));
            if is_window && window.is_none() {
                log!("PipeWire: no picture, because GNOME did not say where the window is in it");
                return;
            }
            if let Some(data) = buffer.datas_mut().first_mut() {
                store(data, format, window.filter(|_| is_window), &frames, &mut spare);
            }
        })
        .register()?;

    let _quit = quit.attach(mainloop.loop_(), {
        let mainloop = mainloop.clone();
        move |()| mainloop.quit()
    });

    let format = offered_format();
    let mut params = [Pod::from_bytes(&format).expect("our own format is valid")];
    stream.connect(
        Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::DONT_RECONNECT,
        &mut params,
    )?;
    mainloop.run();
    stream.disconnect()
}

/// `spare` is the memory of the second-to-last picture, so not every picture requests 6 MB anew.
fn store(data: &mut pw::spa::buffer::Data, format: &VideoInfoRaw, window: Option<Cut>, frames: &Frames, spare: &mut Vec<u8>) {
    let kind = data.type_();
    let chunk = data.chunk();
    let (offset, stride) = (chunk.offset() as usize, chunk.stride() as usize);
    if chunk.size() == 0 || chunk.flags().contains(ChunkFlags::CORRUPTED) {
        return;
    }
    let color = match format.format() {
        VideoFormat::BGRx | VideoFormat::BGRA => ColorType::Bgra,
        VideoFormat::RGBx | VideoFormat::RGBA => ColorType::Rgba,
        _ => return,
    };
    let (width, height) = (format.size().width, format.size().height);
    let (row, rows) = (width as usize * 4, height as usize);
    let Some(bytes) = data.data() else { return };
    if row == 0 || rows == 0 || stride < row || bytes.len() < offset + stride * (rows - 1) + row {
        return;
    }
    let mut pixels = std::mem::take(spare);
    pixels.clear();
    let Cut { x, y, width, height, .. } = window.unwrap_or(Cut { x: 0, y: 0, width, height, of: (width, height) });
    let (left, row) = (x as usize * 4, width as usize * 4);
    pixels.reserve_exact(row * height as usize);
    for line in bytes[offset..].chunks(stride).take(rows).skip(y as usize).take(height as usize) {
        pixels.extend_from_slice(&line[left..left + row]);
    }
    let now = Instant::now();
    let calm_since = match &*frames.borrow() {
        Some(last) if is_calm(&last.data, &pixels, row) => last.calm_since,
        _ => now,
    };
    let old = frames.send_replace(Some(Arc::new(Frame { calm_since, width, height, color, data: pixels, window })));
    match old {
        // If someone is still reading the old picture, the next frame allocates new memory.
        Some(old) => *spare = Arc::try_unwrap(old).map(|f| f.data).unwrap_or_default(),
        None => log!("PipeWire: first frame, buffer {kind:?}"),
    }
}

fn is_calm(before: &[u8], now: &[u8], row: usize) -> bool {
    if before.len() != now.len() {
        return false;
    }
    let mut changed = 0;
    for (a, b) in before.chunks_exact(row).zip(now.chunks_exact(row)).filter(|(a, b)| a != b) {
        changed += a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
        if changed > CALM_PIXELS {
            return false;
        }
    }
    true
}

/// Asks for the place of the window in the stream together with every picture.
fn wanted_crop() -> Vec<u8> {
    let crop = object!(
        SpaTypes::ObjectParamMeta,
        ParamType::Meta,
        Property::new(pw::spa::sys::SPA_PARAM_META_type, Value::Id(Id(MetaVideoCrop::META_TYPE))),
        Property::new(pw::spa::sys::SPA_PARAM_META_size, Value::Int(size_of::<MetaVideoCrop>() as i32)),
    );
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(crop)).expect("the request can be serialized").0.into_inner()
}

fn offered_format() -> Vec<u8> {
    let format = object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle { width: 1920, height: 1080 },
            Rectangle { width: 1, height: 1 },
            Rectangle { width: 16384, height: 16384 }
        ),
        property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 0, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: MAX_FPS, denom: 1 }
        ),
        property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: MAX_FPS, denom: 1 },
            Fraction { num: 1, denom: 1 },
            Fraction { num: MAX_FPS, denom: 1 }
        ),
    );
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(format)).expect("the format can be serialized").0.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Option<Arc<Frame>> {
        Some(Arc::new(Frame { calm_since: Instant::now(), width: 2, height: 2, color: ColorType::Bgra, data: vec![200; 16], window: None }))
    }

    fn still(streams: Vec<watch::Receiver<Option<Arc<Frame>>>>) -> Capture {
        Capture(streams.into_iter().map(|frames| Stream { frames, quit: pw::channel::channel().0, thread: Mutex::default() }).collect())
    }

    #[test]
    fn small_changes_count_as_calm() {
        let row = 100 * 4;
        let before = vec![0; row * 100];
        let with = |pixels: usize| [vec![9; pixels * 4], vec![0; before.len() - pixels * 4]].concat();
        assert!(is_calm(&before, &before, row));
        assert!(is_calm(&before, &with(CALM_PIXELS), row));
        assert!(!is_calm(&before, &with(CALM_PIXELS + 1), row));
        assert!(!is_calm(&before, &before[row..], row));
    }

    #[test]
    fn fits_into_the_limit_without_enlarging() {
        assert_eq!(fit(1920, 1080, 1600 * 900), (1600, 900));
        assert_eq!(fit(1920, 1080, 1280 * 720), (1280, 720));
        assert_eq!(fit(1280, 720, 1600 * 900), (1280, 720));
        assert_eq!(fit(3440, 1440, 1600 * 900), (1855, 776));
    }

    #[test]
    fn shrinking_averages_the_covered_area() {
        let pixels = |values: &[u8]| values.iter().flat_map(|v| [*v; 4]).collect::<Vec<_>>();
        // Three to two: the middle pixel goes half to each.
        assert_eq!(shares(3, 2), [(0, vec![170, 86]), (1, vec![85, 171])]);
        assert_eq!(shrink(&pixels(&[0, 90, 180]), (3, 1), (2, 1)), pixels(&[30, 150]));
        assert_eq!(shrink(&pixels(&[0, 90, 180]), (1, 3), (1, 2)), pixels(&[30, 150]));
        // Solid areas keep their color exactly, even fully white ones.
        for color in [0, 77, 255] {
            assert_eq!(shrink(&pixels(&[color; 192 * 108]), (192, 108), (137, 77)), pixels(&[color; 137 * 77]));
        }
    }

    #[cfg(feature = "input")]
    #[test]
    fn notices_a_changed_target() {
        let (width, height) = (300, 200);
        let page = |menu: bool| {
            let mut data = vec![250; width * height * 4];
            // A menu with a frame and some text over an empty page.
            for (x, y) in (0..width).flat_map(|x| (0..height).map(move |y| (x, y))) {
                if menu && (x == 20 || y == 95 || (105..112).contains(&y) && (110..150).contains(&x) && x % 3 == 0) {
                    data[(y * width + x) * 4] = 40;
                }
            }
            Frame { calm_since: Instant::now(), width: width as u32, height: height as u32, color: ColorType::Bgra, data, window: None }
        };
        let (open, closed) = (page(true), page(false));
        assert_eq!(open.around(130, 100).len(), 120 * 60);
        assert_eq!(open.around(299, 0).len(), 61 * 30);
        assert!(!differs(&open.around(130, 100), &page(true).around(130, 100)));
        assert!(differs(&open.around(130, 100), &closed.around(130, 100)));
        let mut cursor = closed.around(130, 100);
        cursor[..40].fill([0; 4]);
        assert!(!differs(&closed.around(130, 100), &cursor));
    }

    #[tokio::test]
    async fn waits_until_picture_is_calm() {
        let ms = Duration::from_millis;
        let wait = Wait { calm: ms(80), react: ms(250), max: ms(500), marks: Vec::new() };
        let (tx, frames) = watch::channel(picture());
        let capture = still(vec![frames]);
        let within = |start: Instant, from, to| (ms(from)..ms(to)).contains(&start.elapsed());

        let start = Instant::now();
        let (frame, settled) = capture.frame(None, &wait).await.unwrap();
        assert!(settled && within(start, 80, 230));
        assert_eq!(&frame.whole().jpeg(85, u32::MAX).unwrap().0[..2], [0xff, 0xd8]);

        // After input without effect it waits longer, after a reaction it does not.
        let start = Instant::now();
        assert!(capture.frame(Some(start), &wait).await.unwrap().1 && within(start, 250, 400));
        let start = Instant::now();
        tx.send_replace(picture());
        assert!(capture.frame(Some(start), &wait).await.unwrap().1 && within(start, 80, 230));

        // As long as something moves, the picture only comes after the time limit.
        let moving = tokio::spawn(async move {
            loop {
                tx.send_replace(picture());
                tokio::time::sleep(ms(20)).await;
            }
        });
        let start = Instant::now();
        assert!(!capture.frame(None, &wait).await.unwrap().1 && within(start, 500, 700));

        moving.abort();
        capture.ended().await;
        assert!(capture.frame(None, &wait).await.is_err());
    }

    #[tokio::test]
    async fn a_calm_screen_only_waits_for_the_next_frame() {
        let ms = Duration::from_millis;
        let wait = Wait { calm: ms(200), react: ms(600), max: ms(3000), marks: Vec::new() };
        let since = |calm_since| Some(Arc::new(Frame { calm_since, ..Arc::into_inner(picture().unwrap()).unwrap() }));
        let (tx, frames) = watch::channel(since(Instant::now() - ms(300)));
        let capture = still(vec![frames]);
        let within = |start: Instant, from, to| (ms(from)..ms(to)).contains(&start.elapsed());

        let start = Instant::now();
        assert!(capture.frame(None, &wait).await.unwrap().1 && start.elapsed() >= GRACE && within(start, 40, 150));
        // Calm for a part of the time: only the rest is missing.
        let start = Instant::now();
        tx.send_replace(since(start - ms(80)));
        assert!(capture.frame(None, &wait).await.unwrap().1 && within(start, 120, 190));
        // After an input, the time before it does not count.
        tx.send_replace(since(Instant::now() - ms(300)));
        let start = Instant::now();
        assert!(capture.frame(Some(start), &wait).await.unwrap().1 && within(start, 600, 800));

        // A window starts to minimize while the call already waits, and moves for a while.
        let start = Instant::now();
        let animation = tokio::spawn(async move {
            tokio::time::sleep(ms(20)).await;
            for _ in 0..10 {
                tx.send_replace(picture());
                tokio::time::sleep(ms(30)).await;
            }
            let last = picture();
            tx.send_replace(last.clone());
            (last.unwrap(), tx)
        });
        let (frame, settled) = capture.frame(None, &wait).await.unwrap();
        let (last, _tx) = animation.await.unwrap();
        assert!(settled && Arc::ptr_eq(&frame.0[0], &last) && within(start, 520, 800));
    }

    #[tokio::test]
    async fn the_marker_is_never_in_the_picture() {
        let ms = Duration::from_millis;
        let wait = |marks| Wait { calm: ms(100), react: ms(120), max: ms(200), marks };
        // A ring as it is drawn, upper left corner included
        let ringed = |color, at: Option<(u32, u32)>, off: u8| {
            let mut data = vec![90; 200 * 100 * 4];
            for (n, pixel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let away = at.map(|(x, y)| (n as f64 % 200.0 - f64::from(x)).hypot((n / 200) as f64 - f64::from(y)));
                if away.is_some_and(|away| (15.0..17.0).contains(&away)) {
                    let [r, g, b] = MARKER.map(|part| part - off);
                    *pixel = if color == ColorType::Bgra { [b, g, r, 255] } else { [r, g, b, 255] };
                }
            }
            Some(Arc::new(Frame { calm_since: Instant::now() - ms(900), width: 200, height: 100, color, data, window: None }))
        };
        for color in [ColorType::Bgra, ColorType::Rgba] {
            for (at, off, is_marked) in
                [((60, 50), 0, true), ((60, 50), 4, true), ((0, 0), 0, true), ((199, 99), 0, true), ((60, 50), 20, false)]
            {
                let view = View(vec![ringed(color, None, 0).unwrap(), ringed(color, Some(at), off).unwrap()]);
                assert_eq!(view.is_marked(&[(1.0, 1.0), (f64::from(at.0) + 200.0, f64::from(at.1))]), is_marked, "{at:?} {off}");
                assert!(!view.is_marked(&[]) && !view.is_marked(&[(f64::from(at.0.min(100)), 50.0), (900.0, 900.0), (-5.0, 3.0)]));
            }
        }
        let (tx, frames) = watch::channel(ringed(ColorType::Bgra, Some((60, 50)), 0));
        let capture = still(vec![frames]);
        // The stream lags behind: longer than the usual limit, and the first picture is not even encoded.
        let later = tokio::spawn({
            let (tx, clean) = (tx.clone(), ringed(ColorType::Bgra, None, 0));
            async move {
                tokio::time::sleep(ms(300)).await;
                tx.send_replace(clean);
            }
        });
        let (start, mut early) = (Instant::now(), Vec::new());
        let (view, _) = capture.settle(None, &wait(vec![(60.0, 50.0)]), |view| early.push(view.clone())).await.unwrap();
        later.await.unwrap();
        assert!(!view.is_marked(&[(60.0, 50.0)]) && early.iter().all(|early| early.is_same(&view)));
        assert!((ms(300)..ms(500)).contains(&start.elapsed()), "{:?}", start.elapsed());
        // Without a marker before, nobody looks for one. And what never goes away is no marker.
        tx.send_replace(ringed(ColorType::Bgra, Some((60, 50)), 0));
        let start = Instant::now();
        capture.frame(None, &wait(Vec::new())).await.unwrap();
        assert!(start.elapsed() < ms(200));
        capture.frame(None, &wait(vec![(60.0, 50.0)])).await.unwrap();
        assert!((LAG..LAG + ms(400)).contains(&start.elapsed()));
    }

    #[tokio::test]
    async fn encodes_ahead_and_again_if_something_moves() {
        let ms = Duration::from_millis;
        let wait = Wait { calm: ms(400), react: ms(600), max: ms(3000), marks: Vec::new() };
        let size = Size { max_pixels: 32 * 32, quality: 80 };
        let picture = |color: u8| {
            let data = (0..64 * 64 * 4).map(|i| color.wrapping_add((i / 7) as u8)).collect();
            Arc::new(Frame { calm_since: Instant::now(), width: 64, height: 64, color: ColorType::Bgra, data, window: None })
        };
        let expected = |frame: &Frame| {
            let (jpeg, width, height) = frame.jpeg(size.quality, size.max_pixels).unwrap();
            (STANDARD.encode(jpeg), width, height)
        };
        let first = picture(0);
        let (tx, frames) = watch::channel(Some(first.clone()));
        let capture = still(vec![frames]);

        // Nothing moves: the likely picture is the result, known well before the calm time is over.
        let (start, mut early) = (first.calm_since, Vec::new());
        let (frame, _) = capture.settle(None, &wait, |frame| early.push((frame.clone(), start.elapsed()))).await.unwrap();
        assert!(early.len() == 1 && early[0].0.is_same(&frame) && (ms(200)..ms(400)).contains(&early[0].1));
        let shot = capture.shot(None, &wait, size).await.unwrap();
        assert!(shot.settled && Arc::ptr_eq(&shot.view.0[0], &first));
        assert_eq!(shot.encoded.await.unwrap().unwrap(), expected(&first));

        // Something moves after the likely picture: the new one counts, and there is no second attempt.
        let second = picture(90);
        let move_later = |frame: &Arc<Frame>| {
            let (tx, frame) = (tx.clone(), frame.clone());
            tokio::spawn(async move {
                tokio::time::sleep(ms(300)).await;
                let now = Frame { calm_since: Instant::now(), data: frame.data.clone(), ..*frame };
                tx.send_replace(Some(Arc::new(now)));
            });
        };
        let mut early = Vec::new();
        let first = picture(0);
        tx.send_replace(Some(first.clone()));
        move_later(&second);
        let (frame, _) = capture.settle(None, &wait, |frame| early.push(frame.clone())).await.unwrap();
        assert!(early.len() == 1 && Arc::ptr_eq(&early[0].0[0], &first) && frame.0[0].data == second.data);
        tx.send_replace(Some(picture(90)));
        move_later(&first);
        let shot = capture.shot(None, &wait, size).await.unwrap();
        assert!(shot.settled && shot.view.0[0].data == first.data);
        assert_eq!(shot.encoded.await.unwrap().unwrap(), expected(&first));
        assert_ne!(expected(&first), expected(&second));

        // As long as an input shows no effect, the old picture is not worth the work.
        let mut early = 0;
        capture.settle(Some(Instant::now()), &wait, |_| early += 1).await.unwrap();
        assert_eq!(early, 0);
    }
    #[test]
    fn several_screens_become_one_picture_and_every_pixel_finds_back() {
        let frame = |width: u32, height: u32, color, value: u8| {
            let data = [value, 0, 0, 255].repeat((width * height) as usize);
            Arc::new(Frame { calm_since: Instant::now(), width, height, color, data, window: None })
        };
        let view = View(vec![frame(4, 3, ColorType::Bgra, 10), frame(2, 5, ColorType::Rgba, 20)]);
        assert_eq!((view.size(), view.areas().collect::<Vec<_>>()), ((6, 5), vec![(0, 4, 3), (4, 2, 5)]));
        let whole = view.whole();
        let pixel = |x: usize, y: usize| whole.data[(y * 6 + x) * 4..][..4].to_vec();
        assert_eq!(
            (pixel(0, 0), pixel(3, 2), pixel(4, 0), pixel(5, 4)),
            (vec![10, 0, 0, 255], vec![10, 0, 0, 255], vec![0, 0, 20, 255], vec![0, 0, 20, 255])
        );
        // Below the smaller screen there is nothing to click on.
        assert_eq!(pixel(0, 3), [0; 4]);
        #[cfg(feature = "input")]
        {
            assert_eq!(
                [view.find(3.9, 2.0), view.find(4.0, 4.0), view.find(1.0, 3.0), view.find(6.0, 0.0), view.find(-1.0, 0.0)],
                [Some((0, 3.9, 2.0)), Some((1, 0.0, 4.0)), None, None, None]
            );
            assert!(view.around(1.0, 4.0).is_empty() && view.around(5.0, 4.0).len() == 10);
        }
        // A single one is used as it is.
        let single = View(vec![frame(4, 3, ColorType::Bgra, 10)]);
        assert!(Arc::ptr_eq(&single.whole(), &single.0[0]));
    }

    #[tokio::test]
    async fn all_screens_have_to_be_calm_and_one_reacts_for_all() {
        let ms = Duration::from_millis;
        let wait = Wait { calm: ms(100), react: ms(600), max: ms(2000), marks: Vec::new() };
        let ((left, left_frames), (right, right_frames)) = (watch::channel(picture()), watch::channel(picture()));
        let capture = still(vec![left_frames, right_frames]);
        let start = Instant::now();
        let moving = tokio::spawn(async move {
            for _ in 0..15 {
                right.send_replace(picture());
                tokio::time::sleep(ms(20)).await;
            }
            right
        });
        let (view, settled) = capture.frame(Some(start), &wait).await.unwrap();
        assert!(settled && view.0.len() == 2 && (ms(350)..ms(590)).contains(&start.elapsed()), "{:?}", start.elapsed());
        // If one of them ends, the whole session does.
        drop((left, moving.await.unwrap()));
        timeout(ms(100), capture.ended()).await.unwrap();
        assert!(capture.frame(None, &wait).await.is_err());
    }
    #[test]
    #[cfg(feature = "input")]
    fn only_the_window_itself_can_be_clicked() {
        let of = (1000, 500);
        assert_eq!(Cut::within(900, 0, 200, 100, of), Some(Cut { x: 900, y: 0, width: 100, height: 100, of }));
        assert_eq!(
            [Cut::within(1000, 0, 5, 5, of), Cut::within(0, 501, 5, 5, of), Cut::within(0, 0, 0, 5, of), Cut::new(None, of)],
            [None; 4]
        );
        // A window of 4x4 pixels, its first column is only a shadow.
        let data = [[0, 0, 0, 60], [9, 9, 9, 255], [9, 9, 9, 255], [9, 9, 9, 200]].concat().repeat(4);
        let window = Cut::within(10, 20, 4, 4, of);
        let view = View(vec![Arc::new(Frame { calm_since: Instant::now(), width: 4, height: 4, color: ColorType::Bgra, data, window })]);
        assert_eq!(view.spot(1.0, 0.0), Some((0, 11.5 / 1000.0, 20.5 / 500.0)));
        assert_eq!(view.spot(3.0, 3.0), Some((0, 13.5 / 1000.0, 23.5 / 500.0)));
        assert_eq!([view.spot(0.0, 2.0), view.spot(4.0, 0.0), view.spot(0.0, 4.0)], [None; 3]);
    }
}
