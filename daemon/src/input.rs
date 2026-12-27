//! Mouse and keyboard via EIS (libei protocol) from the RemoteDesktop session.

use std::{
    collections::HashMap,
    fs::File,
    io,
    os::{fd::OwnedFd, unix::fs::FileExt, unix::net::UnixStream},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use reis::{
    PendingRequestResult, ei,
    event::{Connection, Device, DeviceCapability, EiEvent, EiEventConverter, Keymap},
    handshake::EiHandshaker,
};
use rustix::{
    event::{PollFd, PollFlags, poll},
    io::retry_on_intr,
    time::{ClockId, clock_gettime},
};
use tokio::{
    sync::watch,
    time::{sleep, timeout},
};
use xkbcommon::xkb;

use crate::{guard::Stroke, log};

const HOLD: Duration = Duration::from_millis(20);
const DOUBLE_CLICK_GAP: Duration = Duration::from_millis(60);
/// Programs only see a drag if the pointer moves with the button down. These are its steps and how long each takes.
const DRAG_STEPS: std::ops::RangeInclusive<f64> = 12.0..=40.0;
const DRAG_STEP: Duration = Duration::from_millis(8);
/// Before the button goes up again, so that the target under the pointer has noticed what hangs over it.
const DRAG_DWELL: Duration = Duration::from_millis(80);
/// Nothing stays held for longer, even if the agent forgets about it.
const LONGEST_HOLD: Duration = Duration::from_secs(30);

/// State of the EIS connection. Mutter replaces devices, for example when the keyboard layout changes.
#[derive(Clone, Default)]
struct Seat {
    connection: Option<Connection>,
    /// With the area of every picture stream, in their order
    pointer: Option<(Arc<Pad>, Vec<Area>)>,
    keyboard: Option<(Arc<Pad>, Arc<Keys>)>,
    layout: u32,
    /// Why the areas do not fit to the streams
    problem: Option<String>,
}

/// The screen area of a stream in the coordinates of the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// A place on one of the shared screens: the number of its stream and the fractions of its width and height, 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub stream: usize,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    fn code(self) -> u32 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Left => "left button",
            Self::Right => "right button",
            Self::Middle => "middle button",
        }
    }
}

/// Keys that may be held during a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    Super,
}

impl Modifier {
    fn name(self) -> &'static str {
        match self {
            Self::Ctrl => "ctrl",
            Self::Shift => "shift",
            Self::Alt => "alt",
            Self::Super => "super",
        }
    }
}

pub struct Input {
    seat: watch::Receiver<Seat>,
    holding: Arc<Holding>,
}

impl Input {
    /// The `mapping_ids` connect the pointer areas with the picture streams of the same session. If it `is_strict`,
    /// a stream without its own area is an error. Otherwise a single one takes what there is.
    pub async fn start(fd: OwnedFd, mapping_ids: Vec<Option<String>>, is_strict: bool) -> Result<Self, String> {
        let (tx, mut seat) = watch::channel(Seat::default());
        // The thread ends as soon as Mutter closes the connection, at the latest with the portal session.
        let reader =
            move || log!("EIS ended: {}", follow(fd, &Streams { mapping_ids, is_strict }, &tx).err().unwrap_or_else(|| "closed".into()));
        std::thread::Builder::new().name("stoopd-eis".into()).spawn(reader).map_err(|e| e.to_string())?;
        let ready = timeout(Duration::from_secs(3), seat.wait_for(|s| s.problem.is_some() || s.pointer.is_some() && s.keyboard.is_some()));
        match ready.await.map(|r| r.map(|s| s.problem.clone())) {
            Ok(Ok(None)) => Ok(Self { seat, holding: Arc::default() }),
            Ok(Ok(Some(problem))) => Err(problem),
            Ok(Err(_)) => Err("the EIS connection ended while it was being set up".into()),
            Err(_) => Err("GNOME did not provide mouse and keyboard within 3 s".into()),
        }
    }

    pub async fn move_to(&self, to: Spot) -> Result<(), String> {
        let (action, areas) = self.pointer()?;
        action.move_to(place(&areas, to)?)
    }

    pub async fn click(&self, at: Spot, button: Button, count: u32, modifiers: &[Modifier]) -> Result<(), String> {
        let (mut action, areas) = self.pointer()?;
        self.is_free(button)?;
        action.move_to(place(&areas, at)?)?;
        // Click only after the pointer event so that hover states are in place.
        sleep(HOLD).await;
        // Dropped after the button in any case, so a program never sees the end of the click without them.
        let _keys = self.press_all(modifiers).await?;
        for n in 0..count {
            if n > 0 {
                sleep(DOUBLE_CLICK_GAP).await;
            }
            action.press(Held::Button(button.code()))?;
            sleep(HOLD).await;
            action.release_all()?;
        }
        if !modifiers.is_empty() {
            sleep(HOLD).await;
        }
        Ok(())
    }

    /// Presses the button at the first place, moves to the second one in small steps and lets go there.
    pub async fn drag(&self, from: Spot, to: Spot, button: Button, modifiers: &[Modifier]) -> Result<(), String> {
        let (mut action, areas) = self.pointer()?;
        self.is_free(button)?;
        let (from, to) = (place(&areas, from)?, place(&areas, to)?);
        action.move_to(from)?;
        sleep(HOLD).await;
        let _keys = self.press_all(modifiers).await?;
        action.press(Held::Button(button.code()))?;
        sleep(HOLD * 2).await;
        action.glide(from, to).await?;
        sleep(DRAG_DWELL).await;
        action.release_all()?;
        sleep(HOLD).await;
        Ok(())
    }

    /// Notches of the mouse wheel, positive is to the right and down.
    pub async fn scroll(&self, at: Spot, dx: i32, dy: i32) -> Result<(), String> {
        let (action, areas) = self.pointer()?;
        action.move_to(place(&areas, at)?)?;
        sleep(HOLD).await;
        for n in 0..dx.unsigned_abs().max(dy.unsigned_abs()) as i32 {
            let step = |delta: i32| if n < delta.abs() { 120 * delta.signum() } else { 0 };
            action.grip.0.send(Event::Wheel(step(dx), step(dy)))?;
            sleep(Duration::from_millis(12)).await;
        }
        Ok(())
    }

    /// A key combination such as `ctrl+shift+t` or a single key such as `Enter`.
    pub async fn chord(&self, chord: &str) -> Result<(), String> {
        let (mut action, codes) = self.codes(chord)?;
        for code in codes {
            action.press(Held::Key(code))?;
            sleep(Duration::from_millis(8)).await;
        }
        sleep(HOLD).await;
        action.release_all()
    }

    /// What a key combination changes in the typed text, for [`crate::guard::Guard`]. What is held already counts too.
    pub fn strokes(&self, chord: &str) -> Result<Vec<Stroke>, String> {
        let seat = self.seat.borrow();
        let (_, keys) = seat.keyboard.as_ref().ok_or(NO_KEYBOARD)?;
        keys.strokes(chord, seat.layout, &self.holding.keys())
    }

    /// Keeps keys down until [`Self::release`]. Only keys that write nothing are allowed: a held letter would repeat
    /// itself, and nobody could check what comes out.
    pub fn hold(&self, chord: &str) -> Result<(), String> {
        let (action, codes) = self.codes(chord)?;
        let seat = self.seat.borrow().clone();
        let (_, keys) = seat.keyboard.ok_or(NO_KEYBOARD)?;
        if let Some(code) = codes.iter().find(|code| !keys.is_holdable(**code, seat.layout)) {
            let name = keys.name(*code, seat.layout);
            return Err(format!("{name:?} cannot be held. Only modifiers, arrows, space and keys such as Home, PageDown or F5 can"));
        }
        for code in codes {
            self.holding.hold(&action.grip, Held::Key(code), &keys.name(code, seat.layout))?;
        }
        self.holding.expire();
        Ok(())
    }

    /// Keeps a mouse button down at a place until [`Self::release`].
    pub async fn hold_button(&self, at: Spot, button: Button) -> Result<(), String> {
        let (action, areas) = self.pointer()?;
        self.is_free(button)?;
        action.move_to(place(&areas, at)?)?;
        sleep(HOLD).await;
        self.holding.hold(&action.grip, Held::Button(button.code()), button.name())?;
        self.holding.expire();
        sleep(HOLD).await;
        Ok(())
    }

    /// Lets go of the keys of a combination.
    pub fn release(&self, chord: &str) -> Result<(), String> {
        let (_, codes) = self.codes(chord)?;
        self.holding.release(|what| matches!(what, Held::Key(code) if codes.contains(&code)));
        Ok(())
    }

    /// Lets go of a mouse button, on request somewhere else. The pointer then goes there first with the button down.
    pub async fn release_button(&self, at: Option<Spot>, button: Button) -> Result<(), String> {
        let button = Held::Button(button.code());
        if let Some(at) = at.filter(|_| self.holding.has(button)) {
            let (action, areas) = self.pointer()?;
            let to = place(&areas, at)?;
            let from = self.holding.kept().at.unwrap_or(to);
            action.glide(from, to).await?;
            sleep(DRAG_DWELL).await;
        }
        self.holding.release(|what| what == button);
        Ok(())
    }

    /// Lets go of everything that is held, at once. Works at any time, also in the middle of an action.
    /// Returns whether there was anything.
    pub fn release_all(&self) -> bool {
        self.holding.release(|_| true)
    }

    /// Like [`Self::release_all`], and from now on nothing can be held anymore.
    pub fn close(&self) {
        self.holding.close();
    }

    /// Names of what is held, in the order in which it was pressed.
    pub fn held(&self) -> Vec<String> {
        self.holding.names()
    }

    /// Lets go of all keys during a question, so that you can type normally. The result presses them again.
    /// A mouse button cannot come back, because that would be a new click.
    #[cfg(feature = "capture")]
    pub fn lift(&self) -> Result<Lifted, String> {
        let (keys, has_button) = self.holding.lift();
        if has_button {
            return Err("a mouse button was held. It is released now, because nothing may be held during a question".into());
        }
        Ok(Lifted { holding: self.holding.clone(), keys })
    }

    /// Returns as soon as GNOME has ended the connection.
    pub async fn closed(&self) {
        let mut seat = self.seat.clone();
        while seat.changed().await.is_ok() {}
    }

    /// The size of the first area, if there is no picture that says it.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.seat.borrow().pointer.as_ref().and_then(|(_, areas)| areas.first()).map(|area| (area.width as u32, area.height as u32))
    }

    fn pointer(&self) -> Result<(Action, Vec<Area>), String> {
        let (pad, areas) = self.seat.borrow().pointer.clone().ok_or("the pointer is not available right now")?;
        Ok((self.begin(pad), areas))
    }

    fn codes(&self, chord: &str) -> Result<(Action, Vec<u32>), String> {
        let seat = self.seat.borrow().clone();
        let (pad, keys) = seat.keyboard.ok_or(NO_KEYBOARD)?;
        let codes = keys.chord(chord, seat.layout)?;
        Ok((self.begin(pad), codes))
    }

    /// Presses modifiers. They are released with the result.
    async fn press_all(&self, modifiers: &[Modifier]) -> Result<Option<Action>, String> {
        if modifiers.is_empty() {
            return Ok(None);
        }
        let names: Vec<_> = modifiers.iter().map(|modifier| modifier.name()).collect();
        let (mut action, codes) = self.codes(&names.join("+"))?;
        for code in codes {
            action.press(Held::Key(code))?;
            sleep(Duration::from_millis(8)).await;
        }
        Ok(Some(action))
    }

    /// Whoever clicks with a button that is already down would only let go of it.
    fn is_free(&self, button: Button) -> Result<(), String> {
        match self.holding.has(Held::Button(button.code())) {
            true => Err(format!("the {} is still held, release it first", button.name())),
            false => Ok(()),
        }
    }

    fn begin(&self, pad: Arc<Pad>) -> Action {
        Action { grip: Grip::new(pad), holding: self.holding.clone(), held: Vec::new() }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.close();
    }
}

const NO_KEYBOARD: &str = "the keyboard is not available right now";
const CLOSING: &str = "the session is closing";

/// Pointer coordinates of a place.
fn place(areas: &[Area], Spot { stream, x, y }: Spot) -> Result<(f64, f64), String> {
    let area = areas.get(stream).ok_or("the pointer cannot reach this screen")?;
    // The right and bottom edge no longer belongs to the area; Mutter silently drops such points.
    let at = |start: f64, size: f64, part: f64| start + (part * size).clamp(0.0, size - 1.0);
    Ok((at(area.x, area.width, x), at(area.y, area.height, y)))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    Key(u32),
    Button(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Motion(f64, f64),
    Wheel(i32, i32),
    Press(Held),
    Release(Held),
}

/// Where events go: to EIS, or in the tests into a list.
trait Wire: Send + Sync {
    fn begin(&self);
    fn send(&self, event: Event) -> Result<(), String>;
    fn end(&self);
}

/// Mouse or keyboard. While anyone uses it, it counts as emulated.
struct Pad {
    wire: Box<dyn Wire>,
    device: Option<Device>,
    users: Mutex<u32>,
    /// Mutter took it back. Nothing may be sent to it anymore.
    is_gone: AtomicBool,
}

impl Pad {
    fn new(wire: impl Wire + 'static, device: Option<Device>) -> Arc<Self> {
        Arc::new(Self { wire: Box::new(wire), device, users: Mutex::new(0), is_gone: AtomicBool::new(false) })
    }

    fn send(&self, event: Event) -> Result<(), String> {
        if self.is_gone.load(Ordering::SeqCst) {
            return Err("GNOME has just replaced the mouse or keyboard".into());
        }
        self.wire.send(event)
    }
}

/// Someone who uses a [`Pad`].
struct Grip(Arc<Pad>);

impl Grip {
    fn new(pad: Arc<Pad>) -> Self {
        let mut users = pad.users.lock().unwrap();
        if *users == 0 && !pad.is_gone.load(Ordering::SeqCst) {
            pad.wire.begin();
        }
        *users += 1;
        drop(users);
        Self(pad)
    }
}

impl Clone for Grip {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}

impl Drop for Grip {
    fn drop(&mut self) {
        let mut users = self.0.users.lock().unwrap();
        *users -= 1;
        if *users == 0 && !self.0.is_gone.load(Ordering::SeqCst) {
            self.0.wire.end();
        }
    }
}

/// Everything that stays down between two actions. This is the only place that keeps anything down, so letting go of
/// it here is enough. It never waits for anything but its own short lock.
#[derive(Default)]
struct Holding(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    list: Vec<(Grip, Held, String)>,
    /// Where the pointer was put last
    at: Option<(f64, f64)>,
    is_closed: bool,
    /// Counts what was pressed, so that an old deadline does not end a newer hold.
    count: u64,
}

impl Holding {
    /// What is on a device that Mutter took back is up already.
    fn kept(&self) -> MutexGuard<'_, Kept> {
        let mut kept = self.0.lock().unwrap();
        kept.list.retain(|(grip, ..)| !grip.0.is_gone.load(Ordering::SeqCst));
        kept
    }

    fn hold(&self, grip: &Grip, what: Held, name: &str) -> Result<(), String> {
        let mut kept = self.kept();
        if kept.is_closed {
            return Err(CLOSING.into());
        }
        kept.count += 1;
        if kept.list.iter().any(|(_, held, _)| *held == what) {
            return Ok(());
        }
        // Into the list first: if sending fails halfway, it is released anyway.
        kept.list.push((grip.clone(), what, name.into()));
        grip.0.send(Event::Press(what))
    }

    fn release(&self, is_meant: impl Fn(Held) -> bool) -> bool {
        let mut kept = self.kept();
        let before = kept.list.len();
        // In reverse order, like fingers do it.
        for (grip, what, _) in kept.list.iter().rev().filter(|(_, what, _)| is_meant(*what)) {
            let _ = grip.0.send(Event::Release(*what));
        }
        kept.list.retain(|(_, what, _)| !is_meant(*what));
        kept.list.len() != before
    }

    fn close(&self) {
        self.0.lock().unwrap().is_closed = true;
        self.release(|_| true);
    }

    #[cfg(feature = "capture")]
    fn lift(&self) -> (Vec<(Grip, Held, String)>, bool) {
        let keys: Vec<_> = self.kept().list.iter().map(|(grip, what, name)| (grip.clone(), *what, name.clone())).collect();
        self.release(|_| true);
        let has_button = keys.iter().any(|(_, what, _)| matches!(what, Held::Button(_)));
        (keys, has_button)
    }

    fn has(&self, what: Held) -> bool {
        self.kept().list.iter().any(|(_, held, _)| *held == what)
    }

    fn keys(&self) -> Vec<u32> {
        let kept = self.kept();
        kept.list.iter().filter_map(|(_, what, _)| if let Held::Key(code) = what { Some(*code) } else { None }).collect()
    }

    fn names(&self) -> Vec<String> {
        self.kept().list.iter().map(|(.., name)| name.clone()).collect()
    }

    /// Lets go by itself after [`LONGEST_HOLD`], unless something else was pressed since.
    fn expire(self: &Arc<Self>) {
        let (weak, count) = (Arc::downgrade(self), self.0.lock().unwrap().count);
        tokio::spawn(async move {
            sleep(LONGEST_HOLD).await;
            if let Some(holding) = weak.upgrade()
                && holding.0.lock().unwrap().count == count
                && holding.release(|_| true)
            {
                log!("Released what was held for {} s", LONGEST_HOLD.as_secs());
            }
        });
    }
}

/// Keys that were let go for a question.
#[cfg(feature = "capture")]
pub struct Lifted {
    holding: Arc<Holding>,
    keys: Vec<(Grip, Held, String)>,
}

#[cfg(feature = "capture")]
impl Lifted {
    /// Only after an "Allow". In any other case they stay up.
    pub fn press_again(self) -> Result<(), String> {
        for (grip, what, name) in &self.keys {
            self.holding.hold(grip, *what, name)?;
        }
        if !self.keys.is_empty() {
            self.holding.expire();
        }
        Ok(())
    }
}

/// A running action. If it is cancelled, for example by the kill switch, `Drop` releases everything.
struct Action {
    grip: Grip,
    holding: Arc<Holding>,
    held: Vec<Held>,
}

impl Action {
    fn move_to(&self, (x, y): (f64, f64)) -> Result<(), String> {
        self.holding.kept().at = Some((x, y));
        self.grip.0.send(Event::Motion(x, y))
    }

    /// Moves in small steps, like a hand does it.
    async fn glide(&self, from: (f64, f64), to: (f64, f64)) -> Result<(), String> {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let steps = (dx.hypot(dy) / 20.0).clamp(*DRAG_STEPS.start(), *DRAG_STEPS.end()).round();
        for n in 1..=steps as u32 {
            let part = f64::from(n) / steps;
            self.move_to((from.0 + dx * part, from.1 + dy * part))?;
            sleep(DRAG_STEP).await;
        }
        Ok(())
    }

    fn press(&mut self, what: Held) -> Result<(), String> {
        if self.holding.kept().is_closed {
            return Err(CLOSING.into());
        }
        // It is down already and stays down afterwards.
        if self.holding.has(what) {
            return Ok(());
        }
        self.held.push(what);
        self.grip.0.send(Event::Press(what))
    }

    fn release_all(&mut self) -> Result<(), String> {
        while let Some(what) = self.held.pop() {
            self.grip.0.send(Event::Release(what))?;
        }
        Ok(())
    }
}

impl Drop for Action {
    fn drop(&mut self) {
        while !self.held.is_empty() {
            let _ = self.release_all();
        }
    }
}

struct Eis {
    connection: Connection,
    device: Device,
}

impl Eis {
    fn frame(&self) -> Result<(), String> {
        // Mutter drops events without a real CLOCK_MONOTONIC time in microseconds.
        let now = clock_gettime(ClockId::Monotonic);
        self.device.device().frame(self.connection.serial(), now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1_000);
        self.connection.flush().map_err(|e| format!("EIS: {e}"))
    }
}

impl Wire for Eis {
    fn begin(&self) {
        static SEQUENCE: AtomicU32 = AtomicU32::new(1);
        self.device.device().start_emulating(self.connection.serial(), SEQUENCE.fetch_add(1, Ordering::Relaxed));
    }

    fn send(&self, event: Event) -> Result<(), String> {
        let is_down = matches!(event, Event::Press(_));
        match event {
            Event::Motion(x, y) => {
                let pointer = self.device.interface::<ei::PointerAbsolute>().ok_or("the pointer device has no absolute position")?;
                pointer.motion_absolute(x as f32, y as f32);
            }
            Event::Wheel(dx, dy) => {
                self.device.interface::<ei::Scroll>().ok_or("the pointer device has no wheel")?.scroll_discrete(dx, dy);
            }
            Event::Press(Held::Key(code)) | Event::Release(Held::Key(code)) => {
                let state = if is_down { ei::keyboard::KeyState::Press } else { ei::keyboard::KeyState::Released };
                self.device.interface::<ei::Keyboard>().ok_or("the keyboard is gone")?.key(code, state);
            }
            Event::Press(Held::Button(code)) | Event::Release(Held::Button(code)) => {
                let state = if is_down { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released };
                self.device.interface::<ei::Button>().ok_or("the pointer device has no buttons")?.button(code, state);
            }
        }
        self.frame()
    }

    fn end(&self) {
        self.device.device().stop_emulating(self.connection.serial());
        let _ = self.connection.flush();
    }
}

/// The picture streams whose areas the pointer needs.
struct Streams {
    mapping_ids: Vec<Option<String>>,
    is_strict: bool,
}

impl Streams {
    /// The area of each stream. Never somewhere else, where nobody can see it.
    fn areas(&self, regions: &[(Option<String>, Area)]) -> Result<Vec<Area>, String> {
        let find = |id: &Option<String>| regions.iter().find(|(own, _)| id.is_some() && own == id).map(|(_, area)| *area);
        let ids = self.mapping_ids.iter();
        let found: Option<Vec<_>> = ids.map(find).collect();
        match found {
            Some(areas) if !areas.is_empty() => Ok(areas),
            // With several areas, a wrong one would be another screen than the one in the picture.
            _ if self.is_strict || regions.len() > 1 => {
                Err("GNOME did not say where the shared picture is on the screen, so nothing can be operated safely".into())
            }
            // Without a picture there is no stream, and older versions of GNOME did not name the areas.
            _ => Ok(vec![regions.first().ok_or("the pointer device has no screen area")?.1]),
        }
    }
}

/// Reads the event stream until Mutter closes it.
///
/// Deliberately not the Tokio stream from `reis` 0.7.1: if no complete packet arrives while reading, it
/// does not register for wakeups again. Then mouse and keyboard were missing after 6 of 40 starts.
fn follow(fd: OwnedFd, streams: &Streams, seat: &watch::Sender<Seat>) -> Result<(), String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let context = ei::Context::new(UnixStream::from(fd)).map_err(|e| text(&e))?;
    let mut handshake = EiHandshaker::new("stoopd", ei::handshake::ContextType::Sender);
    let mut converter: Option<EiEventConverter> = None;
    loop {
        while let Some(message) = context.pending_event() {
            let message = match message {
                PendingRequestResult::Request(message) => message,
                PendingRequestResult::ParseError(e) => return Err(text(&e)),
                PendingRequestResult::InvalidObject(_) => continue,
            };
            if let Some(converter) = &mut converter {
                converter.handle_event(message).map_err(|e| text(&e))?;
                while let Some(event) = converter.next_event() {
                    update(event, streams, seat)?;
                }
            } else if let Some(response) = handshake.handle_event(message).map_err(|e| text(&e))? {
                let new = EiEventConverter::new(&context, response);
                seat.send_modify(|s| s.connection = Some(new.connection().clone()));
                converter = Some(new);
            }
        }
        context.flush().map_err(|e| text(&e))?;
        retry_on_intr(|| poll(&mut [PollFd::new(&context, PollFlags::IN)], None)).map_err(|e| text(&e))?;
        match context.read() {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(text(&e)),
        }
    }
}

fn update(event: EiEvent, streams: &Streams, seat: &watch::Sender<Seat>) -> Result<(), String> {
    match event {
        EiEvent::SeatAdded(added) => added.seat.bind_capabilities(
            DeviceCapability::PointerAbsolute | DeviceCapability::Button | DeviceCapability::Scroll | DeviceCapability::Keyboard,
        ),
        EiEvent::DeviceResumed(resumed) => {
            let device = resumed.device;
            let connection = seat.borrow().connection.clone().ok_or("a device without a connection")?;
            let pad = || Pad::new(Eis { connection, device: device.clone() }, Some(device.clone()));
            if let Some(keymap) = device.keymap() {
                let keyboard = (pad(), Arc::new(Keys::load(keymap)?));
                seat.send_modify(|s| retire(s.keyboard.replace(keyboard)));
            } else if device.has_capability(DeviceCapability::PointerAbsolute) {
                let area = |r: &reis::event::Region| Area { x: r.x.into(), y: r.y.into(), width: r.width.into(), height: r.height.into() };
                let regions: Vec<_> = device.regions().iter().map(|region| (region.mapping_id.clone(), area(region))).collect();
                let areas = streams.areas(&regions).inspect_err(|why| seat.send_modify(|s| s.problem = Some(why.clone())))?;
                log!("EIS: pointer areas {areas:?} of {}", regions.len());
                let pointer = (pad(), areas);
                seat.send_modify(|s| retire(s.pointer.replace(pointer)));
            }
        }
        EiEvent::KeyboardModifiers(state) => seat.send_modify(|s| s.layout = state.group),
        EiEvent::DevicePaused(event) => forget(seat, &event.device),
        EiEvent::DeviceRemoved(event) => forget(seat, &event.device),
        EiEvent::Disconnected(event) => return Err(event.explanation.unwrap_or_else(|| format!("{:?}", event.reason))),
        _ => {}
    }
    Ok(())
}

fn forget(seat: &watch::Sender<Seat>, gone: &Device) {
    seat.send_modify(|s| {
        retire(s.pointer.take_if(|(pad, _)| pad.device.as_ref() == Some(gone)));
        retire(s.keyboard.take_if(|(pad, _)| pad.device.as_ref() == Some(gone)));
    });
}

/// Mutter lets go of everything itself when it takes a device back.
fn retire<T>(old: Option<(Arc<Pad>, T)>) {
    if let Some((pad, _)) = old {
        pad.is_gone.store(true, Ordering::SeqCst);
    }
}

/// Which key gives which character, from the keyboard layout that Mutter sends along.
/// Fixed key codes would be wrong: on a German keyboard Y and Z are swapped.
#[derive(Default)]
struct Keys {
    /// Layout and character
    keys: HashMap<(u32, u32), Key>,
    /// The reverse: what layout, key and shift key produce
    symbols: HashMap<(u32, u32, bool), xkb::Keysym>,
}

#[derive(Clone, Copy)]
struct Key {
    code: u32,
    shift: bool,
}

impl Keys {
    fn load(keymap: &Keymap) -> Result<Self, String> {
        let mut text = vec![0; keymap.size as usize];
        let file = File::from(keymap.fd.try_clone().map_err(|e| e.to_string())?);
        file.read_exact_at(&mut text, 0).map_err(|e| format!("keyboard layout: {e}"))?;
        let text = String::from_utf8_lossy(&text).trim_end_matches('\0').to_owned();
        Self::parse(text).ok_or_else(|| "the keyboard layout is unreadable".into())
    }

    fn parse(text: String) -> Option<Self> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_string(&context, text, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)?;
        let shift = 1 << map.mod_get_index(xkb::MOD_NAME_SHIFT);
        let mut this = Self::default();
        // Level 0 first: characters without shift have priority.
        for level in 0..2 {
            for raw in map.min_keycode().raw()..=map.max_keycode().raw() {
                let key = xkb::Keycode::new(raw);
                // XKB counts 8 higher than the kernel.
                let Some(code) = raw.checked_sub(8) else { continue };
                for layout in 0..map.num_layouts_for_key(key) {
                    if level >= map.num_levels_for_key(key, layout) {
                        continue;
                    }
                    let mut masks = [0; 16];
                    let count = map.key_get_mods_for_level(key, layout, level, &mut masks);
                    if level == 1 && !masks[..count].contains(&shift) {
                        continue;
                    }
                    for symbol in map.key_get_syms_by_level(key, layout, level) {
                        this.keys.entry((layout, symbol.raw())).or_insert(Key { code, shift: level == 1 });
                        this.symbols.entry((layout, code, level == 1)).or_insert(*symbol);
                    }
                }
            }
        }
        Some(this)
    }

    /// Key codes in the order in which they are pressed.
    fn chord(&self, chord: &str, layout: u32) -> Result<Vec<u32>, String> {
        let (modifiers, key) = match chord.strip_suffix('+') {
            Some(rest) => (rest, "plus"),
            None => chord.rsplit_once('+').unwrap_or(("", chord)),
        };
        let names: Vec<&str> = modifiers.split('+').filter(|m| !m.is_empty()).chain([key]).map(str::trim).collect();
        let find = |symbol: xkb::Keysym, name: &str| {
            self.keys
                .get(&(layout, symbol.raw()))
                .copied()
                .ok_or_else(|| format!("key {name:?} cannot be pressed directly on this keyboard layout"))
        };
        let shift = find(xkb::Keysym::Shift_L, "shift")?.code;
        let mut codes = Vec::new();
        for (n, name) in names.iter().enumerate() {
            let last = n + 1 == names.len();
            let mut symbol = symbol(name).ok_or_else(|| format!("unknown key {name:?} in {chord:?}"))?;
            // `Ctrl+C` means the C key, not Ctrl+Shift+C.
            if last && names.len() > 1 && name.chars().count() == 1 {
                symbol = xkb::utf32_to_keysym(name.to_lowercase().chars().next().map_or(0, u32::from));
            }
            let key = find(symbol, name)?;
            if key.shift && !codes.contains(&shift) {
                codes.push(shift);
            }
            codes.push(key.code);
        }
        Ok(codes)
    }

    /// The names of what is held say what the model knows them by.
    fn name(&self, code: u32, layout: u32) -> String {
        use xkb::Keysym as K;
        match self.symbols.get(&(layout, code, false)).copied().unwrap_or(K::NoSymbol) {
            K::Control_L | K::Control_R => "ctrl".into(),
            K::Shift_L | K::Shift_R => "shift".into(),
            K::Alt_L | K::Alt_R => "alt".into(),
            K::Super_L | K::Super_R => "super".into(),
            symbol => xkb::keysym_get_name(symbol),
        }
    }

    /// Whether a key may stay down. It repeats itself then, so it must not write, delete or confirm anything.
    fn is_holdable(&self, code: u32, layout: u32) -> bool {
        use xkb::Keysym as K;
        let symbol = self.symbols.get(&(layout, code, false)).copied().unwrap_or(K::NoSymbol);
        matches!(symbol, K::Control_L | K::Control_R | K::Shift_L | K::Shift_R | K::Alt_L | K::Alt_R | K::Super_L | K::Super_R | K::space)
            || matches!(symbol, K::Up | K::Down | K::Left | K::Right | K::Home | K::End | K::Page_Up | K::Page_Down)
            || (K::F1.raw()..=K::F12.raw()).contains(&symbol.raw())
    }

    /// Goes through the keys as they are pressed. After all, `r+m` also types two letters. `held` is what is down
    /// already: with a held Ctrl, a plain `v` pastes.
    fn strokes(&self, chord: &str, layout: u32, held: &[u32]) -> Result<Vec<Stroke>, String> {
        use xkb::Keysym as K;
        let (mut shift, mut ctrl, mut alt, mut hidden) = (false, false, false, false);
        let mut strokes = Vec::new();
        let codes = self.chord(chord, layout)?;
        for code in held.iter().filter(|code| !codes.contains(code)).chain(&codes).copied() {
            let plain = self.symbols.get(&(layout, code, false)).copied().unwrap_or(K::NoSymbol);
            let typed = self.symbols.get(&(layout, code, shift)).copied().unwrap_or(plain);
            strokes.push(match plain {
                K::Shift_L | K::Shift_R => {
                    shift = true;
                    Stroke::Other
                }
                K::Control_L | K::Control_R => {
                    ctrl = true;
                    Stroke::Other
                }
                K::Alt_L | K::Alt_R | K::Meta_L | K::Meta_R | K::Super_L | K::Super_R | K::Hyper_L | K::Hyper_R => {
                    alt = true;
                    Stroke::Other
                }
                K::ISO_Level3_Shift | K::ISO_Level5_Shift | K::Mode_switch | K::Multi_key => {
                    hidden = true;
                    Stroke::Other
                }
                K::Return | K::KP_Enter | K::ISO_Enter if ctrl || alt || shift => Stroke::Char('\n'),
                K::Return | K::KP_Enter | K::ISO_Enter => Stroke::Enter,
                K::BackSpace if ctrl || alt => Stroke::Word,
                K::w if ctrl => Stroke::Word,
                K::BackSpace => Stroke::Back,
                K::h if ctrl => Stroke::Back,
                K::Delete | K::KP_Delete => Stroke::Delete,
                K::d if ctrl => Stroke::Delete,
                K::Tab if !ctrl && !alt && !shift => Stroke::Tab,
                K::i if ctrl => Stroke::Tab,
                K::Insert | K::KP_Insert if shift => Stroke::Paste,
                K::XF86_Paste => Stroke::Paste,
                K::v if ctrl => Stroke::Paste,
                // GNOME then asks for the number of a Unicode character.
                K::u if ctrl && shift => Stroke::Hidden,
                _ if ctrl || alt => Stroke::Other,
                _ => match typed.key_char() {
                    // With Caps Lock the other letter would come out, for the guard the dangerous one counts.
                    Some(c) if !c.is_control() => {
                        if hidden {
                            Stroke::Hidden
                        } else {
                            Stroke::Char(c.to_ascii_lowercase())
                        }
                    }
                    // Dead keys only combine with the next one into a character.
                    _ if (0xfe50..=0xfe93).contains(&typed.raw()) => Stroke::Hidden,
                    _ => Stroke::Other,
                },
            });
        }
        // What was held before was checked back then.
        Ok(strokes.split_off(strokes.len() - codes.len()))
    }
}

fn symbol(name: &str) -> Option<xkb::Keysym> {
    let mut chars = name.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        return Some(xkb::utf32_to_keysym(only.into()));
    }
    let name = name.to_lowercase();
    // xkb also reads `0xff0d` and `U000D`. But behind that nobody recognizes Enter anymore.
    if name.strip_prefix("0x").or(name.strip_prefix('u')).is_some_and(|code| code.len() > 1 && code.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    let name = match name.as_str() {
        "ctrl" | "control" | "strg" => "Control_L",
        "alt" | "option" => "Alt_L",
        "shift" => "Shift_L",
        "super" | "win" | "windows" | "meta" | "cmd" => "Super_L",
        "enter" => "Return",
        "esc" => "Escape",
        "del" => "Delete",
        "pageup" | "pgup" => "Page_Up",
        "pagedown" | "pgdn" => "Page_Down",
        "arrowup" => "Up",
        "arrowdown" => "Down",
        "arrowleft" => "Left",
        "arrowright" => "Right",
        other => other,
    };
    let symbol = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    (symbol.raw() != 0).then_some(symbol)
}

/// Mouse and keyboard that only write down what happens. With a German keyboard and two screens side by side.
#[cfg(test)]
pub mod fake {
    use super::*;

    #[derive(Clone, Default)]
    pub struct Log(Arc<Mutex<Vec<String>>>);

    impl Wire for Log {
        fn begin(&self) {}

        fn send(&self, event: Event) -> Result<(), String> {
            let key = |what| match what {
                Held::Key(29) => "ctrl".into(),
                Held::Key(42) => "shift".into(),
                Held::Key(code) => format!("key {code}"),
                Held::Button(code) => format!("button {}", code - 0x110),
            };
            self.0.lock().unwrap().push(match event {
                Event::Motion(x, y) => format!("to {},{}", x as i32, y as i32),
                Event::Wheel(dx, dy) => format!("wheel {dx},{dy}"),
                Event::Press(what) => format!("+{}", key(what)),
                Event::Release(what) => format!("-{}", key(what)),
            });
            Ok(())
        }

        fn end(&self) {}
    }

    impl Log {
        /// Everything since the last call. Motions in a row are only the last one.
        pub fn take(&self) -> Vec<String> {
            let mut all = std::mem::take(&mut *self.0.lock().unwrap());
            let is_motion: Vec<_> = all.iter().map(|event| event.starts_with("to ")).chain([false]).collect();
            let mut n = 0;
            all.retain(|_| {
                n += 1;
                !(is_motion[n - 1] && is_motion[n])
            });
            all
        }

        pub fn len(&self) -> usize {
            self.0.lock().unwrap().len()
        }
    }

    pub(super) fn german() -> Keys {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_names(&context, "", "", "de", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        Keys::parse(map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).unwrap()
    }

    /// The connection counts as open as long as the sender lives.
    pub struct Mutter(watch::Sender<Seat>);

    impl Mutter {
        /// Like Mutter does it when the keyboard layout changes.
        pub fn replace_devices(&self, log: &Log) {
            let area = |x| Area { x, y: 0.0, width: 100.0, height: 100.0 };
            let pad = || Pad::new(log.clone(), None);
            self.0.send_modify(|s| {
                retire(s.pointer.replace((pad(), vec![area(0.0), area(100.0)])));
                retire(s.keyboard.replace((pad(), Arc::new(german()))));
            });
        }
    }

    pub fn input() -> (Input, Log, Mutter) {
        let log = Log::default();
        let (tx, seat) = watch::channel(Seat::default());
        let mutter = Mutter(tx);
        mutter.replace_devices(&log);
        (Input { seat, holding: Arc::default() }, log, mutter)
    }
}

#[cfg(test)]
mod tests {
    use super::{fake::german, *};

    const HERE: Spot = Spot { stream: 0, x: 0.1, y: 0.1 };
    const THERE: Spot = Spot { stream: 1, x: 0.5, y: 0.5 };

    #[tokio::test(start_paused = true)]
    async fn a_drag_moves_with_the_button_down_and_across_screens() {
        let (input, log, _mutter) = fake::input();
        input.drag(HERE, THERE, Button::Left, &[Modifier::Ctrl, Modifier::Shift]).await.unwrap();
        assert!(log.len() > 12 + 6, "a program does not see a drag without steps in between");
        assert_eq!(log.take(), ["to 10,10", "+ctrl", "+shift", "+button 0", "to 150,50", "-button 0", "-shift", "-ctrl"]);
        // The same place twice is a drag without a way, no division by zero.
        input.drag(HERE, HERE, Button::Right, &[]).await.unwrap();
        assert_eq!(log.take(), ["to 10,10", "+button 1", "to 10,10", "-button 1"]);
        assert!(input.held().is_empty());
        // A screen that does not exist
        assert!(input.drag(HERE, Spot { stream: 2, ..HERE }, Button::Left, &[]).await.is_err());
        assert!(log.take().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_click_holds_the_modifiers_until_after_the_button() {
        let (input, log, _mutter) = fake::input();
        input.click(HERE, Button::Left, 2, &[Modifier::Ctrl]).await.unwrap();
        assert_eq!(log.take(), ["to 10,10", "+ctrl", "+button 0", "-button 0", "+button 0", "-button 0", "-ctrl"]);
        // What is held already stays down, and is not pressed twice.
        input.hold("ctrl").unwrap();
        input.click(HERE, Button::Left, 1, &[Modifier::Ctrl, Modifier::Shift]).await.unwrap();
        input.chord("ctrl+t").await.unwrap();
        assert_eq!(log.take(), ["+ctrl", "to 10,10", "+shift", "+button 0", "-button 0", "-shift", "+key 20", "-key 20"]);
        assert_eq!(input.held(), ["ctrl"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_action_cut_off_anywhere_leaves_nothing_down() {
        for after in (0..=600).step_by(5) {
            let (input, log, _mutter) = fake::input();
            let drag = input.drag(HERE, THERE, Button::Left, &[Modifier::Ctrl]);
            let _ = timeout(Duration::from_millis(after), drag).await;
            let events = log.take();
            for key in ["button 0", "ctrl"] {
                let count = |sign| events.iter().filter(|event| **event == format!("{sign}{key}")).count();
                assert_eq!(count('+'), count('-'), "{key} after {after} ms: {events:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_held_goes_up_in_every_case() {
        let (input, log, mutter) = fake::input();
        input.hold("shift").unwrap();
        input.hold("ctrl").unwrap();
        input.hold("ctrl").unwrap();
        input.hold_button(HERE, Button::Left).await.unwrap();
        assert_eq!(input.held(), ["shift", "ctrl", "left button"]);
        assert_eq!(log.take(), ["+shift", "+ctrl", "to 10,10", "+button 0"]);
        // The button is down already, so this would be no click.
        assert!(input.click(HERE, Button::Left, 1, &[]).await.unwrap_err().contains("left button"));
        input.release("ctrl").unwrap();
        input.release_button(Some(THERE), Button::Left).await.unwrap();
        assert_eq!(log.take(), ["-ctrl", "to 150,50", "-button 0"]);
        // Nothing to release: the pointer stays where it is.
        input.release_button(Some(HERE), Button::Left).await.unwrap();
        assert!(log.take().is_empty() && input.release_all());
        assert_eq!((log.take(), input.release_all()), (vec!["-shift".into()], false));

        // Forgotten: after a while it goes up by itself, but not because of an older deadline.
        input.hold("ctrl").unwrap();
        sleep(LONGEST_HOLD - Duration::from_secs(1)).await;
        input.hold("shift").unwrap();
        sleep(Duration::from_secs(2)).await;
        assert_eq!(input.held(), ["ctrl", "shift"]);
        sleep(LONGEST_HOLD).await;
        assert_eq!((input.held().len(), log.take()), (0, vec!["+ctrl".into(), "+shift".into(), "-shift".into(), "-ctrl".into()]));

        // Mutter replaces the keyboard and lets go itself. The new one must not get a key-up without a key-down.
        input.hold("ctrl").unwrap();
        mutter.replace_devices(&log);
        assert!(input.held().is_empty() && !input.release_all());
        assert_eq!(log.take(), ["+ctrl"]);

        // The end of the session, twice: once closed, once only dropped.
        input.hold("ctrl").unwrap();
        input.close();
        assert_eq!(log.take(), ["+ctrl", "-ctrl"]);
        assert!(
            input.hold("ctrl").is_err() && input.chord("ctrl+t").await.is_err() && input.hold_button(HERE, Button::Left).await.is_err()
        );
        assert_eq!(log.take(), ["to 10,10"]);
        let (input, log, _mutter) = fake::input();
        input.hold("ctrl").unwrap();
        drop(input);
        assert_eq!(log.take(), ["+ctrl", "-ctrl"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_lifts_the_keys_and_only_a_yes_presses_them_again() {
        let (input, log, _mutter) = fake::input();
        input.hold("ctrl").unwrap();
        input.hold("shift").unwrap();
        drop(input.lift().unwrap());
        assert_eq!((log.take(), input.held().len()), (vec!["+ctrl".into(), "+shift".into(), "-shift".into(), "-ctrl".into()], 0));
        input.hold("ctrl").unwrap();
        let lifted = input.lift().unwrap();
        lifted.press_again().unwrap();
        assert_eq!((log.take(), input.held()), (vec!["+ctrl".into(), "-ctrl".into(), "+ctrl".into()], vec!["ctrl".into()]));
        // The session ended in the meantime.
        let lifted = input.lift().unwrap();
        input.close();
        assert!(lifted.press_again().is_err() && input.held().is_empty());
        // A mouse button cannot come back.
        let (input, _log, _mutter) = fake::input();
        input.hold_button(HERE, Button::Left).await.unwrap();
        assert!(input.lift().is_err() && input.held().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn only_keys_that_write_nothing_can_be_held() {
        let (input, log, _mutter) = fake::input();
        for keys in ["a", "ctrl+a", "Enter", "BackSpace", "Delete", "Tab", "Escape", "ctrl+w", "1", "ISO_Level3_Shift"] {
            assert!(input.hold(keys).is_err(), "{keys}");
        }
        assert!(log.take().is_empty());
        for keys in ["ctrl", "shift+alt", "super", "space", "Down", "PageUp", "F5", "ctrl+Left"] {
            input.hold(keys).unwrap();
            assert!(input.release_all(), "{keys}");
        }
        // Text cannot slip through the guard in two parts either.
        input.hold("ctrl").unwrap();
        assert_eq!(input.strokes("v").unwrap(), [Stroke::Paste]);
        assert_eq!(input.strokes("w").unwrap(), [Stroke::Word]);
        input.release_all();
        input.hold("shift").unwrap();
        assert_eq!(input.strokes("7").unwrap(), [Stroke::Char('/')]);
        assert_eq!(input.strokes("Insert").unwrap(), [Stroke::Paste]);
        input.hold("ctrl").unwrap();
        assert_eq!(input.strokes("u").unwrap(), [Stroke::Hidden]);
    }

    #[test]
    fn every_stream_gets_its_own_area_or_nothing_starts() {
        let area = |x| Area { x, y: 0.0, width: 10.0, height: 10.0 };
        let regions = [(Some("a".into()), area(0.0)), (Some("b".into()), area(10.0)), (None, area(20.0))];
        let areas = |ids: &[Option<&str>], is_strict, regions: &[_]| {
            Streams { mapping_ids: ids.iter().map(|id| id.map(str::to_owned)).collect(), is_strict }.areas(regions).ok()
        };
        assert_eq!(areas(&[Some("b"), Some("a")], true, &regions), Some(vec![area(10.0), area(0.0)]));
        assert_eq!(areas(&[Some("b")], false, &regions), Some(vec![area(10.0)]));
        for ids in [&[Some("a"), Some("c")][..], &[Some("a"), None], &[None], &[]] {
            assert_eq!(areas(ids, true, &regions), None, "{ids:?}");
        }
        // One stream and one area belong together, even if GNOME does not say so. For a window that is not enough.
        assert_eq!(areas(&[None], false, &regions[..1]), Some(vec![area(0.0)]));
        assert_eq!(areas(&[], false, &regions[..1]), Some(vec![area(0.0)]));
        assert_eq!(areas(&[Some("c")], true, &regions[..1]), None);
        assert_eq!(areas(&[None], false, &[]), None);
    }

    #[test]
    fn german_shortcuts() {
        let keys = german();
        let codes = |chord| keys.chord(chord, 0);
        const CTRL: u32 = 29;
        const SHIFT: u32 = 42;
        assert_eq!(codes("ctrl+v").unwrap(), [CTRL, 47]);
        assert!(codes("Up").is_ok() && codes("udiaeresis").is_ok());
        for code in ["0xff0d", "U000D", "ctrl+0x6a"] {
            assert!(codes(code).is_err(), "{code}");
        }
        assert_eq!(codes("Ctrl+V").unwrap(), [CTRL, 47]);
        assert_eq!(codes("ctrl+shift+v").unwrap(), [CTRL, SHIFT, 47]);
        // Kernel code 21 is KEY_Y, but on a German keyboard it carries Z.
        assert_eq!(codes("ctrl+z").unwrap(), [CTRL, 21]);
        assert_eq!(codes("Enter").unwrap(), [28]);
        assert_eq!(codes("super").unwrap(), [125]);
        assert_eq!(codes("shift+Tab").unwrap(), [SHIFT, 15]);
        assert_eq!(codes("ctrl++").unwrap(), [CTRL, 27]);
        assert_eq!(codes("ctrl+plus").unwrap(), [CTRL, 27]);
        assert_eq!(codes("+").unwrap(), [27]);
        assert_eq!(codes("A").unwrap(), [SHIFT, 30]);
        assert_eq!(codes("ctrl+/").unwrap(), [CTRL, SHIFT, 8]);
        assert_eq!(codes("alt+F4").unwrap(), [56, 62]);
        assert_eq!(codes("PageDown").unwrap(), [109]);
        assert!(codes("ctrl+quatsch").is_err());
        assert!(codes("").is_err());
    }

    #[test]
    fn strokes_for_the_guard() {
        let keys = german();
        let last = |chord| *keys.strokes(chord, 0, &[]).unwrap().last().unwrap();
        for (chord, stroke) in [
            ("a", Stroke::Char('a')),
            ("R", Stroke::Char('r')),
            ("/", Stroke::Char('/')),
            ("shift+7", Stroke::Char('/')),
            ("shift+minus", Stroke::Char('_')),
            ("space", Stroke::Char(' ')),
            ("KP_Divide", Stroke::Char('/')),
            ("Enter", Stroke::Enter),
            ("KP_Enter", Stroke::Enter),
            ("shift+Enter", Stroke::Char('\n')),
            ("BackSpace", Stroke::Back),
            ("ctrl+h", Stroke::Back),
            ("alt+BackSpace", Stroke::Word),
            ("ctrl+w", Stroke::Word),
            ("Delete", Stroke::Delete),
            ("Tab", Stroke::Tab),
            ("alt+Tab", Stroke::Other),
            ("ctrl+v", Stroke::Paste),
            ("ctrl+shift+v", Stroke::Paste),
            ("shift+Insert", Stroke::Paste),
            ("ctrl+shift+u", Stroke::Hidden),
            ("ISO_Level3_Shift+q", Stroke::Hidden),
            ("ctrl+c", Stroke::Other),
            ("Left", Stroke::Other),
            ("F5", Stroke::Other),
        ] {
            assert_eq!(last(chord), stroke, "{chord}");
        }
        assert_eq!(keys.strokes("r+m", 0, &[]).unwrap(), [Stroke::Char('r'), Stroke::Char('m')]);
    }
}
