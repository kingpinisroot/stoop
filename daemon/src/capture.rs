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
use jpeg_encoder::{ColorType, Encoder};
use pipewire as pw;
use pw::spa::{
    buffer::ChunkFlags,
    param::{
        ParamType,
        format::{FormatProperties, MediaSubtype, MediaType},
        video::{VideoFormat, VideoInfoRaw},
    },
    pod::{Pod, Value, object, property, serialize::PodSerializer},
    utils::{Direction, Fraction, Rectangle, SpaTypes},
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

pub struct Frame {
    /// Since when nothing notable has moved.
    calm_since: Instant,
    pub width: u32,
    pub height: u32,
    color: ColorType,
    data: Vec<u8>,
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

fn encode(frame: Arc<Frame>, size: Size) -> Work<Encoded> {
    spawn_blocking(move || {
        let (jpeg, width, height) = frame.jpeg(size.quality, size.max_pixels)?;
        Ok((STANDARD.encode(jpeg), width, height))
    })
}

/// A screenshot whose picture may still be encoding.
pub struct Shot {
    pub frame: Arc<Frame>,
    /// Whether nothing moved anymore.
    pub settled: bool,
    pub encoded: Work<Encoded>,
}

/// How long a screenshot waits for a calm picture.
pub struct Wait {
    pub calm: Duration,
    pub react: Duration,
    pub max: Duration,
}

type Frames = watch::Sender<Option<Arc<Frame>>>;

pub struct Capture {
    frames: watch::Receiver<Option<Arc<Frame>>>,
    quit: pw::channel::Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Capture {
    /// Starts the stream and waits for the first picture.
    pub async fn start(fd: OwnedFd, node: u32, kill: Kill) -> Result<Self, String> {
        let (tx, frames) = watch::channel(None);
        let (quit, quit_rx) = pw::channel::channel();
        let thread = std::thread::Builder::new()
            .name("stoopd-pipewire".into())
            .spawn(move || {
                if let Err(e) = run(fd, node, tx, quit_rx) {
                    log!("PipeWire: {e}");
                }
            })
            .map_err(|e| e.to_string())?;
        let capture = Self { frames, quit, thread: Mutex::new(Some(thread)) };
        tokio::spawn({
            let (quit, ended) = (capture.quit.clone(), capture.ended());
            async move {
                tokio::select! {
                    _ = kill.wait() => { let _ = quit.send(()); }
                    _ = ended => {}
                }
            }
        });
        let mut frames = capture.frames.clone();
        let first = timeout(Duration::from_secs(5), frames.wait_for(Option::is_some)).await.map(|r| r.is_ok());
        match first {
            Ok(true) => Ok(capture),
            Ok(false) => Err("the PipeWire stream ended before the first frame".into()),
            Err(_) => {
                capture.stop().await;
                Err("no frame within 5 s".into())
            }
        }
    }

    /// A stream without PipeWire. `work` is what its thread does until it ends.
    #[cfg(all(test, feature = "input"))]
    pub fn fake(work: impl FnOnce() + Send + 'static) -> Self {
        let thread = Mutex::new(Some(std::thread::spawn(work)));
        Self { frames: watch::channel(None).1, quit: pw::channel::channel().0, thread }
    }

    /// Returns as soon as the picture stream ends.
    pub fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut frames = self.frames.clone();
        async move { while frames.changed().await.is_ok() {} }
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        self.frames.borrow().as_ref().map(|f| (f.width, f.height))
    }

    /// Newest picture, once nothing has moved for `calm`. The second value says whether that happened
    /// before `max`. Without input, the time before this call counts too, except for [`GRACE`]. If input came
    /// before, something must have changed since then or `react` must have passed. Otherwise the picture
    /// sometimes still showed the state before the click.
    #[cfg(any(feature = "input", test))]
    pub async fn frame(&self, input: Option<Instant>, wait: &Wait) -> Result<(Arc<Frame>, bool), String> {
        self.settle(input, wait, |_| {}).await
    }

    /// Like `frame`, but the picture is encoded while the rest of the calm time still runs. If something moves
    /// after all, that work is lost and the new picture is encoded.
    pub async fn shot(&self, input: Option<Instant>, wait: &Wait, size: Size) -> Result<Shot, String> {
        let mut early = None;
        let (frame, settled) = self.settle(input, wait, |frame| early = Some((frame.clone(), encode(frame.clone(), size)))).await?;
        let encoded = match early {
            Some((same, encoded)) if Arc::ptr_eq(&same, &frame) => encoded,
            _ => encode(frame.clone(), size),
        };
        Ok(Shot { frame, settled, encoded })
    }

    /// Calls `likely` at most once, with the picture that will probably be the result. That is after half of the
    /// calm time: right after a click the first change is rarely the last one, and half is enough to encode.
    async fn settle(&self, input: Option<Instant>, wait: &Wait, likely: impl FnOnce(&Arc<Frame>)) -> Result<(Arc<Frame>, bool), String> {
        let mut frames = self.frames.clone();
        let start = Instant::now();
        let mut likely = Some(likely);
        loop {
            let frame = frames.borrow_and_update().clone().ok_or("no frame yet")?;
            let calm_at = match input {
                Some(_) => frame.calm_since.max(start) + wait.calm,
                None => (frame.calm_since + wait.calm).max(start + GRACE.min(wait.calm)),
            };
            let react_at = input.filter(|at| frame.calm_since < *at).map(|at| at + wait.react);
            let ready_at = react_at.map_or(calm_at, |at| at.max(calm_at));
            let now = Instant::now();
            if now >= ready_at {
                return Ok((frame, true));
            }
            if now >= start + wait.max {
                return Ok((frame, false));
            }
            // Without a reaction to the input yet, this is hardly the final picture.
            let likely_at = calm_at - wait.calm / 2;
            let is_due = react_at.is_none() && now >= likely_at;
            if let Some(likely) = likely.take_if(|_| is_due) {
                likely(&frame);
            }
            let next = if likely.is_some() && react_at.is_none() { likely_at } else { ready_at };
            if let Ok(Err(_)) = timeout(next.min(start + wait.max) - now, frames.changed()).await {
                return Err("the video stream has ended".into());
            }
        }
    }

    pub async fn stop(&self) {
        let _ = self.quit.send(());
        let thread = self.thread.lock().unwrap().take();
        if let Some(thread) = thread {
            let _ = tokio::task::spawn_blocking(move || thread.join()).await;
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.quit.send(());
    }
}

fn run(fd: OwnedFd, node: u32, frames: Frames, quit: pw::channel::Receiver<()>) -> Result<(), pw::Error> {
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
        .param_changed(|_, format, id, param| {
            if let Some(param) = param.filter(|_| id == ParamType::Format.as_raw())
                && format.parse(param).is_ok()
            {
                let (size, max) = (format.size(), format.max_framerate());
                log!("PipeWire: {:?} {}x{}, at most {}/{} fps", format.format(), size.width, size.height, max.num, max.denom);
            }
        })
        .process(move |stream, format| {
            // Only the newest picture counts, older ones are returned right away when overwritten.
            let mut newest = None;
            while let Some(buffer) = stream.dequeue_buffer() {
                newest = Some(buffer);
            }
            if let Some(mut buffer) = newest
                && let Some(data) = buffer.datas_mut().first_mut()
            {
                store(data, format, &frames, &mut spare);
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
fn store(data: &mut pw::spa::buffer::Data, format: &VideoInfoRaw, frames: &Frames, spare: &mut Vec<u8>) {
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
    pixels.reserve_exact(row * rows);
    for line in bytes[offset..].chunks(stride).take(rows) {
        pixels.extend_from_slice(&line[..row]);
    }
    let now = Instant::now();
    let calm_since = match &*frames.borrow() {
        Some(last) if is_calm(&last.data, &pixels, row) => last.calm_since,
        _ => now,
    };
    let old = frames.send_replace(Some(Arc::new(Frame { calm_since, width, height, color, data: pixels })));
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
        Some(Arc::new(Frame { calm_since: Instant::now(), width: 2, height: 2, color: ColorType::Bgra, data: vec![200; 16] }))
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
            Frame { calm_since: Instant::now(), width: width as u32, height: height as u32, color: ColorType::Bgra, data }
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
        let wait = Wait { calm: ms(80), react: ms(250), max: ms(500) };
        let (tx, frames) = watch::channel(picture());
        let capture = Capture { frames, quit: pw::channel::channel().0, thread: Mutex::default() };
        let within = |start: Instant, from, to| (ms(from)..ms(to)).contains(&start.elapsed());

        let start = Instant::now();
        let (frame, settled) = capture.frame(None, &wait).await.unwrap();
        assert!(settled && within(start, 80, 230));
        assert_eq!(&frame.jpeg(85, u32::MAX).unwrap().0[..2], [0xff, 0xd8]);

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
        let wait = Wait { calm: ms(200), react: ms(600), max: ms(3000) };
        let since = |calm_since| Some(Arc::new(Frame { calm_since, ..Arc::into_inner(picture().unwrap()).unwrap() }));
        let (tx, frames) = watch::channel(since(Instant::now() - ms(300)));
        let capture = Capture { frames, quit: pw::channel::channel().0, thread: Mutex::default() };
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
        assert!(settled && Arc::ptr_eq(&frame, &last) && within(start, 520, 800));
    }

    #[tokio::test]
    async fn encodes_ahead_and_again_if_something_moves() {
        let ms = Duration::from_millis;
        let wait = Wait { calm: ms(400), react: ms(600), max: ms(3000) };
        let size = Size { max_pixels: 32 * 32, quality: 80 };
        let picture = |color: u8| {
            let data = (0..64 * 64 * 4).map(|i| color.wrapping_add((i / 7) as u8)).collect();
            Arc::new(Frame { calm_since: Instant::now(), width: 64, height: 64, color: ColorType::Bgra, data })
        };
        let expected = |frame: &Frame| {
            let (jpeg, width, height) = frame.jpeg(size.quality, size.max_pixels).unwrap();
            (STANDARD.encode(jpeg), width, height)
        };
        let first = picture(0);
        let (tx, frames) = watch::channel(Some(first.clone()));
        let capture = Capture { frames, quit: pw::channel::channel().0, thread: Mutex::default() };

        // Nothing moves: the likely picture is the result, known well before the calm time is over.
        let (start, mut early) = (first.calm_since, Vec::new());
        let (frame, _) = capture.settle(None, &wait, |frame| early.push((frame.clone(), start.elapsed()))).await.unwrap();
        assert!(early.len() == 1 && Arc::ptr_eq(&early[0].0, &frame) && (ms(200)..ms(400)).contains(&early[0].1));
        let shot = capture.shot(None, &wait, size).await.unwrap();
        assert!(shot.settled && Arc::ptr_eq(&shot.frame, &first));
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
        assert!(early.len() == 1 && Arc::ptr_eq(&early[0], &first) && frame.data == second.data);
        tx.send_replace(Some(picture(90)));
        move_later(&first);
        let shot = capture.shot(None, &wait, size).await.unwrap();
        assert!(shot.settled && shot.frame.data == first.data);
        assert_eq!(shot.encoded.await.unwrap().unwrap(), expected(&first));
        assert_ne!(expected(&first), expected(&second));

        // As long as an input shows no effect, the old picture is not worth the work.
        let mut early = 0;
        capture.settle(Some(Instant::now()), &wait, |_| early += 1).await.unwrap();
        assert_eq!(early, 0);
    }
}
