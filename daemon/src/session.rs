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
use ashpd::desktop::{
    PersistMode, ResponseError, Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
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
    input::{Button, Input},
};
use crate::{
    kill::Kill,
    log,
    rpc::{Error, args},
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
}

impl Default for Want {
    fn default() -> Self {
        Self { capture: cfg!(feature = "capture"), input: cfg!(feature = "input") }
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
}

impl Default for Screenshot {
    fn default() -> Self {
        Self { calm_ms: 120, react_ms: 400, timeout_ms: 2000, max_pixels: u32::MAX, quality: 85 }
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

    /// The connection is gone. Actions still running do not keep the session open.
    pub fn leave(&self) {
        let mut usage = self.daemon.usage.lock().unwrap();
        if usage.users.remove(&self.id) {
            usage.last = Instant::now();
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
            "input.pointer" | "input.key" | "input.text" => self.input(client, method, params).await,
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
            ready = portal.connect(want, &self.kill, start) => ready,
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
            _ = active.parts.ended() => Some("the video stream or the input connection broke"),
            _ = self.unused() => {
                log!("The session is no longer in use");
                None
            }
        };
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
        let wait = Wait { calm: millis(p.calm_ms), react: millis(p.react_ms), max: millis(p.timeout_ms) };
        let acted = active.acted.lock().unwrap().take();
        let shot = tokio::select! {
            biased;
            why = self.revoked(client) => return Err(why),
            shot = capture.shot(acted, &wait, Size { max_pixels: p.max_pixels, quality: p.quality }) => shot,
        };
        let shot = shot.map_err(|e| Error::new(Error::CAPTURE, e))?;
        let (capture_ms, encoding) = (ms(start), Instant::now());
        let (width, height) = (shot.frame.width, shot.frame.height);
        let (data, image_width, image_height) =
            shot.encoded.await.map_err(|e| e.to_string()).flatten().map_err(|e| Error::new(Error::CAPTURE, e))?;
        Ok(json!({
            "mime": "image/jpeg", "data": data, "width": width, "height": height, "image_width": image_width, "image_height": image_height,
            "calm": shot.settled, "capture_ms": capture_ms, "encode_ms": ms(encoding),
        }))
    }

    #[cfg(not(feature = "capture"))]
    async fn screenshot(&self, client: u64, p: Screenshot) -> Result<Value, Error> {
        let _ = (client, p.calm_ms, p.react_ms, p.timeout_ms, p.max_pixels, p.quality);
        Err(disabled())
    }

    #[cfg(feature = "input")]
    async fn input(&self, client: u64, method: &str, params: Value) -> Result<Value, Error> {
        let active = self.session(client)?;
        let parts = &active.parts;
        let input = parts.input.as_ref().ok_or_else(|| Error::new(Error::INPUT, "This session runs without input"))?;
        let _turn = active.turn.lock().await;
        let start = Instant::now();
        let mut result = json!({});
        let action = async {
            match method {
                "input.pointer" => match args(params)? {
                    Pointer::Move { x, y } => {
                        let (x, y) = parts.at(x, y)?;
                        input.move_to(x, y).await
                    }
                    Pointer::Click { count, .. } if !(1..=3).contains(&count) => return Err(Error::new(-32602, "count must be 1 to 3")),
                    Pointer::Click { x, y, button, count } => {
                        let (x, y) = parts.at(x, y)?;
                        input.click(x, y, button, count).await
                    }
                    Pointer::Scroll { dx, dy, .. } if dx.unsigned_abs().max(dy.unsigned_abs()) > 50 => {
                        return Err(Error::new(-32602, "at most 50 wheel clicks at once"));
                    }
                    Pointer::Scroll { x, y, dx, dy } => {
                        let (x, y) = parts.at(x, y)?;
                        input.scroll(x, y, dx, dy).await
                    }
                },
                "input.key" => {
                    let Keys { keys } = args(params)?;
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
                    input.chord(&keys).await
                }
                _ => {
                    let Text { text, paste_keys } = args(params)?;
                    if text.is_empty() {
                        return Err(Error::new(-32602, "text is empty"));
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
            }
            .map_err(|e| Error::new(Error::INPUT, e))
        };
        // On the kill switch `action` is dropped in the middle of the sequence and releases all keys.
        tokio::select! {
            biased;
            why = self.revoked(client) => return Err(why),
            done = action => done?,
        }
        *active.acted.lock().unwrap() = Some(Instant::now());
        result["input_ms"] = ms(start);
        Ok(result)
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
        let Confirm { title, text, at, timeout_ms } = args(params)?;
        let active = self.session(client)?;
        let Parts { capture: Some(capture), input: Some(input), .. } = &active.parts else {
            return Err(Error::new(Error::INPUT, "Approvals need a session with capture and input"));
        };
        let _turn = active.turn.lock().await;
        let wait = Wait { calm: Duration::from_millis(120), react: Duration::from_millis(400), max: Duration::from_secs(2) };
        let calm = async || capture.frame(Some(Instant::now()), &wait).await.map_err(|e| Error::new(Error::CAPTURE, e));
        let look = async || -> Result<Vec<[u8; 4]>, Error> {
            let Some((x, y)) = at else { return Ok(Vec::new()) };
            let point = active.parts.at(x, y)?;
            input.move_to(point.0, point.1).await.map_err(|e| Error::new(Error::INPUT, e))?;
            Ok(calm().await?.0.around(x as u32, y as u32))
        };
        let mut current = self.active.subscribe();
        let end = async {
            let _ = timeout(Duration::from_millis(timeout_ms), current.wait_for(|now| !is_same(now, &active))).await;
        };
        let asked = async {
            let before = look().await?;
            let allowed = confirm::ask(&title, &text, end).await.map_err(|e| Error::new(Error::PORTAL, e.to_string()))?;
            if !allowed {
                // Nothing follows here. The next screenshot waits until the notification is gone.
                *active.acted.lock().unwrap() = Some(Instant::now());
                return Ok(json!({ "allowed": false, "changed": false }));
            }
            // Under the pointer the notification holds the keyboard. If the pointer jumps away
            // before the notification is gone, it stays stuck there.
            calm().await?;
            let mut changed = true;
            // After the click the hand often drifts a little further, then the pointer is missing at the target.
            for _ in 0..3 {
                changed = changed && differs(&before, &look().await?);
            }
            Ok(json!({ "allowed": true, "changed": changed }))
        };
        let result = asked.await;
        // Kill switch, cancellation or session end during the question take precedence over any answer.
        self.session(client)?;
        result
    }

    #[cfg(not(all(feature = "capture", feature = "input")))]
    async fn confirm(&self, _: u64, _: Value) -> Result<Value, Error> {
        Err(disabled())
    }
}

impl Parts {
    /// Coordinates are pixels in the screenshot. Here they become fractions of the picture size.
    #[cfg(feature = "input")]
    fn at(&self, x: f64, y: f64) -> Result<(f64, f64), Error> {
        let (width, height) = self.size().ok_or_else(|| Error::new(Error::INPUT, "The screen size is not known yet"))?;
        let (width, height) = (f64::from(width), f64::from(height));
        if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) {
            return Err(Error::new(-32602, format!("Point {x},{y} is outside the screenshot ({width}x{height})")));
        }
        Ok(((x + 0.5) / width, (y + 0.5) / height))
    }

    #[cfg(feature = "input")]
    fn size(&self) -> Option<(u32, u32)> {
        #[cfg(feature = "capture")]
        if let Some(capture) = &self.capture {
            return capture.size();
        }
        self.input.as_ref()?.size()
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
        };
        if let Err(e) = closed {
            log!("The portal session was already closed: {e}");
        }
    }

    #[allow(unused_variables)] // `want` only matters with input.
    async fn connect(&self, want: Want, kill: &Kill, start: Instant) -> Result<(Parts, Value), Error> {
        match self {
            #[cfg(feature = "capture")]
            Self::Capture(session) => connect_capture(session, kill, start).await,
            #[cfg(feature = "input")]
            Self::Control(session) => connect_control(session, want.capture, kill, start).await,
        }
    }
}

fn sources() -> SelectSourcesOptions {
    SelectSourcesOptions::default().set_sources(SourceType::MONITOR).set_multiple(false).set_cursor_mode(CursorMode::EMBEDDED)
}

#[cfg(feature = "capture")]
async fn connect_capture(session: &Session<Screencast>, kill: &Kill, start: Instant) -> Result<(Parts, Value), Error> {
    let cast = Screencast::new().await?;
    let token = token::load("capture");
    let sources = sources().set_persist_mode(PersistMode::ExplicitlyRevoked).set_restore_token(token.as_deref());
    cast.select_sources(session, sources).await?.response()?;
    let started = cast.start(session, None, Default::default()).await?.response()?;
    token::store("capture", started.restore_token());
    let portal_ms = ms(start);
    let node = started.streams().first().ok_or_else(no_stream)?.pipe_wire_node_id();
    let fd = cast.open_pipe_wire_remote(session, Default::default()).await?;
    let capture = Capture::start(fd, node, kill.clone()).await.map_err(|e| Error::new(Error::CAPTURE, e))?;
    let info = info(capture.size(), token.is_some(), false, portal_ms, start);
    #[allow(clippy::needless_update)] // Without the `input` feature there are no other fields.
    Ok((Parts { capture: Some(capture), ..Default::default() }, info))
}

#[cfg(feature = "input")]
#[allow(unused_variables)] // Only the picture stream needs `kill`.
async fn connect_control(
    session: &Arc<Session<RemoteDesktop>>,
    with_capture: bool,
    kill: &Kill,
    start: Instant,
) -> Result<(Parts, Value), Error> {
    let remote = RemoteDesktop::new().await?;
    let name = if with_capture { "control" } else { "input" };
    let token = token::load(name);
    // In mixed sessions the token belongs to the devices. For the screen source the portal rejects it.
    let devices = SelectDevicesOptions::default()
        .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
        .set_persist_mode(PersistMode::ExplicitlyRevoked)
        .set_restore_token(token.as_deref());
    let choose = async {
        remote.select_devices(session, devices).await?.response()?;
        let cast = Screencast::new().await?;
        if with_capture {
            cast.select_sources(session, sources()).await?.response()?;
        }
        Ok(cast)
    };
    // The portal takes this at any time before `Start`, independent of the devices and sources.
    let (cast, clipboard) = tokio::try_join!(choose, Clipboard::request(session.clone()))?;
    let started = remote.start(session, None, Default::default()).await?.response()?;
    let controls = started.devices().contains(DeviceType::KEYBOARD | DeviceType::POINTER);
    // Do not save an incomplete permission, otherwise the dialog would never come back.
    let complete = controls && started.is_clipboard_enabled();
    token::store(name, started.restore_token().filter(|_| complete));
    if !controls {
        return Err(Error::new(Error::PORTAL, "Mouse and keyboard were not allowed in the GNOME dialog"));
    }
    let portal_ms = ms(start);
    let stream = started.streams().first();
    let mapping = stream.and_then(|s| s.mapping_id()).map(str::to_owned);
    let mut parts = Parts { clipboard: started.is_clipboard_enabled().then_some(clipboard), ..Default::default() };
    let input = async {
        let fd = remote.connect_to_eis(session, Default::default()).await?;
        Input::start(fd, mapping).await.map_err(|e| Error::new(Error::INPUT, e))
    };
    #[cfg(feature = "capture")]
    let input = {
        let capture = async {
            if !with_capture {
                return Ok(None);
            }
            let node = stream.ok_or_else(no_stream)?.pipe_wire_node_id();
            let fd = cast.open_pipe_wire_remote(session, Default::default()).await?;
            Capture::start(fd, node, kill.clone()).await.map(Some).map_err(|e| Error::new(Error::CAPTURE, e))
        };
        let (capture, input) = both(capture, input).await?;
        parts.capture = capture;
        input
    };
    #[cfg(not(feature = "capture"))]
    let input = input.await?;
    parts.input = Some(input);
    let info = info(parts.size(), token.is_some(), parts.clipboard.is_some(), portal_ms, start);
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

fn info(size: Option<(u32, u32)>, token: bool, clipboard: bool, portal_ms: Value, start: Instant) -> Value {
    let (width, height) = size.unzip();
    json!({ "width": width, "height": height, "token_used": token, "clipboard": clipboard, "portal_ms": portal_ms, "start_ms": ms(start) })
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

#[cfg(feature = "capture")]
fn no_stream() -> Error {
    Error::new(Error::PORTAL, "GNOME did not share a screen")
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
}
