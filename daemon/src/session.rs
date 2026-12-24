//! Eine Sitzung ist eine Portal-Freigabe mit Bildstrom und Eingabe. Sie lebt so lange wie eine
//! Aufgabe. Ohne Sitzung hält der Daemon nichts offen: keinen Strom, keinen Timer, kein Portal.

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
use crate::capture::{Capture, Wait};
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
    /// Aufbau und Abbau einer Sitzung schließen sich gegenseitig aus.
    lifecycle: Mutex<()>,
    usage: std::sync::Mutex<Usage>,
    /// `safety.cancel`: Verbindungen mit einer kleineren Nummer dürfen nichts mehr tun.
    cancelled: watch::Sender<u64>,
    #[cfg(feature = "input")]
    guard: std::sync::Mutex<Guard>,
}

struct Usage {
    next: u64,
    /// Verbindungen, die eine Sitzung nutzen. Wer nur zusieht wie das Control Center, zählt nicht.
    users: HashSet<u64>,
    last: Instant,
}

/// Eine Verbindung zum Socket.
#[derive(Clone)]
pub struct Client {
    id: u64,
    daemon: Arc<Daemon>,
}

struct Active {
    /// Nummer der Verbindung, die die Sitzung gestartet hat.
    client: u64,
    portal: Portal,
    parts: Parts,
    /// Nur eine Eingabe gleichzeitig, auch bei mehreren Clients.
    turn: Mutex<()>,
    /// Ende der letzten Eingabe, die noch auf keinem Screenshot zu sehen war.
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
    /// So lange darf sich nichts mehr bewegt haben.
    calm_ms: u64,
    /// So lange wird nach einer Eingabe höchstens auf eine Reaktion gewartet.
    react_ms: u64,
    /// Danach kommt das Bild auch dann, wenn sich noch etwas bewegt.
    timeout_ms: u64,
    /// Hat der Bildschirm mehr Pixel, wird das Bild verkleinert.
    max_pixels: u32,
    /// JPEG-Qualität von 1 bis 100.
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

/// Der Zustand, den der Client schon kennt.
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
    /// Terminals brauchen `ctrl+shift+v`.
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
    /// Ziel eines Klicks. Der Zeiger fährt vor der Frage dorthin, damit du siehst, worum es geht.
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

    /// Ab jetzt hängt eine Sitzung auch an dieser Verbindung, außer sie wurde abgebrochen.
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

    /// Die Verbindung ist getrennt. Aktionen, die noch laufen, halten die Sitzung nicht offen.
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
        // Diese beiden zählen nicht als Nutzung.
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
            // Sonst schlösse ein abgebrochener Agent beim Aufräumen die Sitzung seines Nachfolgers.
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

    /// Antwortet, sobald der Zustand nicht mehr `state` ist. So braucht ein Zuschauer keinen Timer.
    async fn changed(&self, Seen { state }: Seen) -> Result<Value, Error> {
        let (mut kill, mut active) = (self.kill.watch(), self.active.subscribe());
        loop {
            // Während des Aufbaus und Abbaus gilt noch der alte Zustand.
            let now = match (kill.borrow_and_update().is_some(), active.borrow_and_update().is_some()) {
                (true, _) => "killed",
                (_, true) => "active",
                _ => "idle",
            };
            if now != state {
                let mut status = self.status();
                status["state"] = now.into(); // Nie `busy`, sonst fragte der Client sofort wieder.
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

    /// Löst den Not-Aus aus und wartet, bis die Sitzung wirklich zu ist.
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

    /// Bricht die laufende Aktion ab und schließt die Sitzung, ohne den Daemon zu sperren. Alle bisherigen
    /// Verbindungen verlieren damit ihr Recht zu handeln. Der alte Agent kann also nicht weitermachen,
    /// ein neuer sofort anfangen.
    async fn cancel(&self) -> Result<Value, Error> {
        let start = Instant::now();
        let limit = {
            let mut usage = self.usage.lock().unwrap();
            self.cancelled.send_replace(usage.next);
            usage.users.clear();
            usage.next
        };
        // Ein Aufbau, der noch läuft, bricht von selbst ab.
        drop(self.lifecycle.lock().await);
        let old = self.active.borrow().clone().filter(|active| active.client < limit);
        let stopped = match old {
            Some(active) => self.stop(Some(&active)).await,
            None => false,
        };
        Ok(json!({ "stopped": stopped, "cancel_ms": ms(start) }))
    }

    /// Wartet, bis dieser Client nichts mehr tun darf, und liefert den Grund.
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

    /// Ob dieser Client noch handeln darf.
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

    /// Schließt die Sitzung, wenn der Not-Aus kommt, GNOME sie beendet oder niemand sie mehr nutzt.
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
        // Ein unerwartetes Ende sperrt den Daemon. Sonst könnte der Agent mit dem gespeicherten Token
        // gleich weitermachen, obwohl du in GNOME auf „Beenden“ geklickt hast. Beim normalen Abbau
        // endet der Strom auch, aber dann ist die Sitzung schon nicht mehr die aktuelle.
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

    /// `only` schützt eine inzwischen neu gestartete Sitzung vor dem Aufräumen der alten.
    async fn stop(&self, only: Option<&Arc<Active>>) -> bool {
        let _busy = self.lifecycle.lock().await;
        if only.is_some_and(|only| !self.is_current(only)) {
            return false;
        }
        let Some(active) = self.active.send_replace(None) else { return false };
        let start = Instant::now();
        // Eine laufende Eingabe endet zuerst. Beim Not-Aus ist das sofort der Fall.
        let _turn = timeout(Duration::from_secs(3), active.turn.lock()).await;
        #[cfg(feature = "input")]
        if let Some(clipboard) = &active.parts.clipboard {
            tokio::select! { biased; _ = self.kill.wait() => {}, _ = clipboard.finish() => {} }
        }
        active.parts.close().await;
        let portal = Instant::now();
        active.portal.close().await;
        log!("Session closed after {} ms, {} ms of that in GNOME", ms(start), ms(portal));
        true
    }

    #[cfg(feature = "capture")]
    async fn screenshot(&self, client: u64, p: Screenshot) -> Result<Value, Error> {
        use base64::{Engine, engine::general_purpose::STANDARD};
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
            shot = capture.frame(acted, &wait) => shot,
        };
        let (frame, settled) = shot.map_err(|e| Error::new(Error::CAPTURE, e))?;
        let (capture_ms, encoding) = (ms(start), Instant::now());
        let (width, height) = (frame.width, frame.height);
        let encoded = tokio::task::spawn_blocking(move || {
            let (jpeg, width, height) = frame.jpeg(p.quality, p.max_pixels)?;
            Ok::<_, String>((STANDARD.encode(jpeg), width, height))
        });
        let (data, image_width, image_height) =
            encoded.await.map_err(|e| e.to_string()).flatten().map_err(|e| Error::new(Error::CAPTURE, e))?;
        Ok(json!({
            "mime": "image/jpeg", "data": data, "width": width, "height": height, "image_width": image_width, "image_height": image_height,
            "calm": settled, "capture_ms": capture_ms, "encode_ms": ms(encoding),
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
                    // Bis zum Tastendruck darf niemand die geprüfte Zwischenablage austauschen.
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
        // Beim Not-Aus fällt `action` mitten im Ablauf weg und lässt dabei alle Tasten los.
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

    /// Fragt dich mit einer GNOME-Meldung um Erlaubnis. Solange sie offen ist, ruht jede Eingabe,
    /// der Agent kann sie also nicht selbst wegklicken.
    ///
    /// `changed` heißt: Am Zielpunkt ist nach der Antwort etwas anderes zu sehen als bei der Frage.
    /// Das passiert leicht, denn der Klick auf die Meldung schließt zum Beispiel offene Menüs.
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
            // Unter dem Zeiger hält die Meldung die Tastatur. Springt er weg, bevor sie zu ist, bleibt sie dort hängen.
            calm().await?;
            let mut changed = allowed;
            // Nach dem Klick wandert die Hand oft noch kurz weiter, dann fehlt der Zeiger am Ziel.
            for _ in 0..3 {
                changed = changed && differs(&before, &look().await?);
            }
            Ok(json!({ "allowed": allowed, "changed": changed }))
        };
        let result = asked.await;
        // Not-Aus, Abbruch oder Sitzungsende während der Frage gehen jeder Antwort vor.
        self.session(client)?;
        result
    }

    #[cfg(not(all(feature = "capture", feature = "input")))]
    async fn confirm(&self, _: u64, _: Value) -> Result<Value, Error> {
        Err(disabled())
    }
}

impl Parts {
    /// Koordinaten sind Pixel im Screenshot. Hier werden daraus Anteile der Bildgröße.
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

    async fn close(&self) {
        #[cfg(feature = "input")]
        if let Some(clipboard) = &self.clipboard {
            let _ = timeout(Duration::from_millis(500), clipboard.restore()).await;
        }
        #[cfg(feature = "capture")]
        if let Some(capture) = &self.capture {
            capture.stop().await;
        }
    }
}

/// Mit Eingabe ist es eine RemoteDesktop-Sitzung, die den Bildstrom mitträgt, sonst nur ScreenCast.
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

    /// Kehrt zurück, wenn GNOME die Sitzung von sich aus beendet.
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

    #[allow(unused_variables)] // `want` ist nur mit Eingabe von Bedeutung.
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
    #[allow(clippy::needless_update)] // Ohne das Feature `input` gibt es keine weiteren Felder.
    Ok((Parts { capture: Some(capture), ..Default::default() }, info))
}

#[cfg(feature = "input")]
#[allow(unused_variables)] // `kill` braucht nur der Bildstrom.
async fn connect_control(
    session: &Arc<Session<RemoteDesktop>>,
    with_capture: bool,
    kill: &Kill,
    start: Instant,
) -> Result<(Parts, Value), Error> {
    let remote = RemoteDesktop::new().await?;
    let name = if with_capture { "control" } else { "input" };
    let token = token::load(name);
    // Bei gemischten Sitzungen gehört das Token zu den Geräten. Für die Bildquelle lehnt das Portal es ab.
    let devices = SelectDevicesOptions::default()
        .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
        .set_persist_mode(PersistMode::ExplicitlyRevoked)
        .set_restore_token(token.as_deref());
    remote.select_devices(session, devices).await?.response()?;
    let cast = Screencast::new().await?;
    if with_capture {
        cast.select_sources(session, sources()).await?.response()?;
    }
    let clipboard = Clipboard::request(session.clone()).await?;
    let started = remote.start(session, None, Default::default()).await?.response()?;
    let controls = started.devices().contains(DeviceType::KEYBOARD | DeviceType::POINTER);
    // Eine unvollständige Freigabe nicht speichern, sonst käme der Dialog nie wieder.
    let complete = controls && started.is_clipboard_enabled();
    token::store(name, started.restore_token().filter(|_| complete));
    if !controls {
        return Err(Error::new(Error::PORTAL, "Mouse and keyboard were not allowed in the GNOME dialog"));
    }
    let portal_ms = ms(start);
    let stream = started.streams().first();
    let mapping = stream.and_then(|s| s.mapping_id()).map(str::to_owned);
    let mut parts = Parts { clipboard: started.is_clipboard_enabled().then_some(clipboard), ..Default::default() };
    #[cfg(feature = "capture")]
    if with_capture {
        let node = stream.ok_or_else(no_stream)?.pipe_wire_node_id();
        let fd = cast.open_pipe_wire_remote(session, Default::default()).await?;
        parts.capture = Some(Capture::start(fd, node, kill.clone()).await.map_err(|e| Error::new(Error::CAPTURE, e))?);
    }
    let fd = remote.connect_to_eis(session, Default::default()).await?;
    parts.input = Some(Input::start(fd, mapping).await.map_err(|e| Error::new(Error::INPUT, e))?);
    let info = info(parts.size(), token.is_some(), parts.clipboard.is_some(), portal_ms, start);
    Ok((parts, info))
}

fn info(size: Option<(u32, u32)>, token: bool, clipboard: bool, portal_ms: Value, start: Instant) -> Value {
    let (width, height) = size.unzip();
    json!({ "width": width, "height": height, "token_used": token, "clipboard": clipboard, "portal_ms": portal_ms, "start_ms": ms(start) })
}

/// Meldet dem Portal eine feste App-ID, damit das gespeicherte Token unabhängig vom Startort gilt.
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

/// Millisekunden mit einer Nachkommastelle.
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
