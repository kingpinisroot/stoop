//! Shows for a moment where the agent clicks or drags: a ring at the spot, and dots along the way of a drag.
//!
//! It lives in the process of the floating orb, as a second X11 window that is only as big as its lines (SHAPE) and lets
//! every click through. Before the next screenshot it is gone: the agent waits for [`crate::floating::Event::Unmarked`].
//! Between two markers its thread sleeps without any timer, and the window is not even mapped.

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        shape::{ConnectionExt as _, SK, SO},
        xproto::{ClipOrdering, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, Rectangle, StackMode, WindowClass},
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use crate::floating::Monitor;

/// It is only as long there as the daemon needs anyway until it takes the next picture.
const CLICK: Duration = Duration::from_millis(160);
const DRAG: Duration = Duration::from_millis(400);
/// After that the ring gets smaller, once.
const PULSE: Duration = Duration::from_millis(70);
/// Radius of the ring and how thick it is. With the dots of a drag it has fewer pixels than the daemon calls movement.
const RING: f64 = 17.0;
const PULSED: f64 = 11.0;
const LINE: f64 = 2.0;
/// Between two dots of a drag, and how many there are at most
const GAP: f64 = 16.0;
const DOTS: f64 = 24.0;
/// The violet of the orb while the agent acts
const COLOR: u32 = 0xB0_5C_F0;

/// What the agent is about to do.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Target {
    /// Counts up with every one.
    pub id: u64,
    /// Fractions of the width and height of the monitor
    pub at: (f64, f64),
    /// The end of a drag
    pub to: Option<(f64, f64)>,
    /// The monitor in logical pixels, as GNOME counts them
    pub desktop: Area,
    /// In milliseconds since 1970. After that the agent no longer waits for it to disappear.
    pub until: u64,
    /// Filled in here: the ring may move once, unless animations are off in GNOME.
    #[serde(default)]
    pub pulse: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Whether it may be shown at all.
pub fn is_wanted(is_hidden: bool, variable: Option<&str>) -> bool {
    !is_hidden && variable.map(str::trim) != Some("0")
}

/// Takes targets and reports the number of the last one as soon as nothing of it is visible anymore. Connects to X11
/// only with the first one.
pub fn start(report: impl Fn(u64) + Send + 'static) -> Sender<Target> {
    start_on(None, report)
}

fn start_on(display: Option<&'static str>, report: impl Fn(u64) + Send + 'static) -> Sender<Target> {
    let (send, targets) = channel();
    std::thread::spawn(move || {
        let mut window = None;
        let mut next = targets.recv().ok();
        while let Some(target) = next {
            if window.is_none() {
                window = Window::new(display).inspect_err(|e| eprintln!("No marker: {e}")).ok();
            }
            next = match &window {
                Some(window) => window.show(target, &targets).unwrap_or_else(|e| {
                    eprintln!("No marker: {e}");
                    None
                }),
                None => None,
            };
            if next.is_none() {
                // If it could not be shown, there is nothing to wait for either.
                report(target.id);
                next = targets.recv().ok();
            }
        }
    });
    send
}

struct Window {
    x11: RustConnection,
    root: u32,
    id: u32,
}

type Failure = Box<dyn std::error::Error>;

impl Window {
    fn new(display: Option<&str>) -> Result<Self, Failure> {
        let (x11, number) = x11rb::connect(display)?;
        let root = x11.setup().roots[number].root;
        let id = x11.generate_id()?;
        // The window manager leaves such a window alone: on top, never focused.
        let options = CreateWindowAux::new().override_redirect(1).background_pixel(COLOR).border_pixel(0);
        x11.create_window(x11rb::COPY_FROM_PARENT as u8, id, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, 0, &options)?.check()?;
        // Nothing of it ever takes a click or the pointer.
        x11.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, id, 0, 0, &[])?.check()?;
        Ok(Self { x11, root, id })
    }

    /// Returns when it is gone, or earlier with the target that replaces it.
    fn show(&self, target: Target, targets: &Receiver<Target>) -> Result<Option<Target>, Failure> {
        let time = if target.to.is_some() { DRAG } else { CLICK };
        // Too late, for example because the computer is very busy: then it could end up in a picture.
        if SystemTime::now() + time > UNIX_EPOCH + Duration::from_millis(target.until) {
            return Ok(None);
        }
        let monitors = self.x11.randr_get_monitors(self.root, true)?.reply()?.monitors;
        let monitors =
            monitors.iter().map(|m| Monitor { left: m.x.into(), top: m.y.into(), width: m.width.into(), height: m.height.into() });
        // Better none than one in the wrong place.
        let Some((monitor, scale)) = find(monitors, target.desktop) else { return Ok(None) };
        let start = Instant::now();
        let end = start + time;
        self.draw(&shape(&target, monitor, scale, RING))?;
        self.x11.map_window(self.id)?;
        self.x11.flush()?;
        let mut pulse = target.pulse.then(|| start + PULSE);
        let next = loop {
            let until = pulse.unwrap_or(end);
            match targets.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(next) => break Some(next),
                Err(RecvTimeoutError::Timeout) if pulse.take().is_some() => {
                    self.draw(&shape(&target, monitor, scale, PULSED))?;
                    self.x11.flush()?;
                }
                Err(_) => break None,
            }
        };
        self.x11.unmap_window(self.id)?;
        // The answer to this comes after XWayland has done all of the above.
        self.x11.sync()?;
        Ok(next)
    }

    fn draw(&self, (left, top, rows): &Shape) -> Result<(), Failure> {
        let width = rows.iter().map(|row| i32::from(row.x) + i32::from(row.width)).max().unwrap_or(1);
        let height = rows.iter().map(|row| i32::from(row.y) + i32::from(row.height)).max().unwrap_or(1);
        let to = ConfigureWindowAux::new().x(*left).y(*top).width(width as u32).height(height as u32).stack_mode(StackMode::ABOVE);
        self.x11.configure_window(self.id, &to)?;
        self.x11.shape_rectangles(SO::SET, SK::BOUNDING, ClipOrdering::UNSORTED, self.id, 0, 0, rows)?;
        Ok(())
    }
}

/// The monitor of XWayland that is this part of the desktop, and how many of its pixels are one logical one.
fn find(monitors: impl IntoIterator<Item = Monitor>, desktop: Area) -> Option<(Monitor, f64)> {
    monitors.into_iter().find_map(|monitor| {
        let scale = f64::from(monitor.width) / desktop.width;
        let is_near = |pixels: i32, logical: f64| (f64::from(pixels) - logical * scale).abs() <= 2.0;
        (is_near(monitor.left, desktop.x) && is_near(monitor.top, desktop.y) && is_near(monitor.height, desktop.height))
            .then_some((monitor, scale))
    })
}

/// Upper left corner on the X11 screen and the visible parts
type Shape = (i32, i32, Vec<Rectangle>);

fn shape(target: &Target, monitor: Monitor, scale: f64, radius: f64) -> Shape {
    // On a dense screen everything grows, but the lines only a little, otherwise it would count as movement.
    let (radius, line) = (radius * scale, LINE * scale.sqrt());
    let place = |(x, y): (f64, f64)| {
        (f64::from(monitor.left) + x * f64::from(monitor.width), f64::from(monitor.top) + y * f64::from(monitor.height))
    };
    let mut rows = Vec::new();
    let from = place(target.at);
    ring(from, radius, line, &mut rows);
    if let Some(to) = target.to.map(place) {
        ring(to, radius * 0.6, line, &mut rows);
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx.hypot(dy);
        // From the edge of the one ring to the edge of the other
        let free = length - radius * 1.6;
        let count = (free / (GAP * scale)).floor().clamp(0.0, DOTS);
        for n in 1..=count as u32 {
            let part = (radius + free * f64::from(n) / (count + 1.0)) / length;
            let (x, y) = (from.0 + dx * part - line / 2.0, from.1 + dy * part - line / 2.0);
            let side = line.ceil() as i32;
            rows.push((x.round() as i32, y.round() as i32, side, side));
        }
    }
    // What lies outside of the monitor would show up on the one next to it.
    let (right, bottom) = (monitor.left + monitor.width, monitor.top + monitor.height);
    let rows: Vec<_> = rows
        .into_iter()
        .filter_map(|(x, y, width, height)| {
            let (left, top) = (x.max(monitor.left), y.max(monitor.top));
            let (width, height) = ((x + width).min(right) - left, (y + height).min(bottom) - top);
            (width > 0 && height > 0).then_some((left, top, width, height))
        })
        .collect();
    let left = rows.iter().map(|row| row.0).min().unwrap_or(monitor.left);
    let top = rows.iter().map(|row| row.1).min().unwrap_or(monitor.top);
    let part = |&(x, y, width, height): &(i32, i32, i32, i32)| Rectangle {
        x: (x - left) as i16,
        y: (y - top) as i16,
        width: width as u16,
        height: height as u16,
    };
    (left, top, rows.iter().map(part).collect())
}

/// Two pieces per row of pixels, at the top and bottom only one
fn ring((x, y): (f64, f64), radius: f64, line: f64, rows: &mut Vec<(i32, i32, i32, i32)>) {
    let half = |radius: f64, above: f64| (radius * radius - above * above).max(0.0).sqrt();
    for row in (y - radius).floor() as i32..=(y + radius).ceil() as i32 {
        let above = f64::from(row) + 0.5 - y;
        let (outer, inner) = (half(radius, above), half(radius - line, above));
        let at = |offset: f64| (x + offset).round() as i32;
        let pieces = if inner > 0.0 { [(at(-outer), at(-inner)), (at(inner), at(outer))] } else { [(at(-outer), at(outer)), (0, 0)] };
        rows.extend(pieces.into_iter().filter(|(from, to)| to > from).map(|(from, to)| (from, row, to - from, 1)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Monitor = Monitor { left: 0, top: 0, width: 1920, height: 1080 };

    fn target(at: (f64, f64), to: Option<(f64, f64)>) -> Target {
        Target { id: 1, at, to, desktop: Area { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 }, until: u64::MAX / 2, pulse: false }
    }

    fn pixels((_, _, rows): &Shape) -> u32 {
        rows.iter().map(|row| u32::from(row.width) * u32::from(row.height)).sum()
    }

    #[test]
    fn it_never_counts_as_movement() {
        // The daemon calls more than 600 changed pixels movement, and then a screenshot takes longer.
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for radius in [RING, PULSED] {
                let (click, drag) = (target((0.5, 0.5), None), target((0.1, 0.1), Some((0.9, 0.9))));
                let [click, drag] = [click, drag].map(|target| pixels(&shape(&target, SCREEN, scale, radius)));
                assert!((60..600).contains(&click), "{scale} {click}");
                assert!(drag > click && drag < 1200, "{scale} {drag}");
                assert!(scale > 1.0 || drag < 600, "{scale} {drag}");
            }
        }
    }

    #[test]
    fn the_ring_is_around_the_spot_and_leaves_it_free() {
        let (left, top, rows) = shape(&target((0.5, 0.5), None), SCREEN, 1.0, RING);
        let is_covered = |x: i32, y: i32| {
            let is_in = |start: i16, size: u16, at: i32| (i32::from(start)..i32::from(start) + i32::from(size)).contains(&at);
            rows.iter().any(|row| is_in(row.x, row.width, x - left) && is_in(row.y, row.height, y - top))
        };
        assert!(!is_covered(960, 540) && !is_covered(965, 535));
        for (x, y) in [(960 - 16, 540), (960 + 16, 540), (960, 540 - 16), (960, 540 + 16)] {
            assert!(is_covered(x, y), "{x},{y}");
        }
    }

    #[test]
    fn nothing_reaches_the_next_monitor() {
        let right = Monitor { left: 1920, top: 100, width: 1280, height: 720 };
        for at in [(0.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let (left, top, rows) = shape(&target(at, Some((0.0, 0.0))), right, 1.0, RING);
            for row in &rows {
                let (x, y) = (left + i32::from(row.x), top + i32::from(row.y));
                assert!(x >= 1920 && y >= 100 && x + i32::from(row.width) <= 3200 && y + i32::from(row.height) <= 820, "{at:?} {row:?}");
            }
        }
        // A drag without a way has no dots, and nothing divides by zero.
        assert!(pixels(&shape(&target((0.5, 0.5), Some((0.5, 0.5))), SCREEN, 1.0, RING)) < 400);
    }

    #[test]
    fn it_finds_the_monitor_or_shows_nothing() {
        let area = |x, y, width, height| Area { x, y, width, height };
        let right = Monitor { left: 1920, top: 0, width: 1280, height: 720 };
        assert_eq!(find([SCREEN, right], area(1920.0, 0.0, 1280.0, 720.0)), Some((right, 1.0)));
        // With fractional scaling, XWayland counts in other pixels than GNOME.
        let (dense, next) =
            (Monitor { left: 0, top: 0, width: 3840, height: 2160 }, Monitor { left: 3840, top: 0, width: 3840, height: 2160 });
        assert_eq!(find([dense, next], area(1920.0, 0.0, 1920.0, 1080.0)), Some((next, 2.0)));
        for wrong in [area(100.0, 0.0, 1920.0, 1080.0), area(0.0, 0.0, 1920.0, 1200.0), area(0.0, 0.0, 0.0, 0.0)] {
            assert_eq!(find([SCREEN, right], wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn it_can_be_turned_off_in_two_ways() {
        assert!(is_wanted(false, None) && is_wanted(false, Some("1")) && is_wanted(false, Some("")));
        assert!(!is_wanted(true, None) && !is_wanted(false, Some("0")) && !is_wanted(false, Some(" 0 ")));
    }

    #[test]
    fn without_x11_the_agent_does_not_wait() {
        let (report, reports) = channel();
        let targets = start_on(Some("no display"), move |id| report.send(id).unwrap());
        targets.send(Target { id: 7, ..target((0.5, 0.5), None) }).unwrap();
        assert_eq!(reports.recv_timeout(Duration::from_secs(5)), Ok(7));
    }
}
