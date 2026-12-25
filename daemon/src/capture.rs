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
use tokio::{sync::watch, time::timeout};

use crate::{kill::Kill, log};

const MAX_FPS: u32 = 30;
/// If only so few pixels change from one picture to the next, the picture counts as calm.
/// Otherwise a blinking text cursor alone would hold up every screenshot.
const CALM_PIXELS: usize = 600;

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
    /// before `max`. If input came before, something must have changed since then or `react` must have
    /// passed. Otherwise the picture sometimes still showed the state before the click.
    pub async fn frame(&self, input: Option<Instant>, wait: &Wait) -> Result<(Arc<Frame>, bool), String> {
        let mut frames = self.frames.clone();
        let start = Instant::now();
        loop {
            let frame = frames.borrow_and_update().clone().ok_or("no frame yet")?;
            let calm_at = frame.calm_since.max(start) + wait.calm;
            let react_at = input.filter(|at| frame.calm_since < *at).map(|at| at + wait.react);
            let ready_at = react_at.map_or(calm_at, |at| at.max(calm_at));
            let now = Instant::now();
            if now >= ready_at {
                return Ok((frame, true));
            }
            if now >= start + wait.max {
                return Ok((frame, false));
            }
            if let Ok(Err(_)) = timeout(ready_at.min(start + wait.max) - now, frames.changed()).await {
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
}
