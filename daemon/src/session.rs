//! A session is a portal permission with a picture stream and input. It lives as long as a
//! task. Without a session the daemon holds nothing open: no stream, no timer, no portal.

use std::{
    collections::HashSet,
    future::pending,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(feature = "input")]
use ashpd::desktop::remote_desktop::{DeviceType, RemoteDesktop, SelectDevicesOptions};
#[cfg(feature = "capture")]
use ashpd::desktop::screencast::IsScreencastSession;
use ashpd::desktop::{ResponseError, Session, screencast::Screencast};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, OnceCell, watch},
    time::{sleep, timeout},
};

#[cfg(feature = "capture")]
use crate::capture::{Capture, Size, Wait};
#[cfg(all(feature = "capture", feature = "input"))]
use crate::{capture::differs, confirm};
#[cfg(feature = "input")]
use crate::{
    clipboard::Clipboard,
    guard::{Guard, Stroke},
    input::{Button, Input, Modifier, Spot},
};
use crate::{
    kill::Kill,
    log,
    rpc::{Error, args},
    source::{Choice, Monitor, Shared},
    token,
};

const APP_ID: &str = "io.github.kingpinisroot.stoopd";
const IDLE_WITHOUT_CLIENT: Duration = Duration::from_secs(5);
const IDLE_WITHOUT_REQUEST: Duration = Duration::from_secs(120);

pub struct Daemon {
    pub kill: Kill,
    active: watch::Sender<Option<Arc<Active>>>,
    /// Setting up and tearing down a session exclude each other.
    lifecycle: Mutex<()>,
    usage: std::sync::Mutex<Usage>,
    /// `safety.cancel`: connections with a smaller number may do nothing anymore.
    cancelled: watch::Sender<u64>,
    #[cfg(feature = "input")]
    guard: std::sync::Mutex<Guard>,
}

struct Usage {
    next: u64,
    /// Connections that use a session. Those that only watch, like the Control Center, do not count.
    users: HashSet<u64>,
    last: Instant,
}

/// A connection to the socket.
#[derive(Clone)]
pub struct Client {
    id: u64,
    daemon: Arc<Daemon>,
}

struct Active {
    /// Number of the connection that started the session.
    client: u64,
    portal: Portal,
    parts: Parts,
    /// Only one input at a time, even with several clients.
    turn: Mutex<()>,
    /// End of the last input that was not yet visible on any screenshot.
    acted: std::sync::Mutex<Option<Instant>>,
}

#[derive(Default)]
struct Parts {
    #[cfg(feature = "capture")]
    capture: Option<Capture>,
    #[cfg(feature = "input")]
    input: Option<Input>,
    #[cfg(feature = "input")]
    clipboard: Option<Arc<Clipboard>>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(default, deny_unknown_fields)]
struct Want {
    capture: bool,
    input: bool,
    /// Counted from 1, or "all". Without it, you pick one screen.
    monitor: Option<Monitor>,
    /// Share one window instead of a screen.
    window: bool,
}

impl Default for Want {
    fn default() -> Self {
        Self { capture: cfg!(feature = "capture"), input: cfg!(feature = "input"), monitor: None, window: false }
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Screenshot {
    /// Nothing may have moved for this long.
    calm_ms: u64,
    /// The longest wait for a reaction after an input.
    react_ms: u64,
    /// After that the picture comes even if something still moves.
    timeout_ms: u64,
    /// If the screen has more pixels, the picture is shrunk.
    max_pixels: u32,
    /// JPEG quality from 1 to 100.
    quality: u8,
    /// The control center just showed a marker around these pixels. It must not be in the picture.
    marks: Vec<(f64, f64)>,
}

impl Default for Screenshot {
    fn default() -> Self {
        Self { calm_ms: 120, react_ms: 400, timeout_ms: 2000, max_pixels: u32::MAX, quality: 85, marks: Vec::new() }
    }
}

#[cfg(feature = "input")]
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Pointer {
    Move {
        x: f64,
        y: f64,
    },
    Click {
        x: f64,
        y: f64,
        #[serde(default = "left")]
        button: Button,
        #[serde(default = "once")]
        count: u32,
        /// Keys that are down during the click
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
    Drag {
        x: f64,
        y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default = "left")]
        button: Button,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
    /// The button stays down until it is released.
    Hold {
        x: f64,
        y: f64,
        #[serde(default = "left")]
        button: Button,
    },
    Release {
        #[serde(default = "left")]
        button: Button,
        /// Where to go before that, with the button still down
        at: Option<(f64, f64)>,
    },
    Scroll {
        x: f64,
        y: f64,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
}

/// The state that the client already knows.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Seen {
    state: String,
}

#[cfg(feature = "input")]
fn left() -> Button {
    Button::Left
}

#[cfg(feature = "input")]
fn once() -> u32 {
    1
}

#[cfg(feature = "input")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Keys {
    keys: String,
    #[serde(default)]
    action: Stay,
}

#[cfg(feature = "input")]
#[derive(Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum Stay {
    #[default]
    Press,
    Hold,
    Release,
}

#[cfg(feature = "input")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Text {
    text: String,
    /// Terminals need `ctrl+shift+v`.
    #[serde(default = "paste_keys")]
    paste_keys: String,
}

#[cfg(feature = "input")]
fn paste_keys() -> String {
    "ctrl+v".into()
}

#[cfg(all(feature = "capture", feature = "input"))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    title: String,
    text: String,
    /// Target of a click. The pointer moves there before the question so you can see what it is about.
    at: Option<(f64, f64)>,
    /// Where a drag ends. It must still look the same after the answer, too.
    to: Option<(f64, f64)>,
    #[serde(default = "a_minute")]
    timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(not(all(feature = "capture", feature = "input")), expect(dead_code))]
struct Notice {
    title: String,
    text: String,
}

#[cfg(all(feature = "capture", feature = "input"))]
fn a_minute() -> u64 {
    60_000
}

impl Client {
    pub async fn handle(&self, method: &str, params: Value) -> Result<Value, Error> {
        self.daemon.handle(self.id, method, params).await
    }

    /// From now on this connection also counts as a session user, unless it was cancelled.
    pub fn uses_session(&self) {
        let mut usage = self.daemon.usage.lock().unwrap();
        if self.id >= *self.daemon.cancelled.borrow() {
            usage.users.insert(self.id);
        }
    }

    #[cfg(test)]
    pub fn is_session_used(&self) -> bool {
        !self.daemon.usage.lock().unwrap().users.is_empty()
    }

    /// The connection is gone. Actions still running do not keep the session open, and nothing stays held for someone
    /// who is not there anymore. Returns whether it was a user of the session.
    pub fn leave(&self) -> bool {
        let was_user = {
            let mut usage = self.daemon.usage.lock().unwrap();
            let was_user = usage.users.remove(&self.id);
            if was_user {
                usage.last = Instant::now();
            }
            was_user
        };
        if was_user {
            self.let_go();
        }
        was_user
    }

    /// Releases every held key and mouse button.
    pub fn let_go(&self) {
        if let Some(active) = &*self.daemon.active.borrow() {
            active.parts.let_go();
        }
    }
}

impl Daemon {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            kill: Kill::new(),
            active: watch::Sender::new(None),
            lifecycle: Mutex::new(()),
            usage: std::sync::Mutex::new(Usage { next: 1, users: HashSet::new(), last: Instant::now() }),
            cancelled: watch::Sender::new(0),
            #[cfg(feature = "input")]
            guard: std::sync::Mutex::new(Guard::new(&std::env::var("HOME").unwrap_or_else(|_| "/root".into()))),
        })
    }

    pub fn client(self: &Arc<Self>) -> Client {
        let mut usage = self.usage.lock().unwrap();
        usage.next += 1;
        Client { id: usage.next - 1, daemon: self.clone() }
    }

    async fn handle(self: &Arc<Self>, client: u64, method: &str, params: Value) -> Result<Value, Error> {
        // These two do not count as usage.
        if method == "daemon.wait" {
            return self.changed(args(params)?).await;
        } else if method == "desktop.notify" {
            return self.notify(args(params)?).await;
        }
        self.touch();
        let result = match method {
            "daemon.hello" | "daemon.status" => Ok(self.status()),
            "daemon.reset" => self.reset().await,
            "safety.kill" => self.kill_now("safety.kill").await,
            "safety.cancel" => self.cancel().await,
            "safety.confirm" => self.confirm(client, params).await,
            "session.start" => self.start(client, args(params)?).await,
            // Otherwise a cancelled agent would close its successor's session while cleaning up.
            "session.stop" if client < *self.cancelled.borrow() => Err(cancelled_error()),
            "session.stop" => {
                let start = Instant::now();
                let stopped = self.stop(None).await;
                Ok(json!({ "stopped": stopped, "close_ms": ms(start) }))
            }
            "capture.screenshot" => self.screenshot(client, args(params)?).await,
            "input.pointer" | "input.key" | "input.text" | "input.release" => self.input(client, method, params).await,
            _ => Err(Error::new(-32601, format!("Unknown method {method}"))),
        };
        self.touch();
        result
    }

    #[cfg(all(feature = "capture", feature = "input"))]
    async fn notify(&self, Notice { title, text }: Notice) -> Result<Value, Error> {
        confirm::show(&title, &text).await.map_err(|e| Error::new(Error::PORTAL, e.to_string()))?;
        Ok(json!({}))
    }

    #[cfg(not(all(feature = "capture", feature = "input")))]
    async fn notify(&self, _: Notice) -> Result<Value, Error> {
        Err(disabled())
    }

    fn touch(&self) {
        self.usage.lock().unwrap().last = Instant::now();
    }

    /// Answers as soon as the state is no longer `state`. So a watcher needs no timer.
    async fn changed(&self, Seen { state }: Seen) -> Result<Value, Error> {
        let (mut kill, mut active) = (self.kill.watch(), self.active.subscribe());
        loop {
            // During setup and teardown the old state still applies.
            let now = match (kill.borrow_and_update().is_some(), active.borrow_and_update().is_some()) {
                (true, _) => "killed",
                (_, true) => "active",
                _ => "idle",
            };
            if now != state {
                let mut status = self.status();
                status["state"] = now.into(); // Never `busy`, otherwise the client would ask again right away.
                return Ok(status);
            }
            tokio::select! { _ = kill.changed() => {}, _ = active.changed() => {} }
        }
    }

    fn status(&self) -> Value {
        let reason = self.kill.reason();
        let state = if reason.is_some() {
            "killed"
        } else if self.active.borrow().is_some() {
            "active"
        } else if self.lifecycle.try_lock().is_err() {
            "busy"
        } else {
            "idle"
        };
        json!({
            "protocol": 1,
            "version": env!("CARGO_PKG_VERSION"),
            "features": { "capture": cfg!(feature = "capture"), "input": cfg!(feature = "input"), "atspi": false, "overlay": false },
            "state": state,
            "killed_by": reason,
        })
    }

    /// Triggers the kill switch and waits until the session is really closed.
    pub async fn kill_now(&self, reason: &str) -> Result<Value, Error> {
        self.kill.trigger(reason);
        let since = self.kill.since().unwrap_or_else(Instant::now);
        let closed = timeout(Duration::from_secs(3), async {
            let _ = self.active.subscribe().wait_for(Option::is_none).await;
            drop(self.lifecycle.lock().await);
        });
        let closed = closed.await.is_ok();
        Ok(json!({ "state": "killed", "closed": closed, "kill_ms": ms(since) }))
    }

    /// Cancels the running action and closes the session without locking the daemon. All previous
    /// connections lose their right to act. The old agent thus cannot continue, and a new one can
    /// start at once.
    async fn cancel(&self) -> Result<Value, Error> {
        let start = Instant::now();
        let limit = {
            let mut usage = self.usage.lock().unwrap();
            self.cancelled.send_replace(usage.next);
            usage.users.clear();
            usage.next
        };
        // Before anything that waits: what the old agent still holds goes up right away.
        if let Some(active) = self.active.borrow().as_ref().filter(|active| active.client < limit) {
            active.parts.let_go();
        }
        // A setup still running aborts on its own.
        drop(self.lifecycle.lock().await);
        let old = self.active.borrow().clone().filter(|active| active.client < limit);
        let stopped = match old {
            Some(active) => self.stop(Some(&active)).await,
            None => false,
        };
        Ok(json!({ "stopped": stopped, "cancel_ms": ms(start) }))
    }

    /// Waits until this client may do nothing anymore and returns the reason.
    async fn revoked(&self, client: u64) -> Error {
        let mut cancelled = self.cancelled.subscribe();
        tokio::select! {
            biased;
            _ = self.kill.wait() => self.killed(),
            _ = cancelled.wait_for(|limit| client < *limit) => cancelled_error(),
        }
    }

    async fn reset(&self) -> Result<Value, Error> {
        let _busy = self.lifecycle.lock().await;
        if self.active.borrow().is_some() {
            return Err(Error::new(Error::BUSY, "The session is still closing"));
        }
        self.kill.reset();
        Ok(json!({ "state": "idle" }))
    }

    fn killed(&self) -> Error {
        Error::new(Error::KILLED, format!("Kill switch active ({}), continue with daemon.reset", self.kill.reason().unwrap_or_default()))
    }

    /// Whether this client may still act.
    fn allowed(&self, client: u64) -> Result<(), Error> {
        if self.kill.reason().is_some() {
            return Err(self.killed());
        }
        if client < *self.cancelled.borrow() { Err(cancelled_error()) } else { Ok(()) }
    }

    fn session(&self, client: u64) -> Result<Arc<Active>, Error> {
        self.allowed(client)?;
        self.active.borrow().clone().ok_or_else(|| Error::new(Error::NO_SESSION, "No session, call session.start first"))
    }

    async fn start(self: &Arc<Self>, client: u64, want: Want) -> Result<Value, Error> {
        if (want.capture && !cfg!(feature = "capture")) || (want.input && !cfg!(feature = "input")) {
            return Err(disabled());
        }
        if !want.capture && !want.input {
            return Err(Error::new(-32602, "capture or input must be true"));
        }
        let choice = Choice::new(want.monitor, want.window)?;
        if !want.capture && choice != Choice::Any {
            return Err(Error::new(-32602, "monitor and window need capture"));
        }
        let _busy = self.lifecycle.lock().await;
        self.allowed(client)?;
        if self.active.borrow().is_some() {
            return Err(Error::new(Error::BUSY, "A session is already running"));
        }
        let start = Instant::now();
        register().await;
        let portal = Portal::open(want).await?;
        let ready = tokio::select! {
            biased;
            why = self.revoked(client) => Err(why),
            ready = portal.connect(want, choice, &self.kill, start) => ready,
        };
        let (parts, info) = match ready {
            Ok(ready) => ready,
            Err(e) => {
                portal.close().await;
                return Err(e);
            }
        };
        let active = Arc::new(Active { client, portal, parts, turn: Mutex::new(()), acted: Default::default() });
        self.touch();
        self.active.send_replace(Some(active.clone()));
        tokio::spawn(self.clone().supervise(active));
        Ok(info)
    }

    /// Closes the session when the kill switch comes, GNOME ends it, or nobody uses it anymore.
    async fn supervise(self: Arc<Self>, active: Arc<Active>) {
        let mut current = self.active.subscribe();
        let broken = tokio::select! {
            biased;
            _ = current.wait_for(|now| !is_same(now, &active)) => return,
            _ = self.kill.wait() => None,
            _ = active.portal.closed() => Some("GNOME ended the screen share"),
            // For a single window this is also how it looks when somebody closes it.
            _ = active.parts.ended() => Some("the video stream or the input connection broke, or the shared window was closed"),
            _ = self.unused() => {
                log!("The session is no longer in use");
                None
            }
        };
        active.parts.let_go();
        // An unexpected end locks the daemon. Otherwise the agent could continue right away with the saved
        // token even though you ended the sharing in GNOME. During normal teardown the stream also ends,
        // but then the session is no longer the current one.
        if let Some(reason) = broken.filter(|_| self.is_current(&active)) {
            self.kill.trigger(reason);
        }
        self.stop(Some(&active)).await;
    }

    fn is_current(&self, active: &Arc<Active>) -> bool {
        is_same(&self.active.borrow(), active)
    }

    async fn unused(&self) {
        loop {
            sleep(Duration::from_secs(1)).await;
            let (alone, last) = {
                let usage = self.usage.lock().unwrap();
                (usage.users.is_empty(), usage.last)
            };
            if last.elapsed() > if alone { IDLE_WITHOUT_CLIENT } else { IDLE_WITHOUT_REQUEST } {
                return;
            }
        }
    }

    /// `only` protects a session restarted in the meantime from the cleanup of the old one.
    async fn stop(&self, only: Option<&Arc<Active>>) -> bool {
        let _busy = self.lifecycle.lock().await;
        if only.is_some_and(|only| !self.is_current(only)) {
            return false;
        }
        let Some(active) = self.active.send_replace(None) else { return false };
        let start = Instant::now();
        // Whatever is held goes up before anything here waits, and nothing new can be held.
        active.parts.close_input();
        // A running input ends first. With the kill switch that happens immediately.
        let _turn = timeout(Duration::from_secs(3), active.turn.lock()).await;
        active.parts.close(&self.kill).await;
        let portal = Instant::now();
        active.portal.close().await;
        log!("Session closed after {} ms, {} ms of that in GNOME", ms(start), ms(portal));
        true
    }

    #[cfg(feature = "capture")]
    async fn screenshot(&self, client: u64, p: Screenshot) -> Result<Value, Error> {
        if p.max_pixels < 10_000 || !(1..=100).contains(&p.quality) {
            return Err(Error::new(-32602, "max_pixels must be at least 10000 and quality 1 to 100"));
        }
        let active = self.session(client)?;
        let capture = active.parts.capture.as_ref().ok_or_else(|| Error::new(Error::CAPTURE, "This session runs without capture"))?;
        let start = Instant::now();
        let millis = Duration::from_millis;
        let wait = Wait { calm: millis(p.calm_ms), react: millis(p.react_ms), max: millis(p.timeout_ms), marks: p.marks };
        let acted = active.acted.lock().unwrap().take();
        let shot = tokio::select! {
            biased;
            why = self.revoked(client) => return Err(why),
            shot = capture.shot(acted, &wait, Size { max_pixels: p.max_pixels, quality: p.quality }) => shot,
        };
        let shot = shot.map_err(|e| Error::new(Error::CAPTURE, e))?;
        let (capture_ms, encoding) = (ms(start), Instant::now());
        let (width, height) = shot.view.size();
        let (data, image_width, image_height) =
            shot.encoded.await.map_err(|e| e.to_string()).flatten().map_err(|e| Error::new(Error::CAPTURE, e))?;
        Ok(json!({
            "mime": "image/jpeg", "data": data, "width": width, "height": height, "image_width": image_width, "image_height": image_height,
            "calm": shot.settled, "capture_ms": capture_ms, "encode_ms": ms(encoding),
        }))
    }

    #[cfg(not(feature = "capture"))]
    async fn screenshot(&self, client: u64, p: Screenshot) -> Result<Value, Error> {
        let _ = (client, p.calm_ms, p.react_ms, p.timeout_ms, p.max_pixels, p.quality, p.marks);
        Err(disabled())
    }

    #[cfg(feature = "input")]
    async fn input(&self, client: u64, method: &str, params: Value) -> Result<Value, Error> {
        let active = self.session(client)?;
        let input = active.parts.input.as_ref().ok_or_else(|| Error::new(Error::INPUT, "This session runs without input"))?;
        let _turn = active.turn.lock().await;
        let start = Instant::now();
        // On the kill switch the action is dropped in the middle of the sequence and releases its keys.
        let done = tokio::select! {
            biased;
            why = self.revoked(client) => Err(why),
            done = self.act(&active, input, method, params) => done,
        };
        // After an error nobody knows what the next action would do with a key that is still down.
        let mut result = done.map_err(|e| if input.release_all() { e.and("Everything that was held is released.") } else { e })?;
        *active.acted.lock().unwrap() = Some(Instant::now());
        result["input_ms"] = ms(start);
        let held = input.held();
        if !held.is_empty() {
            result["held"] = held.into();
        }
        Ok(result)
    }

    #[cfg(feature = "input")]
    async fn act(&self, active: &Active, input: &Input, method: &str, params: Value) -> Result<Value, Error> {
        let parts = &active.parts;
        let mut result = json!({});
        let done = match method {
            "input.pointer" => match args(params)? {
                Pointer::Move { x, y } => input.move_to(parts.at(x, y)?).await,
                Pointer::Click { count, .. } if !(1..=3).contains(&count) => return Err(Error::new(-32602, "count must be 1 to 3")),
                Pointer::Click { x, y, button, count, modifiers } => input.click(parts.at(x, y)?, button, count, &modifiers).await,
                Pointer::Drag { x, y, to_x, to_y, button, modifiers } => {
                    input.drag(parts.at(x, y)?, parts.at(to_x, to_y)?, button, &modifiers).await
                }
                Pointer::Hold { x, y, button } => input.hold_button(parts.at(x, y)?, button).await,
                Pointer::Release { button, at } => {
                    let at = at.map(|(x, y)| parts.at(x, y)).transpose()?;
                    input.release_button(at, button).await
                }
                Pointer::Scroll { dx, dy, .. } if dx.unsigned_abs().max(dy.unsigned_abs()) > 50 => {
                    return Err(Error::new(-32602, "at most 50 wheel clicks at once"));
                }
                Pointer::Scroll { x, y, dx, dy } => input.scroll(parts.at(x, y)?, dx, dy).await,
            },
            "input.key" => {
                let Keys { keys, action } = args(params)?;
                if matches!(action, Stay::Release) {
                    input.release(&keys).map_err(|e| Error::new(Error::INPUT, e))?;
                    return Ok(result);
                }
                // This also counts what is held already: with a held Ctrl, a plain `v` pastes.
                let strokes = input.strokes(&keys).map_err(|e| Error::new(Error::INPUT, e))?;
                // Until the key press nobody may swap out the checked clipboard.
                let mut _held = None;
                if strokes.contains(&Stroke::Paste)
                    && let Some(clipboard) = parts.clipboard.as_ref()
                {
                    let (held, text) = clipboard.text().await.map_err(|e| Error::new(Error::BLOCKED, e))?;
                    self.check(|guard| guard.text(&text))?;
                    _held = Some(held);
                }
                self.check(|guard| strokes.iter().try_for_each(|stroke| guard.stroke(*stroke)))?;
                match action {
                    Stay::Hold => input.hold(&keys),
                    _ => input.chord(&keys).await,
                }
            }
            "input.release" => {
                result["released"] = input.release_all().into();
                Ok(())
            }
            _ => {
                let Text { text, paste_keys } = args(params)?;
                if text.is_empty() {
                    return Err(Error::new(-32602, "text is empty"));
                }
                let held = input.held();
                if !held.is_empty() {
                    // Together with them, the paste shortcut would be another one.
                    return Err(Error::new(Error::INPUT, format!("Text cannot be entered while something is held: {}.", held.join(", "))));
                }
                let clipboard = parts.clipboard.as_ref();
                let clipboard =
                    clipboard.ok_or_else(|| Error::new(Error::INPUT, "Clipboard access was not allowed in the GNOME dialog"))?;
                let strokes = input.strokes(&paste_keys).map_err(|e| Error::new(Error::INPUT, e))?;
                self.check(|guard| {
                    guard.text(&text)?;
                    strokes.iter().try_for_each(|stroke| guard.stroke(*stroke))
                })?;
                clipboard.paste(&text, &paste_keys, input).await.map(|pasted| {
                    result = json!({ "delivered": pasted.delivered, "clipboard_lost": pasted.lost });
                })
            }
        };
        done.map(|()| result).map_err(|e| Error::new(Error::INPUT, e))
    }

    #[cfg(feature = "input")]
    fn check(&self, look: impl FnOnce(&mut Guard) -> Result<(), &'static str>) -> Result<(), Error> {
        look(&mut self.guard.lock().unwrap())
            .map_err(|why| Error::new(Error::BLOCKED, format!("Blocked by the hard guard: {why}. The guard cannot be turned off.")))
    }

    #[cfg(not(feature = "input"))]
    async fn input(&self, _: u64, _: &str, _: Value) -> Result<Value, Error> {
        Err(disabled())
    }

    /// Asks you for permission with a GNOME notification. While it is open, all input rests,
    /// so the agent cannot click it away itself.
    ///
    /// `changed` means: at the target point something else is visible after the answer than at the question.
    /// That happens easily, because the click on the notification closes open menus, for example.
    #[cfg(all(feature = "capture", feature = "input"))]
    async fn confirm(&self, client: u64, params: Value) -> Result<Value, Error> {
        let Confirm { title, text, at, to, timeout_ms } = args(params)?;
        let active = self.session(client)?;
        let Parts { capture: Some(capture), input: Some(input), .. } = &active.parts else {
            return Err(Error::new(Error::INPUT, "Approvals need a session with capture and input"));
        };
        if let Some((x, y)) = to {
            active.parts.at(x, y)?;
        }
        let _turn = active.turn.lock().await;
        // You answer with your own mouse and keyboard. If the agent still held Ctrl, your click would be another one.
        let lifted = input.lift().map_err(|e| Error::new(Error::INPUT, e))?;
        let wait =
            Wait { calm: Duration::from_millis(120), react: Duration::from_millis(400), max: Duration::from_secs(2), marks: Vec::new() };
        let calm = async || capture.frame(Some(Instant::now()), &wait).await.map_err(|e| Error::new(Error::CAPTURE, e));
        let look = async || -> Result<[Vec<[u8; 4]>; 2], Error> {
            let Some((x, y)) = at else { return Ok(Default::default()) };
            input.move_to(active.parts.at(x, y)?).await.map_err(|e| Error::new(Error::INPUT, e))?;
            let (view, _) = calm().await?;
            Ok([view.around(x, y), to.map(|(x, y)| view.around(x, y)).unwrap_or_default()])
        };
        let mut current = self.active.subscribe();
        let end = async {
            let _ = timeout(Duration::from_millis(timeout_ms), current.wait_for(|now| !is_same(now, &active))).await;
        };
        let asked = async {
            let before = look().await?;
            let allowed = active.portal.ask(&title, &text, end).await?;
            if !allowed {
                // Nothing follows here. The next screenshot waits until the notification is gone.
                *active.acted.lock().unwrap() = Some(Instant::now());
                return Ok((false, false));
            }
            // Under the pointer the notification holds the keyboard. If the pointer jumps away
            // before the notification is gone, it stays stuck there.
            calm().await?;
            let mut changed = true;
            // After the click the hand often drifts a little further, then the pointer is missing at the target.
            for _ in 0..3 {
                changed = changed && before.iter().zip(&look().await?).any(|(before, now)| differs(before, now));
            }
            Ok((true, changed))
        };
        let asked: Result<_, Error> = asked.await;
        // Kill switch, cancellation or session end during the question take precedence over any answer.
        self.session(client)?;
        let (allowed, changed) = asked?;
        // Without a yes, on an error or if something else is there now, the keys stay up.
        if allowed && !changed {
            lifted.press_again().map_err(|e| Error::new(Error::INPUT, e))?;
        }
        Ok(json!({ "allowed": allowed, "changed": changed, "held": input.held() }))
    }

    #[cfg(not(all(feature = "capture", feature = "input")))]
    async fn confirm(&self, _: u64, _: Value) -> Result<Value, Error> {
        Err(disabled())
    }
}

impl Parts {
    /// Coordinates are pixels in the screenshot. Here they become a screen and the fractions of its size.
    #[cfg(feature = "input")]
    fn at(&self, x: f64, y: f64) -> Result<Spot, Error> {
        #[cfg(feature = "capture")]
        if let Some(capture) = &self.capture {
            let view = capture.view().ok_or_else(|| Error::new(Error::INPUT, "The screen size is not known yet"))?;
            let (width, height) = view.size();
            let (stream, x, y) = view.spot(x, y).ok_or_else(|| outside(x, y, width, height))?;
            return Ok(Spot { stream, x, y });
        }
        let (width, height) = self.size().ok_or_else(|| Error::new(Error::INPUT, "The screen size is not known yet"))?;
        if !(0.0..f64::from(width)).contains(&x) || !(0.0..f64::from(height)).contains(&y) {
            return Err(outside(x, y, width, height));
        }
        Ok(Spot { stream: 0, x: (x + 0.5) / f64::from(width), y: (y + 0.5) / f64::from(height) })
    }

    /// Of the whole screenshot
    fn size(&self) -> Option<(u32, u32)> {
        #[cfg(feature = "capture")]
        if let Some(capture) = &self.capture {
            return capture.view().map(|view| view.size());
        }
        #[cfg(feature = "input")]
        return self.input.as_ref().and_then(Input::size);
        #[cfg(not(feature = "input"))]
        None
    }

    /// Releases what is held, at once and without waiting for a running action.
    fn let_go(&self) {
        #[cfg(feature = "input")]
        if self.input.as_ref().is_some_and(Input::release_all) {
            log!("Released what was still held");
        }
    }

    /// Like [`Self::let_go`], and nothing can be held afterwards.
    fn close_input(&self) {
        #[cfg(feature = "input")]
        if let Some(input) = &self.input {
            input.close();
        }
    }

    async fn ended(&self) {
        let capture = async {
            #[cfg(feature = "capture")]
            if let Some(capture) = &self.capture {
                return capture.ended().await;
            }
            pending().await
        };
        let input = async {
            #[cfg(feature = "input")]
            if let Some(input) = &self.input {
                return input.closed().await;
            }
            pending().await
        };
        tokio::select! { _ = capture => {}, _ = input => {} }
    }

    /// The clipboard and the picture stream do not depend on each other. Both need the portal session, so
    /// it may only close after this.
    #[allow(unused_variables)] // Only the clipboard needs `kill`.
    async fn close(&self, kill: &Kill) {
        let clipboard = async {
            #[cfg(feature = "input")]
            if let Some(clipboard) = &self.clipboard {
                tokio::select! { biased; _ = kill.wait() => {}, _ = clipboard.finish() => {} }
                let _ = timeout(Duration::from_millis(500), clipboard.restore()).await;
            }
        };
        let capture = async {
            #[cfg(feature = "capture")]
            if let Some(capture) = &self.capture {
                capture.stop().await;
            }
        };
        tokio::join!(clipboard, capture);
    }
}

/// With input it is a RemoteDesktop session that carries the picture stream, otherwise only a ScreenCast.
enum Portal {
    #[cfg(feature = "capture")]
    Capture(Session<Screencast>),
    #[cfg(feature = "input")]
    Control(Arc<Session<RemoteDesktop>>),
    /// With the answer to every question. `None` never answers.
    #[cfg(test)]
    Fake(Option<bool>),
}

impl Portal {
    async fn open(want: Want) -> Result<Self, Error> {
        #[cfg(feature = "input")]
        if want.input {
            return Ok(Self::Control(Arc::new(RemoteDesktop::new().await?.create_session(Default::default()).await?)));
        }
        #[cfg(feature = "capture")]
        if want.capture {
            return Ok(Self::Capture(Screencast::new().await?.create_session(Default::default()).await?));
        }
        let _ = want;
        Err(disabled())
    }

    /// Returns when GNOME ends the session on its own.
    async fn closed(&self) {
        let signal = match self {
            #[cfg(feature = "capture")]
            Self::Capture(session) => session.receive_closed().await.map(StreamExt::boxed),
            #[cfg(feature = "input")]
            Self::Control(session) => session.receive_closed().await.map(StreamExt::boxed),
            #[cfg(test)]
            Self::Fake(_) => return pending().await,
        };
        match signal {
            Ok(mut signal) => {
                if signal.next().await.is_none() {
                    pending().await
                }
            }
            Err(e) => {
                log!("No signal for the end of the session: {e}");
                pending().await
            }
        }
    }

    async fn close(&self) {
        let closed = match self {
            #[cfg(feature = "capture")]
            Self::Capture(session) => session.close().await,
            #[cfg(feature = "input")]
            Self::Control(session) => session.close().await,
            #[cfg(test)]
            Self::Fake(_) => Ok(()),
        };
        if let Err(e) = closed {
            log!("The portal session was already closed: {e}");
        }
    }

    #[allow(unused_variables)] // `want` only matters with input.
    async fn connect(&self, want: Want, choice: Choice, kill: &Kill, start: Instant) -> Result<(Parts, Value), Error> {
        match self {
            #[cfg(feature = "capture")]
            Self::Capture(session) => connect_capture(session, choice, kill, start).await,
            #[cfg(feature = "input")]
            Self::Control(session) => connect_control(session, want.capture, choice, kill, start).await,
            #[cfg(test)]
            Self::Fake(_) => Err(disabled()),
        }
    }

    #[cfg(all(feature = "capture", feature = "input"))]
    async fn ask(&self, title: &str, text: &str, stop: impl Future<Output = ()>) -> Result<bool, Error> {
        #[cfg(test)]
        if let Self::Fake(answer) = self {
            let answer = async { if let Some(answer) = answer { *answer } else { pending().await } };
            return Ok(tokio::select! { answer = answer => answer, _ = stop => false });
        }
        confirm::ask(title, text, stop).await.map_err(|e| Error::new(Error::PORTAL, e.to_string()))
    }
}

/// A saved permission is used up now. If something else was shared, the next one must not bring that back.
fn renew(name: Option<&str>, new: Option<&str>, is_right: bool) {
    if let Some(name) = name {
        token::store(name, new.filter(|_| is_right));
    }
}

#[cfg(feature = "capture")]
async fn open(
    cast: &Screencast,
    session: &Session<impl IsScreencastSession>,
    choice: Choice,
    shared: &[Shared],
    kill: &Kill,
) -> Result<Capture, Error> {
    let mut nodes = Vec::new();
    for stream in shared {
        nodes.push((cast.open_pipe_wire_remote(session, Default::default()).await?, stream.node));
    }
    Capture::start(nodes, choice == Choice::Window, kill.clone()).await.map_err(|e| Error::new(Error::CAPTURE, e))
}

#[cfg(feature = "capture")]
async fn connect_capture(session: &Session<Screencast>, choice: Choice, kill: &Kill, start: Instant) -> Result<(Parts, Value), Error> {
    let wanted = choice.wanted().await?;
    let cast = Screencast::new().await?;
    let name = choice.token("capture");
    let token = name.as_deref().and_then(token::load);
    let sources = choice.sources().set_persist_mode(choice.persist()).set_restore_token(token.as_deref());
    cast.select_sources(session, sources).await?.response()?;
    let started = cast.start(session, None, Default::default()).await?.response()?;
    let shared = choice.check(wanted, started.streams().iter().map(Shared::from).collect());
    renew(name.as_deref(), started.restore_token(), shared.is_ok());
    let shared = shared?;
    let portal_ms = ms(start);
    let capture = open(&cast, session, choice, &shared, kill).await?;
    #[allow(clippy::needless_update)] // Without the `input` feature there are no other fields.
    let parts = Parts { capture: Some(capture), ..Default::default() };
    let info = info(&parts, &shared, token.is_some(), portal_ms, start);
    Ok((parts, info))
}

#[cfg(feature = "input")]
#[allow(unused_variables)] // Only the picture stream needs `kill`.
async fn connect_control(
    session: &Arc<Session<RemoteDesktop>>,
    with_capture: bool,
    choice: Choice,
    kill: &Kill,
    start: Instant,
) -> Result<(Parts, Value), Error> {
    let wanted = choice.wanted().await?;
    let remote = RemoteDesktop::new().await?;
    let name = choice.token(if with_capture { "control" } else { "input" });
    let token = name.as_deref().and_then(token::load);
    // In mixed sessions the token belongs to the devices. For the screen source the portal rejects it.
    let devices = SelectDevicesOptions::default()
        .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
        .set_persist_mode(choice.persist())
        .set_restore_token(token.as_deref());
    let choose = async {
        remote.select_devices(session, devices).await?.response()?;
        let cast = Screencast::new().await?;
        if with_capture {
            cast.select_sources(session, choice.sources()).await?.response()?;
        }
        Ok(cast)
    };
    // The portal takes this at any time before `Start`, independent of the devices and sources.
    let (cast, clipboard) = tokio::try_join!(choose, Clipboard::request(session.clone()))?;
    let started = remote.start(session, None, Default::default()).await?.response()?;
    let controls = started.devices().contains(DeviceType::KEYBOARD | DeviceType::POINTER);
    let shared = if with_capture { choice.check(wanted, started.streams().iter().map(Shared::from).collect()) } else { Ok(Vec::new()) };
    // Do not save an incomplete permission, otherwise the dialog would never come back.
    let complete = controls && started.is_clipboard_enabled();
    renew(name.as_deref(), started.restore_token(), complete && shared.is_ok());
    if !controls {
        return Err(Error::new(Error::PORTAL, "Mouse and keyboard were not allowed in the GNOME dialog"));
    }
    let shared = shared?;
    let portal_ms = ms(start);
    let mut parts = Parts { clipboard: started.is_clipboard_enabled().then_some(clipboard), ..Default::default() };
    let input = async {
        let fd = remote.connect_to_eis(session, Default::default()).await?;
        let mappings = shared.iter().map(|stream| stream.mapping.clone()).collect();
        Input::start(fd, mappings, choice != Choice::Any).await.map_err(|e| Error::new(Error::INPUT, e))
    };
    #[cfg(feature = "capture")]
    let input = {
        let capture = async { if with_capture { open(&cast, session, choice, &shared, kill).await.map(Some) } else { Ok(None) } };
        let (capture, input) = both(capture, input).await?;
        parts.capture = capture;
        input
    };
    #[cfg(not(feature = "capture"))]
    let input = input.await?;
    parts.input = Some(input);
    let info = info(&parts, &shared, token.is_some(), portal_ms, start);
    Ok((parts, info))
}

/// Sets up picture stream and input at the same time. If the input fails, the picture stream has really
/// ended before this returns.
#[cfg(all(feature = "capture", feature = "input"))]
async fn both<T>(
    capture: impl Future<Output = Result<Option<Capture>, Error>>,
    input: impl Future<Output = Result<T, Error>>,
) -> Result<(Option<Capture>, T), Error> {
    let (capture, input) = tokio::join!(capture, input);
    let capture = capture?;
    if input.is_err()
        && let Some(capture) = &capture
    {
        capture.stop().await;
    }
    Ok((capture, input?))
}

#[allow(unused_variables)] // Without the `capture` feature there are no pictures.
fn info(parts: &Parts, shared: &[Shared], token: bool, portal_ms: Value, start: Instant) -> Value {
    #[cfg(feature = "input")]
    let clipboard = parts.clipboard.is_some();
    #[cfg(not(feature = "input"))]
    let clipboard = false;
    #[cfg(feature = "capture")]
    let view = parts.capture.as_ref().and_then(Capture::view);
    #[cfg(feature = "capture")]
    let monitors: Vec<_> = view.iter().flat_map(|view| shared.iter().zip(view.areas())).map(|(stream, area)| stream.info(area)).collect();
    #[cfg(not(feature = "capture"))]
    let monitors: [Value; 0] = [];
    let (width, height) = parts.size().unzip();
    json!({
        "width": width, "height": height, "monitors": monitors, "token_used": token, "clipboard": clipboard,
        "portal_ms": portal_ms, "start_ms": ms(start),
    })
}

/// Reports a fixed app ID to the portal so the saved token applies regardless of where it was started.
async fn register() {
    static DONE: OnceCell<()> = OnceCell::const_new();
    DONE.get_or_init(|| async {
        let result = match ashpd::AppID::try_from(APP_ID) {
            Ok(id) => ashpd::register_host_app(id).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            log!("App ID {APP_ID} is not registered, so GNOME will ask for permission every time. The README shows how to fix this: {e}");
        }
    })
    .await;
}

fn is_same(now: &Option<Arc<Active>>, active: &Arc<Active>) -> bool {
    now.as_ref().is_some_and(|now| Arc::ptr_eq(now, active))
}

/// Milliseconds with one decimal place.
fn ms(since: Instant) -> Value {
    json!((since.elapsed().as_secs_f64() * 10_000.0).round() / 10.0)
}

fn cancelled_error() -> Error {
    Error::new(Error::CANCELLED, "This run was cancelled. A new connection can start a new one")
}

fn disabled() -> Error {
    Error::new(Error::DISABLED, "Not included in this build")
}

#[cfg(feature = "input")]
fn outside(x: f64, y: f64, width: u32, height: u32) -> Error {
    Error::new(-32602, format!("Point {x},{y} is outside of what is shared ({width}x{height})"))
}

impl From<ashpd::Error> for Error {
    fn from(e: ashpd::Error) -> Self {
        match e {
            ashpd::Error::Response(ResponseError::Cancelled) => Self::new(Self::PORTAL, "Permission was denied"),
            e => Self::new(Self::PORTAL, format!("Portal: {e}")),
        }
    }
}

#[cfg(all(test, feature = "capture", feature = "input"))]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::input::fake::{self, Log};

    #[tokio::test]
    async fn a_failed_setup_leaves_no_stream_behind() {
        let ended = Arc::new(AtomicBool::new(false));
        let stream = || {
            let ended = ended.clone();
            Capture::fake(move || {
                std::thread::sleep(Duration::from_millis(50));
                ended.store(true, Ordering::SeqCst);
            })
        };
        let refused = || Error::new(Error::INPUT, "no");

        let failed = both(async { Ok(Some(stream())) }, async { Err::<(), _>(refused()) }).await;
        assert!(failed.is_err() && ended.load(Ordering::SeqCst));
        assert!(both(async { Err(refused()) }, async { Ok(()) }).await.is_err());
        assert!(both(async { Ok(Some(stream())) }, async { Ok(()) }).await.is_ok_and(|(capture, ())| capture.is_some()));

        // Side by side, not one after the other.
        let start = Instant::now();
        let slow = Duration::from_millis(200);
        let capture = async {
            sleep(slow).await;
            Ok(None)
        };
        let input = async {
            sleep(slow).await;
            Ok(())
        };
        assert!(both(capture, input).await.is_ok());
        assert!(start.elapsed() < slow * 2);
    }
    struct Desk {
        daemon: Arc<Daemon>,
        agent: Client,
        log: Log,
        _alive: Box<dyn std::any::Any + Send + Sync>,
    }

    /// A running session without a desktop. All questions get this answer.
    fn desk(answer: Option<bool>) -> Desk {
        let daemon = Daemon::new();
        let agent = daemon.client();
        agent.uses_session();
        let (input, log, mutter) = fake::input();
        let (capture, screens) = Capture::still();
        let parts = Parts { capture: Some(capture), input: Some(input), clipboard: None };
        let active = Active { client: agent.id, portal: Portal::Fake(answer), parts, turn: Mutex::new(()), acted: Default::default() };
        let active = Arc::new(active);
        daemon.active.send_replace(Some(active.clone()));
        tokio::spawn(daemon.clone().supervise(active));
        Desk { daemon, agent, log, _alive: Box::new((mutter, screens)) }
    }

    impl Desk {
        async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
            self.agent.handle(method, params).await.map_err(|e| format!("{e:?}"))
        }

        /// Ctrl and the left mouse button are down.
        async fn hold(&self) {
            self.call("input.key", json!({ "keys": "ctrl", "action": "hold" })).await.unwrap();
            let held = self.call("input.pointer", json!({ "action": "hold", "x": 10, "y": 10 })).await.unwrap();
            assert_eq!(held["held"], json!(["ctrl", "left button"]));
            assert_eq!(self.log.take(), ["+ctrl", "to 10,10", "+button 0"]);
        }

        /// A long drag, still running when this returns.
        async fn drag(&self) -> tokio::task::JoinHandle<Result<Value, Error>> {
            let agent = self.agent.clone();
            let drag = json!({ "action": "drag", "x": 10, "y": 10, "to_x": 190, "to_y": 90, "modifiers": ["shift"], "button": "right" });
            let task = tokio::spawn(async move { agent.handle("input.pointer", drag).await });
            sleep(Duration::from_millis(150)).await;
            assert_eq!(self.log.take()[..3], ["to 10,10", "+shift", "+button 1"]);
            task
        }
    }

    const UP: [&str; 2] = ["-button 0", "-ctrl"];

    /// Sorted, because a drag cut off and what is held go up side by side.
    fn ups(log: &Log) -> Vec<String> {
        let mut ups: Vec<_> = log.take().into_iter().filter(|event| !event.starts_with("to ")).collect();
        ups.sort();
        ups
    }

    #[tokio::test]
    async fn nothing_stays_down_after_kill_cancel_stop_or_a_lost_client() {
        const ALL: [&str; 4] = ["-button 0", "-button 1", "-ctrl", "-shift"];
        let desk = desk(None);
        desk.hold().await;
        let drag = desk.drag().await;
        let start = Instant::now();
        let killed = desk.daemon.kill_now("test").await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(100), "{:?}", start.elapsed());
        assert_eq!((ups(&desk.log), &killed["closed"]), (ALL.map(str::to_owned).to_vec(), &json!(true)));
        assert!(drag.await.unwrap().is_err() && desk.log.take().is_empty());

        let desk = self::desk(None);
        desk.hold().await;
        let drag = desk.drag().await;
        let start = Instant::now();
        assert_eq!(desk.daemon.client().handle("safety.cancel", Value::Null).await.unwrap()["stopped"], true);
        assert!(start.elapsed() < Duration::from_millis(100), "{:?}", start.elapsed());
        assert_eq!(ups(&desk.log), ALL);
        assert!(drag.await.unwrap().is_err() && desk.call("input.key", json!({ "keys": "ctrl", "action": "hold" })).await.is_err());

        let desk = self::desk(None);
        desk.hold().await;
        desk.call("session.stop", Value::Null).await.unwrap();
        assert_eq!(desk.log.take(), UP);

        let desk = self::desk(None);
        desk.hold().await;
        assert!(desk.agent.leave());
        assert_eq!(desk.log.take(), UP);
        // Someone who only watches changes nothing when they leave.
        desk.agent.uses_session();
        desk.hold().await;
        assert!(!desk.daemon.client().leave() && desk.log.take().is_empty());
    }

    #[tokio::test]
    async fn an_error_releases_everything_and_says_so() {
        let desk = desk(None);
        for (method, params) in [
            ("input.key", json!({ "keys": "a", "action": "hold" })),
            ("input.key", json!({ "keys": "quatsch" })),
            ("input.pointer", json!({ "action": "click", "x": 10, "y": 10 })),
            ("input.pointer", json!({ "action": "move", "x": 200, "y": 10 })),
            ("input.pointer", json!({ "action": "drag", "x": 10, "y": 10, "to_x": 10, "to_y": 100, "button": "right" })),
            ("input.text", json!({ "text": "hello" })),
        ] {
            desk.hold().await;
            let error = desk.call(method, params.clone()).await.unwrap_err();
            assert!(error.contains("Everything that was held is released"), "{params}: {error}");
            assert_eq!(desk.log.take(), UP, "{params}");
        }
        // Without anything held, an error says nothing about it.
        assert!(!desk.call("input.key", json!({ "keys": "quatsch" })).await.unwrap_err().contains("released"));
        desk.hold().await;
        assert_eq!(desk.call("input.release", Value::Null).await.unwrap()["released"], true);
        assert_eq!(desk.log.take(), UP);
    }

    #[tokio::test]
    async fn the_guard_sees_held_keys_and_pieces() {
        let desk = desk(None);
        let press = async |keys: &str| desk.call("input.key", json!({ "keys": keys })).await;
        // Typed letter by letter, the slash as shift+7 in two steps.
        for key in ["s", "u", "d", "o", "space", "r", "m", "space", "minus", "r", "f", "space"] {
            press(key).await.unwrap();
        }
        desk.call("input.key", json!({ "keys": "shift", "action": "hold" })).await.unwrap();
        desk.log.take();
        let error = press("7").await.unwrap_err();
        assert!(error.contains("hard guard") && error.contains("released"), "{error}");
        assert_eq!(desk.log.take(), ["-shift"]);
        // The number of a Unicode character, also in two steps
        desk.call("input.key", json!({ "keys": "ctrl+shift", "action": "hold" })).await.unwrap();
        assert!(press("u").await.unwrap_err().contains("hard guard"));
        // Holding is checked as well, not only pressing.
        assert!(desk.call("input.key", json!({ "keys": "ctrl", "action": "smash" })).await.unwrap_err().contains("-32602"));
    }

    #[tokio::test]
    async fn a_question_gets_free_keys_and_only_a_yes_presses_them_again() {
        let question =
            |timeout_ms: u64| json!({ "title": "Click?", "text": "", "at": [150, 50], "to": [10, 10], "timeout_ms": timeout_ms });
        for (answer, after) in [
            (Some(true), vec!["-ctrl", "to 150,50", "+ctrl"]),
            (Some(false), vec!["-ctrl", "to 150,50"]),
            (None, vec!["-ctrl", "to 150,50"]),
        ] {
            let desk = desk(answer);
            desk.call("input.key", json!({ "keys": "ctrl", "action": "hold" })).await.unwrap();
            desk.log.take();
            let result = desk.call("safety.confirm", question(300)).await.unwrap();
            assert_eq!((&result["allowed"], &result["changed"]), (&json!(answer == Some(true)), &json!(false)));
            assert_eq!(desk.log.take(), after, "{answer:?}");
            assert_eq!(result["held"].as_array().unwrap().len(), usize::from(answer == Some(true)));
        }
        // The kill switch during the question: the key that waits must not come back.
        let desk = desk(None);
        desk.call("input.key", json!({ "keys": "ctrl", "action": "hold" })).await.unwrap();
        let asking = tokio::spawn({
            let agent = desk.agent.clone();
            async move { agent.handle("safety.confirm", question(60_000)).await }
        });
        sleep(Duration::from_millis(600)).await;
        desk.daemon.kill_now("test").await.unwrap();
        assert!(asking.await.unwrap().is_err());
        assert_eq!(desk.log.take(), ["+ctrl", "-ctrl", "to 150,50"]);
        // A mouse button would come down again as a new click, so the question is not even asked.
        let desk = self::desk(Some(true));
        desk.hold().await;
        assert!(desk.call("safety.confirm", question(300)).await.is_err());
        assert_eq!(desk.log.take(), UP);
    }

    #[tokio::test]
    async fn points_on_two_screens_reach_the_right_one() {
        let desk = desk(None);
        for (x, y, to) in [(0, 0, "to 0,0"), (99, 50, "to 99,50"), (100, 50, "to 100,50"), (199, 99, "to 199,99")] {
            desk.call("input.pointer", json!({ "action": "move", "x": x, "y": y })).await.unwrap();
            assert_eq!(desk.log.take(), [to], "{x},{y}");
        }
        assert!(desk.call("input.pointer", json!({ "action": "move", "x": 200, "y": 0 })).await.is_err());
        let shot = desk.call("capture.screenshot", json!({})).await.unwrap();
        assert_eq!((&shot["width"], &shot["height"]), (&json!(200), &json!(100)));
    }
}
