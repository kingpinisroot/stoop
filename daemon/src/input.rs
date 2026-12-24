//! Mouse and keyboard via EIS (libei protocol) from the RemoteDesktop session.

use std::{
    collections::HashMap,
    fs::File,
    io,
    os::{fd::OwnedFd, unix::fs::FileExt, unix::net::UnixStream},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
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

/// State of the EIS connection. Mutter replaces devices, for example when the keyboard layout changes.
#[derive(Clone, Default)]
struct Seat {
    connection: Option<Connection>,
    pointer: Option<(Device, Area)>,
    keyboard: Option<(Device, Arc<Keys>)>,
    layout: u32,
}

/// The screen area of the stream in the coordinates of the pointer.
#[derive(Clone, Copy)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Clone, Copy, serde::Deserialize)]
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
}

pub struct Input {
    seat: watch::Receiver<Seat>,
    sequence: AtomicU32,
}

impl Input {
    /// `mapping_id` connects the pointer area with the picture stream of the same session.
    pub async fn start(fd: OwnedFd, mapping_id: Option<String>) -> Result<Self, String> {
        let (tx, mut seat) = watch::channel(Seat::default());
        // The thread ends as soon as Mutter closes the connection, at the latest with the portal session.
        let reader = move || log!("EIS ended: {}", follow(fd, mapping_id, &tx).err().unwrap_or_else(|| "closed".into()));
        std::thread::Builder::new().name("stoopd-eis".into()).spawn(reader).map_err(|e| e.to_string())?;
        let ready = timeout(Duration::from_secs(3), seat.wait_for(|s| s.pointer.is_some() && s.keyboard.is_some())).await;
        match ready.map(|r| r.is_ok()) {
            Ok(true) => Ok(Self { seat, sequence: AtomicU32::new(1) }),
            Ok(false) => Err("the EIS connection ended while it was being set up".into()),
            Err(_) => Err("GNOME did not provide mouse and keyboard within 3 s".into()),
        }
    }

    /// `x` and `y` are fractions of the picture width and height, 0 to 1.
    pub async fn move_to(&self, x: f64, y: f64) -> Result<(), String> {
        let (action, area) = self.pointer()?;
        action.move_to(area, x, y)
    }

    pub async fn click(&self, x: f64, y: f64, button: Button, count: u32) -> Result<(), String> {
        let (mut action, area) = self.pointer()?;
        action.move_to(area, x, y)?;
        // Click only after the pointer event so that hover states are in place.
        sleep(HOLD).await;
        for n in 0..count {
            if n > 0 {
                sleep(DOUBLE_CLICK_GAP).await;
            }
            action.press(Held::Button(button.code()))?;
            sleep(HOLD).await;
            action.release_all()?;
        }
        Ok(())
    }

    /// Notches of the mouse wheel, positive is to the right and down.
    pub async fn scroll(&self, x: f64, y: f64, dx: i32, dy: i32) -> Result<(), String> {
        let (action, area) = self.pointer()?;
        action.move_to(area, x, y)?;
        sleep(HOLD).await;
        let wheel = action.device.interface::<ei::Scroll>().ok_or("the pointer device has no wheel")?;
        for n in 0..dx.unsigned_abs().max(dy.unsigned_abs()) as i32 {
            let step = |delta: i32| if n < delta.abs() { 120 * delta.signum() } else { 0 };
            wheel.scroll_discrete(step(dx), step(dy));
            action.frame()?;
            sleep(Duration::from_millis(12)).await;
        }
        Ok(())
    }

    /// A key combination such as `ctrl+shift+t` or a single key such as `Enter`.
    pub async fn chord(&self, chord: &str) -> Result<(), String> {
        let seat = self.seat.borrow().clone();
        let (device, keys) = seat.keyboard.ok_or("the keyboard is not available right now")?;
        let codes = keys.chord(chord, seat.layout)?;
        let mut action = self.begin(seat.connection, device)?;
        for code in codes {
            action.press(Held::Key(code))?;
            sleep(Duration::from_millis(8)).await;
        }
        sleep(HOLD).await;
        action.release_all()
    }

    /// What a key combination changes in the typed text, for [`crate::guard::Guard`].
    pub fn strokes(&self, chord: &str) -> Result<Vec<Stroke>, String> {
        let seat = self.seat.borrow();
        let (_, keys) = seat.keyboard.as_ref().ok_or("the keyboard is not available right now")?;
        keys.strokes(chord, seat.layout)
    }

    /// Returns as soon as GNOME has ended the connection.
    pub async fn closed(&self) {
        let mut seat = self.seat.clone();
        while seat.changed().await.is_ok() {}
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        self.seat.borrow().pointer.as_ref().map(|(_, area)| (area.width as u32, area.height as u32))
    }

    fn pointer(&self) -> Result<(Action, Area), String> {
        let seat = self.seat.borrow().clone();
        let (device, area) = seat.pointer.ok_or("the pointer is not available right now")?;
        Ok((self.begin(seat.connection, device)?, area))
    }

    fn begin(&self, connection: Option<Connection>, device: Device) -> Result<Action, String> {
        let connection = connection.ok_or("EIS is not connected")?;
        device.device().start_emulating(connection.serial(), self.sequence.fetch_add(1, Ordering::Relaxed));
        Ok(Action { connection, device, held: Vec::new() })
    }
}

#[derive(Clone, Copy)]
enum Held {
    Key(u32),
    Button(u32),
}

/// A running action. If it is cancelled, for example by the kill switch, `Drop` releases everything.
struct Action {
    connection: Connection,
    device: Device,
    held: Vec<Held>,
}

impl Action {
    fn move_to(&self, area: Area, x: f64, y: f64) -> Result<(), String> {
        let pointer = self.device.interface::<ei::PointerAbsolute>().ok_or("the pointer device has no absolute position")?;
        // The right and bottom edge no longer belongs to the area; Mutter silently drops such points.
        let at = |start: f64, size: f64, part: f64| (start + (part * size).clamp(0.0, size - 1.0)) as f32;
        pointer.motion_absolute(at(area.x, area.width, x), at(area.y, area.height, y));
        self.frame()
    }

    fn press(&mut self, what: Held) -> Result<(), String> {
        self.held.push(what);
        self.send(what, true)?;
        self.frame()
    }

    fn release_all(&mut self) -> Result<(), String> {
        while let Some(what) = self.held.pop() {
            self.send(what, false)?;
            self.frame()?;
        }
        Ok(())
    }

    fn send(&self, what: Held, down: bool) -> Result<(), String> {
        match what {
            Held::Key(code) => {
                let state = if down { ei::keyboard::KeyState::Press } else { ei::keyboard::KeyState::Released };
                self.device.interface::<ei::Keyboard>().ok_or("the keyboard is gone")?.key(code, state);
            }
            Held::Button(code) => {
                let state = if down { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released };
                self.device.interface::<ei::Button>().ok_or("the pointer device has no buttons")?.button(code, state);
            }
        }
        Ok(())
    }

    fn frame(&self) -> Result<(), String> {
        // Mutter drops events without a real CLOCK_MONOTONIC time in microseconds.
        let now = clock_gettime(ClockId::Monotonic);
        self.device.device().frame(self.connection.serial(), now.tv_sec as u64 * 1_000_000 + now.tv_nsec as u64 / 1_000);
        self.connection.flush().map_err(|e| format!("EIS: {e}"))
    }
}

impl Drop for Action {
    fn drop(&mut self) {
        let _ = self.release_all();
        self.device.device().stop_emulating(self.connection.serial());
        let _ = self.connection.flush();
    }
}

/// Reads the event stream until Mutter closes it.
///
/// Deliberately not the Tokio stream from `reis` 0.7.1: if no complete packet arrives while reading, it
/// does not register for wakeups again. Then mouse and keyboard were missing after 6 of 40 starts.
fn follow(fd: OwnedFd, mapping_id: Option<String>, seat: &watch::Sender<Seat>) -> Result<(), String> {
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
                    update(event, &mapping_id, seat)?;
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

fn update(event: EiEvent, mapping_id: &Option<String>, seat: &watch::Sender<Seat>) -> Result<(), String> {
    match event {
        EiEvent::SeatAdded(added) => added.seat.bind_capabilities(
            DeviceCapability::PointerAbsolute | DeviceCapability::Button | DeviceCapability::Scroll | DeviceCapability::Keyboard,
        ),
        EiEvent::DeviceResumed(resumed) => {
            let device = resumed.device;
            if let Some(keymap) = device.keymap() {
                let keys = Arc::new(Keys::load(keymap)?);
                seat.send_modify(|s| s.keyboard = Some((device.clone(), keys)));
            } else if device.has_capability(DeviceCapability::PointerAbsolute) {
                let regions = device.regions();
                let region = regions.iter().find(|r| r.mapping_id == *mapping_id).or(regions.first());
                let region = region.ok_or("the pointer device has no screen area")?;
                let (x, y, width, height) = (region.x.into(), region.y.into(), region.width.into(), region.height.into());
                let matches = region.mapping_id == *mapping_id;
                log!("EIS: pointer area {width}x{height} at {x},{y}, matches the video stream: {matches}");
                seat.send_modify(|s| s.pointer = Some((device.clone(), Area { x, y, width, height })));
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
        s.pointer.take_if(|(device, _)| device == gone);
        s.keyboard.take_if(|(device, _)| device == gone);
    });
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

    /// Goes through the keys as they are pressed. After all, `r+m` also types two letters.
    fn strokes(&self, chord: &str, layout: u32) -> Result<Vec<Stroke>, String> {
        use xkb::Keysym as K;
        let (mut shift, mut ctrl, mut alt, mut hidden) = (false, false, false, false);
        let mut strokes = Vec::new();
        for code in self.chord(chord, layout)? {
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
        Ok(strokes)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn german() -> Keys {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_names(&context, "", "", "de", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        Keys::parse(map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).unwrap()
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
        let last = |chord| *keys.strokes(chord, 0).unwrap().last().unwrap();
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
        assert_eq!(keys.strokes("r+m", 0).unwrap(), [Stroke::Char('r'), Stroke::Char('m')]);
    }
}
