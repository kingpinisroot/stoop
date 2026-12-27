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
    Element, Length, Settings, Size, Subscription, Task, advanced,
    advanced::{
        graphics::text::Paragraph,
        text::{Paragraph as _, Shaping, Text, Wrapping},
    },
    futures::{SinkExt, Stream, StreamExt, channel::mpsc::Sender},
    time,
    widget::{column, container, mouse_area, pin, row, stack, text},
    window,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, watch},
};
use unicode_segmentation::UnicodeSegmentation;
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
    marker::{self, Target},
    orb::{Mood, Orb, STOP_RADIUS, STOP_X, STOP_Y},
    theme,
};

/// Width and height of the orb with its glow, even at the loudest
const SIZE: f32 = 164.0;
/// Room for the text on each side. The orb stays in the middle, so nothing jumps when the text changes sides.
const TEXT: f32 = 250.0;
/// Height of the window: the orb in the middle, and room for the answer below and above it
const HEIGHT: f32 = 304.0;
const WIDTH: f32 = SIZE + 2.0 * TEXT;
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

/// Width of the text of an answer. Longer ones wrap.
const ANSWER: f32 = 292.0;
/// An answer never has more lines than this. The whole text is in the control center.
const ANSWER_LINES: usize = 3;
const ANSWER_SIZE: f32 = 14.0;
const ANSWER_LINE: f32 = 19.0;
/// Inner margin of the answer pill, sideways and up
const PADDING: (f32, f32) = (14.0, 8.0);
/// From the center of the orb to the answer, just past the cloud
const NEAR: f32 = 47.0;
/// The same below the pill that says "Speaking"
const FAR: f32 = 76.0;
/// The answer stays this far away from the edge of the monitor.
const EDGE: f32 = 8.0;
/// Seconds per character while an answer appears
const PACE: f32 = 0.025;
/// After this many characters it goes faster, so that a long answer does not feel slow.
const UNHURRIED: usize = 36;
const HURRY: f32 = 0.009;

/// What the orb shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub mood: Mood,
    /// No motion, not even during a color change
    pub still: bool,
    pub level: f32,
    pub text: String,
    /// The result of the last run. It stays until it is gone from here.
    pub answer: Option<Answer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// Every run has its own, so the same words from the next one count as a new answer.
    pub id: u64,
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
    /// A click on the answer
    Dismiss,
    /// The new center in pixels of the X11 screen
    Moved(i32, i32),
    /// Nothing of this marker and of those before it is visible anymore.
    Unmarked(u64),
    /// The process has ended.
    Gone(String),
}

/// One line to the process
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Mark { mark: Target },
    Look(Look),
}

/// If the handle is dropped, the orb disappears.
#[derive(Debug)]
pub struct Handle(watch::Sender<Look>, mpsc::UnboundedSender<Target>);

impl Handle {
    pub fn show(&self, look: Look) {
        self.0.send_if_modified(|now| {
            let is_new = *now != look;
            *now = look;
            is_new
        });
    }

    /// Without a process, but with everything that would be marked there
    #[cfg(test)]
    pub fn fake() -> (Self, mpsc::UnboundedReceiver<Target>) {
        let (mark, marks) = mpsc::unbounded_channel();
        (Self(watch::channel(Look::default()).0, mark), marks)
    }

    /// Shows where the agent clicks. [`Event::Unmarked`] follows.
    pub fn mark(&self, target: Target) {
        let _ = self.1.send(target);
    }
}

/// The stream always ends with [`Event::Gone`].
pub fn start(at: Option<(i32, i32)>, look: Look) -> (Handle, impl Stream<Item = Event> + Send + 'static) {
    let (show, looks) = watch::channel(look);
    let (mark, marks) = mpsc::unbounded_channel();
    let stream = iced::stream::channel(16, async move |mut out: Sender<Event>| {
        let why = attend(at, looks, marks, &mut out).await.map_or_else(|e| e.to_string(), |()| String::new());
        let _ = out.send(Event::Gone(why)).await;
    });
    (Handle(show, mark), stream)
}

async fn attend(
    at: Option<(i32, i32)>,
    mut looks: watch::Receiver<Look>,
    mut marks: mpsc::UnboundedReceiver<Target>,
    out: &mut Sender<Event>,
) -> std::io::Result<()> {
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
            Some(mark) = marks.recv() => {
                let mark = serde_json::to_string(&Line::Mark { mark })?;
                stdin.write_all(format!("{mark}\n").as_bytes()).await?;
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
    /// A click on the answer
    Dismiss,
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
    pill: Option<Pill>,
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

/// The answer next to the orb. It has its final size from the start, only the characters appear one after another.
struct Pill {
    id: u64,
    lines: Vec<String>,
    size: (f32, f32),
    /// Characters as a reader counts them, over all lines
    count: usize,
    shown: usize,
    /// Seconds since it began to appear
    time: f32,
    /// It leaves room for the pill below the orb. Once it does, it stays there, so it does not jump.
    is_far: bool,
}

impl Pill {
    fn new(answer: &Answer, still: bool, measure: impl Fn(&str) -> f32) -> Self {
        let lines = wrap(&answer.text, ANSWER, ANSWER_LINES, &measure);
        let width = lines.iter().map(|line| measure(line)).fold(0.0, f32::max).ceil();
        let count = lines.iter().map(|line| line.graphemes(true).count()).sum();
        let size = (width + 2.0 * PADDING.0, lines.len() as f32 * ANSWER_LINE + 2.0 * PADDING.1);
        Self { id: answer.id, lines, size, count, shown: if still { count } else { 0 }, time: 0.0, is_far: false }
    }

    fn is_revealing(&self) -> bool {
        self.shown < self.count
    }

    fn tick(&mut self, seconds: f32) {
        self.time += seconds;
        let slow = UNHURRIED as f32 * PACE;
        let shown = if self.time < slow { self.time / PACE } else { UNHURRIED as f32 + (self.time - slow) / HURRY };
        self.shown = (shown as usize).min(self.count);
    }

    /// What of each line is visible. A character never appears in halves.
    fn visible(&self) -> impl Iterator<Item = &str> {
        let mut left = self.shown;
        self.lines.iter().map(move |line| {
            let end = line.grapheme_indices(true).nth(left).map_or(line.len(), |(at, _)| at);
            left = left.saturating_sub(line.graphemes(true).count());
            &line[..end]
        })
    }
}

/// Breaks a text into lines. What does not fit into `most` of them is cut off after a whole word.
fn wrap(text: &str, width: f32, most: usize, measure: &impl Fn(&str) -> f32) -> Vec<String> {
    let mut lines = vec![String::new()];
    'words: for word in text.split_whitespace() {
        let line = lines.last_mut().expect("there is always one");
        let longer = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
        if measure(&longer) <= width {
            *line = longer;
            continue;
        }
        if !line.is_empty() {
            lines.push(String::new());
        }
        // Only a word that is wider than a whole line breaks in the middle, for example a link.
        for piece in word.graphemes(true) {
            if lines.len() > most {
                break 'words;
            }
            let line = lines.last_mut().expect("there is always one");
            if !line.is_empty() && measure(&format!("{line}{piece}")) > width {
                lines.push(piece.to_owned());
            } else {
                line.push_str(piece);
            }
        }
    }
    if lines.len() > most {
        lines.truncate(most);
        let last = lines.last_mut().expect("there is always one");
        while !last.is_empty() && measure(&format!("{last}…")) > width {
            let end = last.rfind(' ').or_else(|| last.grapheme_indices(true).next_back().map(|(at, _)| at));
            last.truncate(end.unwrap_or(0));
        }
        last.truncate(last.trim_end_matches([' ', ',', ';', ':', '.', '-', '–']).len());
        last.push('…');
    }
    lines.retain(|line| !line.is_empty());
    lines
}

/// Exactly as wide as it is drawn later
fn measure(line: &str) -> f32 {
    let text = Text {
        content: line,
        bounds: Size::INFINITE,
        size: ANSWER_SIZE.into(),
        line_height: iced::Pixels(ANSWER_LINE).into(),
        font: theme::FONT,
        align_x: advanced::text::Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: Shaping::Advanced,
        wrapping: Wrapping::None,
    };
    Paragraph::with_text(text).min_width()
}

pub fn run(at: Option<(i32, i32)>) -> iced::Result {
    let settings = Settings { vsync: false, antialiasing: true, default_font: theme::FONT, ..Default::default() };
    let window = window::Settings {
        size: (WIDTH, HEIGHT).into(),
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
        let marker = marker::start(|id| report(&Event::Unmarked(id)));
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            match serde_json::from_str(&line) {
                Ok(Line::Mark { mark }) => drop(marker.send(mark)),
                Ok(Line::Look(look)) => drop(looks.unbounded_send(look)),
                Err(_) => {}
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
    /// Only while something moves. An answer that is there completely needs no clock and no picture.
    fn is_ticking(&self) -> bool {
        self.orb.is_moving() || self.is_revealing()
    }

    fn is_revealing(&self) -> bool {
        self.pill.as_ref().is_some_and(Pill::is_revealing)
    }

    fn answer(&mut self, look: &Look) {
        let is_active = look.mood.activity().is_some();
        self.pill = look.answer.as_ref().map(|answer| match self.pill.take() {
            Some(pill) if pill.id == answer.id => pill,
            _ => Pill::new(answer, look.still, measure),
        });
        if let Some(pill) = &mut self.pill {
            pill.is_far |= is_active;
            if look.still {
                pill.shown = pill.count;
            }
        }
        self.pill = self.pill.take().filter(|pill| pill.count > 0);
        self.set_answer();
    }

    /// Tells the place where the answer takes clicks.
    fn set_answer(&mut self) {
        if let Some(place) = &mut self.place {
            place.set_answer(self.pill.as_ref().map(|pill| (pill.size, pill.is_far)));
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let clock = if self.is_ticking() { time::every(Duration::from_millis(33)).map(Message::Tick) } else { Subscription::none() };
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
                    self.set_answer();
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
                self.answer(&look);
                if !self.is_ticking() {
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
            // It disappears with the next look. The control center decides, as always.
            Message::Dismiss => report(&Event::Dismiss),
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
                if self.orb.is_moving() {
                    self.orb.tick(seconds.min(0.1));
                }
                if let Some(pill) = &mut self.pill {
                    pill.tick(seconds.min(0.1));
                }
                if !self.is_ticking() {
                    self.last_tick = None;
                }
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
        let orb = row![side(is_left), container(self.orb.view(None, SIZE, true)).width(SIZE), side(!is_left)].height(SIZE);
        let orb = container(orb).center_y(Length::Fill);
        let answer = self.pill.as_ref().zip(self.place.as_ref().and_then(|place| place.answer)).map(|(pill, at)| {
            let line = |line| {
                let line = text(line).size(ANSWER_SIZE).line_height(iced::Pixels(ANSWER_LINE));
                line.shaping(Shaping::Advanced).wrapping(Wrapping::None).into()
            };
            let lines = column(pill.visible().map(line));
            let pill = container(lines).width(pill.size.0).height(pill.size.1).padding([PADDING.1, PADDING.0]).style(theme::answer);
            pin(mouse_area(pill).interaction(iced::mouse::Interaction::Pointer).on_press(Message::Dismiss)).x(at.x).y(at.y)
        });
        stack![orb, answer].into()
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
    /// Size of the answer and whether it keeps a distance to the orb
    wanted: Option<((f32, f32), bool)>,
    /// Where the answer is in the window. Only there the window takes clicks.
    answer: Option<iced::Rectangle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Monitor {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Place {
    fn new(window: u32, at: Option<(i32, i32)>) -> Result<Self, Box<dyn std::error::Error>> {
        let (x11, number) = x11rb::connect(None)?;
        let root = x11.setup().roots[number].root;
        let size = x11.get_geometry(window)?.reply()?;
        let scale = f32::from(size.height) / HEIGHT;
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
        let side = (SIZE * scale).ceil() as u16;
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
        let x11 = Arc::new(x11);
        let mut place = Self { x11, window, size, handle, reach, stop: false, scale, monitors, center: corner, wanted: None, answer: None };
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
        self.set_answer(self.wanted);
    }

    /// The orb stays where it is, the answer finds its place around it.
    fn set_answer(&mut self, wanted: Option<((f32, f32), bool)>) {
        self.wanted = wanted;
        let answer = wanted.map(|(size, is_far)| beside(&self.monitors, self.center, self.scale, size, is_far));
        if answer == self.answer {
            return;
        }
        self.answer = answer;
        let area = answer.map(|at| click_area(at, self.scale));
        let _ = self.x11.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, self.window, 0, 0, area.as_slice());
        let _ = self.x11.flush();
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
        let monitor = around(&self.monitors, self.center);
        monitor.is_none_or(|monitor| self.center.0 > monitor.left + monitor.width / 2)
    }
}

impl Monitor {
    fn nearest(&self, (x, y): (i32, i32), margin: i32) -> (i32, i32) {
        let fit = |at: i32, start: i32, length: i32| at.min(start + length - 1 - margin).max(start + margin);
        (fit(x, self.left, self.width), fit(y, self.top, self.height))
    }
}

/// The monitor that contains this point
fn around(monitors: &[Monitor], at: (i32, i32)) -> Option<&Monitor> {
    monitors.iter().find(|monitor| monitor.nearest(at, 0) == at)
}

/// Where an answer of this size goes, in the coordinates of the window: below the orb, or above it if there is no room
/// on the monitor, and never past its edges.
fn beside(monitors: &[Monitor], center: (i32, i32), scale: f32, (width, height): (f32, f32), is_far: bool) -> iced::Rectangle {
    let below = if is_far { FAR } else { NEAR };
    let (mut x, mut y) = (-width / 2.0, below);
    if let Some(monitor) = around(monitors, center) {
        // Distances from the orb to the edges, in units of length
        let to = |edge: i32, from: i32| (edge - from) as f32 / scale;
        let (left, right) = (to(monitor.left, center.0), to(monitor.left + monitor.width, center.0));
        x = x.min(right - EDGE - width).max(left + EDGE);
        if below + height + EDGE > to(monitor.top + monitor.height, center.1) {
            y = -NEAR - height;
        }
    }
    // Whole pixels, otherwise the text would be blurred.
    let snap = |at: f32| (at * scale).round() / scale;
    iced::Rectangle { x: snap(WIDTH / 2.0 + x), y: snap(HEIGHT / 2.0 + y), width, height }
}

fn click_area(at: iced::Rectangle, scale: f32) -> Rectangle {
    let px = |length: f32| (length * scale).round();
    Rectangle { x: px(at.x) as i16, y: px(at.y) as i16, width: px(at.width) as u16, height: px(at.height) as u16 }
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
        for event in [Event::Tap, Event::Stop, Event::Dismiss, Event::Moved(-3, 40), Event::Unmarked(7)] {
            assert_eq!(serde_json::from_str::<Event>(&serde_json::to_string(&event).unwrap()).unwrap(), event);
        }
        let look = Look { mood: Mood::Listening, still: false, level: 0.5, text: "Listening".into(), answer: Some(answer(3, "4,2 GiB")) };
        let line = serde_json::to_string(&look).unwrap();
        assert!(matches!(serde_json::from_str(&line), Ok(Line::Look(read)) if read == look));
        let desktop = marker::Area { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 };
        let target = Target { id: 7, at: (0.25, 0.5), to: Some((0.75, 1.0)), desktop, until: 9, pulse: true };
        let line = serde_json::to_string(&Line::Mark { mark: target }).unwrap();
        assert!(matches!(serde_json::from_str(&line), Ok(Line::Mark { mark }) if mark == target));
    }

    fn answer(id: u64, text: &str) -> Answer {
        Answer { id, text: text.into() }
    }

    /// Ten units per character, so a line of an answer has 29 of them.
    fn wide(line: &str) -> f32 {
        line.graphemes(true).count() as f32 * 10.0
    }

    fn lines(text: &str) -> Vec<String> {
        wrap(text, ANSWER, ANSWER_LINES, &wide)
    }

    #[test]
    fn long_answers_end_after_a_whole_word_in_the_third_line() {
        assert_eq!(lines("  6.4 GiB\n of\t16 GiB  free "), ["6.4 GiB of 16 GiB free"]);
        assert_eq!(lines(" \n "), [""; 0]);
        // Exactly three full lines are not cut off.
        let full = ["a".repeat(29), "b".repeat(29), "c".repeat(29)];
        assert_eq!(lines(&full.join(" ")), full);
        let long = lines(&"Größe, 😀 naïve ".repeat(40));
        assert_eq!(
            long,
            ["Größe, 😀 naïve Größe, 😀 naïve", "Größe, 😀 naïve Größe, 😀 naïve", "Größe, 😀 naïve Größe, 😀…"].map(str::to_owned)
        );
        for text in ["👩‍👩‍👧‍👦".repeat(200), "https://example.org/ä".repeat(40), "e\u{301}".repeat(300), "日本語".repeat(99)]
        {
            let lines = lines(&text);
            assert_eq!(lines.len(), ANSWER_LINES);
            assert!(lines.iter().all(|line| wide(line) <= ANSWER) && lines[2].ends_with('…'), "{lines:?}");
            assert!(text.starts_with(lines.concat().trim_end_matches('…')), "nothing breaks in the middle of a character");
        }
    }

    #[test]
    fn the_real_font_fits_into_the_pill() {
        let text = "Der Arbeitsspeicher hat 16 GiB, davon sind 6,4 GiB frei 😀. ".repeat(8);
        let pill = Pill::new(&answer(1, &text), false, measure);
        assert_eq!(pill.lines.len(), ANSWER_LINES);
        assert!(pill.size.0 > 200.0 && pill.size.0 <= ANSWER + 1.0 + 2.0 * PADDING.0);
        // Everything has to fit into the window, wherever it goes.
        assert!(FAR + pill.size.1 <= HEIGHT / 2.0);
    }

    /// The seconds until the answer is there, at 30 frames per second
    fn reveal(pill: &mut Pill) -> f32 {
        let (mut seconds, mut before) = (0.0, String::new());
        while pill.is_revealing() {
            pill.tick(0.033);
            seconds += 0.033;
            let now: String = pill.visible().collect();
            assert!(now.starts_with(&before), "it only grows at its end");
            before = now;
        }
        assert_eq!(before, pill.lines.concat());
        seconds
    }

    #[test]
    fn an_answer_appears_from_left_to_right_and_briskly() {
        let mut pill = Pill::new(&answer(1, "6,4 GiB frei 👩‍👩‍👧‍👦 e\u{301}"), false, wide);
        assert_eq!((pill.shown, pill.visible().collect::<String>()), (0, String::new()));
        pill.tick(0.1);
        assert_eq!(pill.visible().collect::<String>(), "6,4 ");
        assert!(reveal(&mut pill) < 0.6);
        // It has its final size and its lines from the start.
        let mut long = Pill::new(&answer(2, &"Wort ".repeat(60)), false, wide);
        assert_eq!((long.visible().count(), long.size.1), (3, 3.0 * ANSWER_LINE + 2.0 * PADDING.1));
        let took = reveal(&mut long);
        assert!((1.0..1.8).contains(&took), "{took}");
    }

    fn look(floating: &mut Floating, mood: Mood, still: bool, answer: Option<Answer>) {
        let _ = floating.update(Message::Look(Look { mood, still, answer, ..Default::default() }));
    }

    /// Runs the clock for as long as the subscription would, and returns the number of ticks.
    fn run_clock(floating: &mut Floating) -> usize {
        let (mut now, mut ticks) = (Instant::now(), 0);
        while floating.is_ticking() && ticks < 1000 {
            now += Duration::from_millis(33);
            ticks += 1;
            let _ = floating.update(Message::Tick(now));
        }
        ticks
    }

    #[test]
    fn the_clock_stops_as_soon_as_the_answer_is_there_and_the_answer_stays() {
        let mut floating = Floating::default();
        look(&mut floating, Mood::Idle, false, None);
        run_clock(&mut floating);
        assert!(!floating.is_ticking());
        look(&mut floating, Mood::Idle, false, Some(answer(1, "6.4 GiB free")));
        assert!(floating.is_ticking() && !floating.orb.is_moving());
        let ticks = run_clock(&mut floating);
        assert!((8..15).contains(&ticks), "{ticks}");
        assert!(!floating.is_ticking() && floating.last_tick.is_none());
        // Nothing hides it: not the timer of the notes, and not a look that says the same.
        let _ = floating.update(Message::Read(floating.texts));
        look(&mut floating, Mood::Idle, false, Some(answer(1, "6.4 GiB free")));
        let pill = floating.pill.as_ref().unwrap();
        assert!(pill.shown == pill.count && !floating.is_ticking());
        // The same words from the next run appear anew.
        look(&mut floating, Mood::Idle, false, Some(answer(2, "6.4 GiB free")));
        assert!(floating.pill.as_ref().unwrap().shown == 0 && floating.is_ticking());
        look(&mut floating, Mood::Idle, false, None);
        assert!(floating.pill.is_none() && !floating.is_ticking());
    }

    #[test]
    fn without_animations_the_answer_is_there_at_once() {
        let mut floating = Floating::default();
        look(&mut floating, Mood::Idle, true, Some(answer(1, "6.4 GiB free")));
        assert!(!floating.is_ticking() && !floating.is_revealing());
        look(&mut floating, Mood::Idle, true, Some(answer(2, " ")));
        assert!(floating.pill.is_none());
    }

    #[test]
    fn an_answer_does_not_jump_when_the_speech_ends() {
        let mut floating = Floating::default();
        look(&mut floating, Mood::Speaking, false, Some(answer(1, "ok")));
        assert!(floating.pill.as_ref().unwrap().is_far);
        look(&mut floating, Mood::Idle, false, Some(answer(1, "ok")));
        assert!(floating.pill.as_ref().unwrap().is_far);
    }

    #[test]
    fn an_answer_never_leaves_the_monitor() {
        let both = [LEFT, RIGHT];
        let below = |at: &iced::Rectangle| at.y > HEIGHT / 2.0;
        // With room everywhere it is centered below the orb.
        let at = beside(&both, (900, 500), 1.0, (200.0, 35.0), false);
        assert_eq!((at.x, at.y), (WIDTH / 2.0 - 100.0, HEIGHT / 2.0 + NEAR));
        // In the corner where the orb starts there is only room for one line.
        let corner = (1920 - MARGIN as i32, 1080 - MARGIN as i32);
        assert!(!below(&beside(&both, corner, 1.0, (320.0, 73.0), false)));
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for size in [(60.0, 35.0), (320.0, 35.0), (320.0, 73.0)] {
                for is_far in [false, true] {
                    for (monitor, x, y) in both.iter().flat_map(|m| (0..=8).flat_map(move |x| (0..=8).map(move |y| (m, x, y)))) {
                        let corner = (monitor.left + monitor.width * x / 8, monitor.top + monitor.height * y / 8);
                        let center = within(&[*monitor], corner, (74.0 * scale) as i32);
                        let at = beside(&both, center, scale, size, is_far);
                        // It stays inside the window, off the orb and on the monitor.
                        assert!(at.x >= 0.0 && at.x + at.width <= WIDTH && at.y >= 0.0 && at.y + at.height <= HEIGHT, "{at:?}");
                        let distance = if below(&at) { at.y - HEIGHT / 2.0 } else { HEIGHT / 2.0 - at.y - at.height };
                        assert!(distance >= if is_far && below(&at) { FAR } else { NEAR } - 1.0, "{at:?}");
                        let area = click_area(at, scale);
                        let middle = ((WIDTH * scale) as i32 / 2, (HEIGHT * scale) as i32 / 2);
                        let (left, top) = (center.0 - middle.0 + i32::from(area.x), center.1 - middle.1 + i32::from(area.y));
                        let (right, bottom) = (left + i32::from(area.width), top + i32::from(area.height));
                        assert!(left >= monitor.left && right <= monitor.left + monitor.width, "{center:?} {area:?}");
                        assert!(top >= monitor.top && bottom <= monitor.top + monitor.height, "{center:?} {area:?}");
                        // Below whenever there is room.
                        let room = (monitor.top + monitor.height - center.1) as f32 / scale;
                        assert_eq!(below(&at), room >= if is_far { FAR } else { NEAR } + size.1 + EDGE);
                    }
                }
            }
        }
    }
}
