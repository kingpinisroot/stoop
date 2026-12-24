//! The orb that floats above all windows.
//!
//! Wayland lets no program place its own window or keep it on top, XWayland does. So the floating orb is a process of
//! its own (`stoop-ui orb`) with an X11 window. It never gets the keyboard focus, the agent keeps typing where you are.
//! It only draws and reports the mouse, everything is decided in [`crate::app`]. Hiding it ends the process.

use std::{
    io::{BufRead, Write},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use iced::{
    Element, Length, Settings, Subscription, Task,
    futures::{SinkExt, Stream, StreamExt, channel::mpsc::Sender},
    time,
    widget::{container, row, text},
    window,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::watch,
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event as X11,
        randr::ConnectionExt as _,
        shape::{ConnectionExt as _, SK, SO},
        xproto::{ClipOrdering, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, Rectangle, WindowClass},
    },
    rust_connection::RustConnection,
};

use crate::{
    orb::{Mood, Orb, STOP_RADIUS, STOP_X, STOP_Y},
    theme,
};

/// Width and height of the orb with its glow, even at the loudest
const SIZE: f32 = 164.0;
/// Room for the text on each side. The orb stays in the middle, so nothing jumps when the text changes sides.
const TEXT: f32 = 250.0;
/// Radius that reacts to the mouse. Clicks next to it go to the window below.
const REACH: f32 = 34.0;
/// Distance to the edge of the screen in the beginning
const MARGIN: f32 = 88.0;
/// Held for longer than this, the orb listens. Until then it may still be a tap or a move, and the microphone stays off.
const HOLD: Duration = Duration::from_millis(250);
/// Someone who moves the mouse this far wants to move the orb.
const DRAG: f32 = 8.0;
/// The same while speaking, because a hand is never quite still while holding a button.
const DRAG_WHILE_SPEAKING: f32 = 60.0;
/// How long a message stays next to the orb.
const READING: Duration = Duration::from_secs(6);

/// What the orb shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub mood: Mood,
    /// No motion, not even during a color change
    pub still: bool,
    pub level: f32,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Event {
    Tap,
    Stop,
    /// Held to speak. `Release` or `Drag` follows.
    Hold,
    Release,
    /// It was the start of a move, not of a sentence.
    Drag,
    /// The new center in pixels of the X11 screen
    Moved(i32, i32),
    /// The process has ended.
    Gone(String),
}

/// If the handle is dropped, the orb disappears.
#[derive(Debug)]
pub struct Handle(watch::Sender<Look>);

impl Handle {
    pub fn show(&self, look: Look) {
        self.0.send_if_modified(|now| {
            let is_new = *now != look;
            *now = look;
            is_new
        });
    }
}

/// The stream always ends with [`Event::Gone`].
pub fn start(at: Option<(i32, i32)>, look: Look) -> (Handle, impl Stream<Item = Event> + Send + 'static) {
    let (show, looks) = watch::channel(look);
    let stream = iced::stream::channel(16, async move |mut out: Sender<Event>| {
        let why = attend(at, looks, &mut out).await.map_or_else(|e| e.to_string(), |()| String::new());
        let _ = out.send(Event::Gone(why)).await;
    });
    (Handle(show), stream)
}

async fn attend(at: Option<(i32, i32)>, mut looks: watch::Receiver<Look>, out: &mut Sender<Event>) -> std::io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("orb").args(at.into_iter().flat_map(|(x, y)| [x.to_string(), y.to_string()]));
    let mut child = command
        // Without Wayland, X11 is left. And a graphics card would be a waste for a picture this small.
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("ICED_BACKEND", "tiny-skia")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    looks.mark_changed();
    loop {
        tokio::select! {
            line = lines.next_line() => match line? {
                Some(line) => if let Ok(event) = serde_json::from_str(&line) {
                    let _ = out.send(event).await;
                },
                None => return Err(std::io::Error::other("The floating orb needs XWayland and is gone")),
            },
            changed = looks.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let look = serde_json::to_string(&*looks.borrow_and_update())?;
                stdin.write_all(format!("{look}\n").as_bytes()).await?;
            }
        }
    }
}

// From here on: the process of its own

#[derive(Clone, Debug)]
enum Message {
    Opened(window::Id),
    Window(window::Id, u64),
    Look(Look),
    /// The message has been there long enough.
    Read(u64),
    Mouse(Mouse),
    /// The orb has been pressed for [`HOLD`].
    Held(u64),
    Tick(Instant),
}

/// The left mouse button on the orb, with the position on the X11 screen
#[derive(Clone, Copy, Debug)]
enum Mouse {
    Down(i32, i32),
    Stop,
    Move(i32, i32),
    Up,
}

#[derive(Default)]
struct Floating {
    at: Option<(i32, i32)>,
    place: Option<Place>,
    orb: Orb,
    text: String,
    /// Counts the texts so that an old timer does not hide a new one.
    texts: u64,
    is_read: bool,
    touch: Option<Touch>,
    touches: u64,
    last_tick: Option<Instant>,
}

struct Touch {
    pointer: (i32, i32),
    center: (i32, i32),
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Could still become anything
    Press,
    Hold,
    Drag,
}

pub fn run(at: Option<(i32, i32)>) -> iced::Result {
    let settings = Settings { vsync: false, antialiasing: true, default_font: theme::FONT, ..Default::default() };
    let window = window::Settings {
        size: (SIZE + 2.0 * TEXT, SIZE).into(),
        // Only visible once it is in its place.
        visible: false,
        resizable: false,
        decorations: false,
        transparent: true,
        platform_specific: window::settings::PlatformSpecific {
            application_id: crate::launcher::ID.into(),
            // The window manager leaves such a window alone: always on top, on every workspace, never focused.
            override_redirect: true,
        },
        ..Default::default()
    };
    iced::application(move || (Floating { at, ..Default::default() }, Task::stream(looks())), Floating::update, Floating::view)
        .title("stoop orb")
        .theme(|_: &Floating| theme::theme())
        .style(|_, _| iced::theme::Style { background_color: iced::Color::TRANSPARENT, text_color: theme::TEXT })
        .subscription(Floating::subscription)
        .settings(settings)
        .window(window)
        .run()
}

/// If the control center ends, however that happens, its end of the pipe closes and the orb goes too.
fn looks() -> impl Stream<Item = Message> {
    let (looks, stream) = iced::futures::channel::mpsc::unbounded();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if let Ok(look) = serde_json::from_str(&line) {
                let _ = looks.unbounded_send(look);
            }
        }
        std::process::exit(0);
    });
    stream.map(Message::Look)
}

fn report(event: &Event) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", serde_json::to_string(event).unwrap_or_default()).and_then(|()| out.flush());
}

impl Floating {
    fn subscription(&self) -> Subscription<Message> {
        let clock = if self.orb.is_moving() { time::every(Duration::from_millis(33)).map(Message::Tick) } else { Subscription::none() };
        Subscription::batch([window::open_events().map(Message::Opened), clock])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Opened(id) => return window::raw_id::<Message>(id).map(move |raw| Message::Window(id, raw)),
            Message::Window(id, raw) => match Place::new(raw as u32, self.at) {
                Ok(mut place) => {
                    place.set_stop(self.orb.mood().activity().is_some());
                    let mouse = Task::stream(place.mouse()).map(Message::Mouse);
                    self.place = Some(place);
                    return Task::batch([window::set_mode(id, window::Mode::Windowed), mouse]);
                }
                Err(e) => {
                    eprintln!("The floating orb has no place: {e}");
                    std::process::exit(1);
                }
            },
            Message::Look(look) => {
                if let Some(place) = &mut self.place {
                    place.set_stop(look.mood.activity().is_some());
                }
                self.orb.show(look.mood, look.still);
                self.orb.hear(look.level);
                if !self.orb.is_moving() {
                    self.last_tick = None;
                }
                if look.text != self.text {
                    self.text = look.text;
                    self.texts += 1;
                    self.is_read = false;
                    let text = self.texts;
                    return Task::perform(tokio::time::sleep(READING), move |()| Message::Read(text));
                }
            }
            // "Listening" stays for as long as it is true.
            Message::Read(text) => self.is_read |= text == self.texts && self.orb.mood() != Mood::Listening,
            Message::Mouse(mouse) => {
                if let Some(event) = self.mouse(mouse) {
                    report(&event);
                }
                if matches!(mouse, Mouse::Down(..)) {
                    self.touches += 1;
                    let touch = self.touches;
                    return Task::perform(tokio::time::sleep(HOLD), move |()| Message::Held(touch));
                }
            }
            Message::Held(touch) => {
                if let Some(now) = &mut self.touch
                    && now.kind == Kind::Press
                    && touch == self.touches
                {
                    now.kind = Kind::Hold;
                    report(&Event::Hold);
                }
            }
            Message::Tick(now) => {
                let seconds = self.last_tick.map_or(0.016, |last| (now - last).as_secs_f32());
                self.last_tick = Some(now);
                self.orb.tick(seconds.min(0.1));
            }
        }
        Task::none()
    }

    fn mouse(&mut self, mouse: Mouse) -> Option<Event> {
        let place = self.place.as_mut()?;
        match mouse {
            Mouse::Stop => Some(Event::Stop),
            Mouse::Down(x, y) => {
                self.touch = Some(Touch { pointer: (x, y), center: place.center, kind: Kind::Press });
                None
            }
            Mouse::Move(x, y) => {
                let touch = self.touch.as_mut()?;
                let (x, y) = (x - touch.pointer.0, y - touch.pointer.1);
                let before = touch.kind;
                if is_far(x, y, place.scale, before) {
                    touch.kind = Kind::Drag;
                }
                if touch.kind == Kind::Drag {
                    place.show_at((touch.center.0 + x, touch.center.1 + y));
                }
                (before == Kind::Hold && touch.kind == Kind::Drag).then_some(Event::Drag)
            }
            Mouse::Up => Some(match self.touch.take()?.kind {
                Kind::Press => Event::Tap,
                Kind::Hold => Event::Release,
                Kind::Drag => {
                    place.move_handle();
                    Event::Moved(place.center.0, place.center.1)
                }
            }),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let is_left = self.place.as_ref().is_some_and(Place::is_text_left);
        let side = |is_here: bool| {
            let shown = is_here && !self.is_read && !self.text.is_empty() && self.orb.mood() != Mood::Listening;
            let bubble = shown.then(|| container(text(&self.text).size(13)).padding([7, 12]).style(theme::bubble));
            let side = container(bubble).width(TEXT).height(Length::Fill).align_y(iced::Alignment::Center);
            if is_left { side.align_x(iced::Alignment::End) } else { side }
        };
        row![side(is_left), container(self.orb.view(None, SIZE, true)).width(SIZE), side(!is_left)].into()
    }
}

fn is_far(x: i32, y: i32, scale: f32, kind: Kind) -> bool {
    let far = if kind == Kind::Hold { DRAG_WHILE_SPEAKING } else { DRAG };
    (x as f32).hypot(y as f32) > far * scale
}

/// Where the orb is. Everything here is in pixels of the X11 screen.
struct Place {
    x11: Arc<RustConnection>,
    window: u32,
    size: (i32, i32),
    /// Invisible and only as big as the orb, takes the mouse. It stays where it is while you drag: XWayland adds up the
    /// position of the mouse from that of the window, and while a window moves, the two do not fit together. The orb
    /// would jitter.
    handle: u32,
    reach: i32,
    stop: bool,
    /// Pixels per unit of length
    scale: f32,
    monitors: Vec<Monitor>,
    center: (i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Monitor {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

impl Place {
    fn new(window: u32, at: Option<(i32, i32)>) -> Result<Self, Box<dyn std::error::Error>> {
        let (x11, number) = x11rb::connect(None)?;
        let root = x11.setup().roots[number].root;
        let size = x11.get_geometry(window)?.reply()?;
        let scale = f32::from(size.height) / SIZE;
        // The primary monitor comes first.
        let mut monitors = x11.randr_get_monitors(root, true)?.reply()?.monitors;
        monitors.sort_by_key(|monitor| !monitor.primary);
        let monitors: Vec<_> = monitors
            .iter()
            .map(|m| Monitor { left: m.x.into(), top: m.y.into(), width: m.width.into(), height: m.height.into() })
            .collect();
        let first = *monitors.first().ok_or("no monitor")?;
        let margin = (MARGIN * scale) as i32;
        let corner = (first.left + first.width - margin, first.top + first.height - margin);

        // The window itself lets every click through to what is below.
        x11.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, window, 0, 0, &[])?.check()?;
        let reach = (REACH * scale) as i32;
        let side = size.height;
        let look = x11.get_window_attributes(window)?.reply()?;
        let hand = x11rb::cursor::Handle::new(&x11, number, &x11rb::resource_manager::new_from_default(&x11)?)?.reply()?;
        let options = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0)
            .border_pixel(0)
            .colormap(look.colormap)
            .cursor(hand.load_cursor(&x11, "hand2")?)
            .event_mask(EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::BUTTON1_MOTION);
        let handle = x11.generate_id()?;
        x11.create_window(size.depth, handle, root, 0, 0, side, side, 0, WindowClass::INPUT_OUTPUT, look.visual, &options)?.check()?;
        x11.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, handle, 0, 0, &disc(reach))?.check()?;

        let size = (size.width.into(), size.height.into());
        let mut place = Self { x11: Arc::new(x11), window, size, handle, reach, stop: false, scale, monitors, center: corner };
        place.show_at(at.unwrap_or(corner));
        place.move_handle();
        place.x11.map_window(handle)?.check()?;
        Ok(place)
    }

    /// What the mouse does with the orb. If XWayland ends, this process does too.
    fn mouse(&self) -> impl Stream<Item = Mouse> + use<> {
        let (out, stream) = iced::futures::channel::mpsc::unbounded();
        let x11 = self.x11.clone();
        let bottom = 2 * self.reach;
        std::thread::spawn(move || {
            while let Ok(event) = x11.wait_for_event() {
                let mouse = match event {
                    X11::ButtonPress(at) if at.detail == 1 && i32::from(at.event_y) > bottom => Mouse::Stop,
                    X11::ButtonPress(at) if at.detail == 1 => Mouse::Down(at.root_x.into(), at.root_y.into()),
                    X11::MotionNotify(at) => Mouse::Move(at.root_x.into(), at.root_y.into()),
                    X11::ButtonRelease(at) if at.detail == 1 => Mouse::Up,
                    _ => continue,
                };
                let _ = out.unbounded_send(mouse);
            }
            std::process::exit(1);
        });
        stream
    }

    /// Moves the orb, but never so far that you can no longer reach it.
    fn show_at(&mut self, center: (i32, i32)) {
        self.center = within(&self.monitors, center, (74.0 * self.scale).ceil() as i32);
        self.put(self.window, (self.size.0 / 2, self.size.1 / 2));
    }

    fn set_stop(&mut self, visible: bool) {
        if self.stop == visible {
            return;
        }
        self.stop = visible;
        let rows = hit_area(self.reach, self.scale, visible);
        let _ = self.x11.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, self.handle, 0, 0, &rows);
        let _ = self.x11.flush();
    }

    fn move_handle(&self) {
        self.put(self.handle, (self.reach, self.reach));
    }

    fn put(&self, window: u32, middle: (i32, i32)) {
        let to = ConfigureWindowAux::new().x(self.center.0 - middle.0).y(self.center.1 - middle.1);
        let _ = self.x11.configure_window(window, &to);
        let _ = self.x11.flush();
    }

    /// The text goes to the side with more room.
    fn is_text_left(&self) -> bool {
        let monitor = self.monitors.iter().find(|monitor| monitor.nearest(self.center, 0) == self.center);
        monitor.is_none_or(|monitor| self.center.0 > monitor.left + monitor.width / 2)
    }
}

impl Monitor {
    fn nearest(&self, (x, y): (i32, i32), margin: i32) -> (i32, i32) {
        let fit = |at: i32, start: i32, length: i32| at.min(start + length - 1 - margin).max(start + margin);
        (fit(x, self.left, self.width), fit(y, self.top, self.height))
    }
}

/// The nearest point that keeps the margin on one of the monitors.
fn within(monitors: &[Monitor], at: (i32, i32), margin: i32) -> (i32, i32) {
    let way = |to: &(i32, i32)| i64::from(to.0 - at.0).pow(2) + i64::from(to.1 - at.1).pow(2);
    monitors.iter().map(|monitor| monitor.nearest(at, margin)).min_by_key(way).unwrap_or(at)
}

/// Keep the caption click-through. Only the cloud and the visible stop button take input.
fn hit_area(reach: i32, scale: f32, stop: bool) -> Vec<Rectangle> {
    let mut rows = disc(reach);
    if stop {
        let radius = (STOP_RADIUS * scale).round() as i32;
        rows.extend(disc(radius).into_iter().map(|mut row| {
            row.x += (reach - radius + (STOP_X * scale).round() as i32) as i16;
            row.y += (reach - radius + (STOP_Y * scale).round() as i32) as i16;
            row
        }));
    }
    rows
}

/// A disc, one rectangle per row
fn disc(radius: i32) -> Vec<Rectangle> {
    let rows = -radius..=radius;
    rows.map(|y| {
        let half = ((radius * radius - y * y) as f32).sqrt() as i32;
        Rectangle { x: (radius - half) as i16, y: (radius + y) as i16, width: (2 * half + 1) as u16, height: 1 }
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Monitor = Monitor { left: 0, top: 0, width: 1920, height: 1080 };
    const RIGHT: Monitor = Monitor { left: 1920, top: 200, width: 1280, height: 720 };

    #[test]
    fn stays_within_reach() {
        let both = [LEFT, RIGHT];
        assert_eq!(within(&both, (500, 500), 34), (500, 500));
        assert_eq!(within(&both, (-50, 5000), 34), (34, 1045));
        // A place on a monitor that is gone
        assert_eq!(within(&[LEFT], (2500, 500), 34), (1885, 500));
        assert_eq!(within(&both, (2500, 500), 34), (2500, 500));
        assert_eq!(within(&both, (2500, 0), 34), (2500, 234));
    }

    #[test]
    fn a_shaking_hand_does_not_end_a_sentence() {
        assert!(!is_far(5, 5, 1.0, Kind::Press) && is_far(9, 0, 1.0, Kind::Press) && !is_far(9, 0, 2.0, Kind::Press));
        assert!(!is_far(30, 30, 1.0, Kind::Hold) && is_far(-50, 50, 1.0, Kind::Hold));
    }

    #[test]
    fn only_the_orb_takes_clicks() {
        let rows = disc(34);
        assert_eq!(rows.len(), 69);
        assert_eq!((rows[0].x, rows[0].width), (34, 1));
        assert_eq!((rows[34].x, rows[34].y, rows[34].width), (0, 34, 69));
    }

    #[test]
    fn stop_target_matches_the_visible_button() {
        for scale in [1.0, 1.25, 2.0] {
            let reach = (REACH * scale) as i32;
            let hits = |visible, x: f32, y: f32| {
                let x = reach + (x * scale).round() as i32;
                let y = reach + (y * scale).round() as i32;
                hit_area(reach, scale, visible)
                    .iter()
                    .any(|r| i32::from(r.y) == y && (i32::from(r.x)..i32::from(r.x) + i32::from(r.width)).contains(&x))
            };
            assert!(hits(true, STOP_X, STOP_Y));
            assert!(!hits(false, STOP_X, STOP_Y));
            assert!(!hits(true, -12.0, STOP_Y));
            assert!(hits(false, 0.0, 0.0));
        }
    }

    #[test]
    fn both_sides_understand_each_other() {
        for event in [Event::Tap, Event::Stop, Event::Moved(-3, 40)] {
            assert_eq!(serde_json::from_str::<Event>(&serde_json::to_string(&event).unwrap()).unwrap(), event);
        }
        let look = Look { mood: Mood::Listening, still: false, level: 0.5, text: "Listening".into() };
        assert_eq!(serde_json::from_str::<Look>(&serde_json::to_string(&look).unwrap()).unwrap(), look);
    }
}
