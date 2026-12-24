//! Zustand und Ablauf des Control Centers.

use std::{
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use iced::{
    Event, Settings, Subscription, Task,
    event::Status as Handled,
    futures::{SinkExt, StreamExt, channel::mpsc::Sender},
    keyboard::{self, Key, key::Named},
    mouse, task, time, window,
};
use serde_json::json;
use tokio::task::spawn_blocking;

use crate::{
    agent::{self, Access, Job, Outcome, Phase},
    models::{Model, VAD},
    orb::{Mood, Orb},
    settings::{self, Language},
    stoopd::{Status, Stoopd},
    theme,
    view::view,
    voice::{
        self, Busy, Voice, speak,
        stt::{Backend, Place},
        words,
    },
};

pub const WIDTH: f32 = 400.0;
pub const HEIGHT: f32 = 700.0;
/// So lange kann sich ein neuer Auftrag noch auf den vorigen beziehen.
const CONTEXT: Duration = Duration::from_secs(600);
/// So lange nach dem letzten Druck auf den Not-Aus zählt ein Klick auf dieselbe Stelle noch nicht als „Unlock“.
/// Wer in Panik mehrmals klickt, darf nicht aus Versehen entsperren.
const HOLD: Duration = Duration::from_millis(1500);
/// So viele Zeilen behält der Ticker.
const LINES: usize = 12;

#[derive(Clone, Debug)]
pub enum Message {
    Connected(Result<Arc<Stoopd>, String>),
    Changed(Result<Status, String>),
    Voice(voice::Event),
    Agent(u64, agent::Event),
    /// Der Daemon hat den Abbruch bestätigt.
    Cancelled,
    KillDone(Duration),
    Answered(Result<(), String>),
    Spoken,
    Talk(bool),
    /// Maustaste oder Fokus losgelassen, egal wo
    Release,
    /// Das Fenster hat den Tastaturfokus bekommen oder verloren.
    Focus(bool),
    Pause(bool),
    Cancel,
    Kill,
    Unlock,
    Unlockable,
    Access(Access),
    HandsFree(bool),
    Speak(bool),
    Turbo(bool),
    Language(Language),
    Backend(Backend),
    Draft(String),
    Submit,
    Download(bool),
    Progress(u64),
    Downloaded(Result<(), String>),
    Tick(Instant),
    Drag,
    Minimize,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Task,
    Step,
    Failure,
    Stopped,
    Answer,
}

#[derive(Debug, PartialEq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
}

pub struct Run {
    id: u64,
    task: String,
    pub phase: Phase,
    /// Ob der Agent gerade ruhen soll
    resting: bool,
    handle: agent::Handle,
}

/// Fehlende Sprachmodelle: Frage und Fortschritt
pub struct Offer {
    pub models: Vec<&'static Model>,
    /// Bytes, sobald der Download läuft
    pub done: Option<u64>,
    go_on: Arc<AtomicBool>,
}

impl Offer {
    pub fn total(&self) -> u64 {
        self.models.iter().map(|model| model.bytes).sum()
    }
}

/// Ohne Anzeige kein Download. Was schon da ist, bleibt für das nächste Mal liegen.
impl Drop for Offer {
    fn drop(&mut self) {
        self.go_on.store(false, Ordering::Relaxed);
    }
}

pub struct App {
    pub settings: settings::Settings,
    pub turbo: bool,
    pub backends: Vec<Backend>,
    pub backend: Option<Backend>,
    pub access: Access,
    pub hands_free: bool,
    pub can_speak: bool,
    pub run: Option<Run>,
    pub draft: String,
    pub lines: Vec<Line>,
    pub offer: Option<Offer>,
    pub orb: Orb,
    /// Hinweis unter dem Zustand, bis zur nächsten Handlung
    note: Option<String>,
    stoopd: Option<Arc<Stoopd>>,
    status: Status,
    /// Not-Aus gedrückt, aber noch nicht bestätigt
    killing: bool,
    /// Ab dann geht „Unlock“.
    unlockable: Instant,
    /// Ein Abbruch ist unterwegs. Bis zu seiner Bestätigung wartet der nächste Auftrag.
    cancelling: bool,
    pending: Option<Job>,
    /// Ein anderes Programm steuert gerade den Desktop.
    pub foreign: bool,
    previous: Option<(String, String, Instant)>,
    voice: Voice,
    busy: Busy,
    pressed: bool,
    recording: bool,
    /// Hands-free: Der Name ist gefallen.
    hearing: bool,
    /// Die Erkennung rechnet noch, ob das ein „Stopp“ war.
    late: bool,
    /// Du hast den Lauf angehalten, oder ohne Lauf das Zuhören. Weiter geht es erst, wenn du es sagst.
    pub paused: bool,
    /// Das Fenster hat den Fokus.
    focused: bool,
    /// Es hat sich für einen Lauf selbst minimiert.
    hidden: bool,
    /// Eine Meldung mit dem letzten Ergebnis steht noch da.
    notified: bool,
    loading: bool,
    /// Die Aufnahme ist zu Ende, der Text noch nicht da.
    decoding: bool,
    speaking: Option<task::Handle>,
    runs: u64,
    last_tick: Option<Instant>,
}

pub fn run() -> iced::Result {
    // Mit VSync wartet der Treiber auf ein Zeichen des Compositors. Bleibt es aus, steht das ganze Fenster samt
    // Not-Aus, auf einer NVIDIA-Karte gemessen bis zu fünf Sekunden. Mehr als 30 Bilder je Sekunde entstehen hier nie.
    let settings = Settings { vsync: false, antialiasing: true, default_font: theme::FONT, ..Default::default() };
    let window = window::Settings {
        size: (WIDTH, HEIGHT).into(),
        resizable: false,
        decorations: false,
        transparent: true,
        exit_on_close_request: false,
        platform_specific: window::settings::PlatformSpecific { application_id: crate::launcher::ID.into(), ..Default::default() },
        ..Default::default()
    };
    iced::application(App::boot, App::update, view)
        .title("stoop")
        .theme(|_: &App| theme::theme())
        .style(|_, _| iced::theme::Style { background_color: iced::Color::TRANSPARENT, text_color: theme::TEXT })
        .subscription(App::subscription)
        .settings(settings)
        .window(window)
        .run()
}

/// GNOME kennt einen Schalter gegen Animationen.
fn is_calm() -> bool {
    let answer = Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "enable-animations"]).output();
    answer.is_ok_and(|output| output.stdout.starts_with(b"false"))
}

fn connect(delay: Duration) -> Task<Message> {
    let open = async move {
        tokio::time::sleep(delay).await;
        spawn_blocking(Stoopd::open).await.unwrap_or_else(|e| Err(e.to_string()))
    };
    Task::perform(open, Message::Connected)
}

impl App {
    fn boot() -> (Self, Task<Message>) {
        let (mut app, voice) = Self::new(settings::Settings::load(), Backend::all());
        app.orb.calm = is_calm();
        (app, Task::batch([voice, connect(Duration::ZERO)]))
    }

    fn new(settings: settings::Settings, backends: Vec<Backend>) -> (Self, Task<Message>) {
        let (voice, events) = Voice::new();
        let backend = backends.iter().find(|backend| backend.id == settings.speech_model).or(backends.first()).cloned();
        voice.select(backend.clone(), settings.language);
        let app = Self {
            turbo: settings.is_turbo(),
            settings,
            backends,
            backend,
            access: Access::Safe,
            hands_free: false,
            can_speak: speak::is_available(),
            run: None,
            draft: String::new(),
            lines: Vec::new(),
            offer: None,
            orb: Orb::default(),
            note: None,
            stoopd: None,
            status: Status { state: "idle".into(), killed_by: None },
            killing: false,
            unlockable: Instant::now(),
            cancelling: false,
            pending: None,
            foreign: false,
            previous: None,
            voice,
            busy: Busy::No,
            pressed: false,
            recording: false,
            hearing: false,
            late: false,
            paused: false,
            focused: false,
            hidden: false,
            notified: false,
            loading: false,
            decoding: false,
            speaking: None,
            runs: 0,
            last_tick: None,
        };
        (app, Task::stream(events.map(Message::Voice)))
    }

    fn subscription(&self) -> Subscription<Message> {
        let clock = if self.orb.is_moving() && !self.hidden {
            time::every(Duration::from_millis(33)).map(Message::Tick)
        } else {
            Subscription::none()
        };
        Subscription::batch([iced::event::listen_with(input), window::close_requests().map(|_| Message::Close), clock])
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.react(message);
        // Solange du mit stoop sprichst, tut der Agent nichts. Was du sagst, könnte ihn ja anhalten.
        let rest = self.paused || self.late || self.is_heard();
        if let Some(run) = &mut self.run
            && run.resting != rest
        {
            run.resting = rest;
            run.handle.rest(rest);
        }
        self.orb.show(self.mood());
        if !self.orb.is_moving() {
            self.last_tick = None;
        }
        let busy = match &self.run {
            Some(run) if run.phase == Phase::Asking => Busy::Asking,
            Some(_) if self.paused => Busy::Paused,
            Some(_) => Busy::Agent,
            // Auch ein Auftrag, der noch auf das Ende des vorigen wartet, lässt sich mit einem „Stopp“ abbrechen.
            None if self.foreign || self.pending.is_some() => Busy::Agent,
            None if self.speaking.is_some() => Busy::Speaking,
            None if self.paused => Busy::Paused,
            None => Busy::No,
        };
        if busy != self.busy {
            self.busy = busy;
            self.voice.busy(busy);
        }
        task
    }

    fn react(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick(now) => {
                let seconds = self.last_tick.map_or(0.016, |last| (now - last).as_secs_f32());
                self.last_tick = Some(now);
                self.orb.tick(seconds.min(0.1));
            }
            Message::Connected(Ok(stoopd)) => {
                let status = stoopd.call("daemon.status", json!({}));
                self.stoopd = Some(stoopd);
                self.note = None;
                return Task::perform(status, |answer| Message::Changed(answer.map(Status::from)));
            }
            Message::Connected(Err(why)) => {
                self.note = Some(why);
                return connect(Duration::from_secs(3));
            }
            Message::Changed(Ok(status)) => return self.changed(status),
            Message::Changed(Err(why)) => return self.lost(why),
            Message::Voice(event) => return self.heard(event),
            Message::Agent(id, event) if self.run.as_ref().is_some_and(|run| run.id == id) => return self.progressed(event),
            Message::Agent(..) => {}
            Message::Cancelled => {
                self.cancelling = false;
                if let Some(job) = self.pending.take() {
                    return self.launch(job);
                }
            }
            Message::KillDone(took) => {
                self.killing = false;
                eprintln!("Kill switch confirmed after {:.1} ms", took.as_secs_f64() * 1000.0);
            }
            Message::Answered(Ok(())) | Message::Unlockable => {}
            Message::Answered(Err(why)) => self.note = Some(why),
            Message::Spoken => self.speaking = None,
            Message::Talk(true) => return self.press(),
            Message::Talk(false) | Message::Release => self.release(),
            Message::Focus(on) => {
                self.focused = on;
                if on {
                    self.hidden = false;
                    self.notify("", "");
                } else {
                    self.release();
                }
            }
            Message::Pause(on) => self.pause(on),
            Message::Cancel => {
                self.note = None;
                self.forget();
                return self.cancel();
            }
            Message::Kill => return self.kill(),
            Message::Unlock if !self.can_unlock() => return self.hold(),
            Message::Unlock => {
                if let Some(stoopd) = &self.stoopd {
                    return Task::perform(stoopd.call("daemon.reset", json!({})), |answer| Message::Answered(answer.map(drop)));
                }
            }
            // Während jemand den Desktop steuert, ist das alles gesperrt. Sonst könnte ein Agent sich selbst mehr erlauben.
            Message::Access(access) if !self.is_locked() => self.access = access,
            Message::HandsFree(on) if !on || !self.is_locked() => self.hands_free(on),
            Message::Speak(on) if !self.is_locked() => {
                self.settings.speak_results = on;
                self.settings.save();
            }
            Message::Turbo(on) if !self.is_locked() => {
                (self.turbo, self.settings.turbo) = (on, Some(on));
                self.settings.save();
            }
            Message::Language(language) if !self.is_locked() => {
                self.settings.language = language;
                self.selected();
            }
            Message::Backend(backend) if !self.is_locked() => {
                self.settings.speech_model.clone_from(&backend.id);
                self.offer = None;
                if self.hands_free && backend.missing().is_some() {
                    self.hands_free(false);
                }
                self.backend = Some(backend);
                self.selected();
                self.is_voice_ready();
            }
            Message::Draft(draft) if !self.is_locked() => self.draft = draft,
            // Ohne Daemon bleibt der Text im Feld stehen.
            Message::Submit if !self.is_locked() && self.stoopd.is_some() => {
                let task = self.draft.trim().to_owned();
                if !task.is_empty() {
                    self.draft.clear();
                    return self.begin(task);
                }
            }
            Message::Access(_)
            | Message::HandsFree(_)
            | Message::Speak(_)
            | Message::Turbo(_)
            | Message::Language(_)
            | Message::Backend(_)
            | Message::Draft(_)
            | Message::Submit => {}
            Message::Download(yes) => return self.download(yes),
            Message::Progress(done) => {
                if let Some(offer) = &mut self.offer {
                    offer.done = Some(done);
                }
            }
            Message::Downloaded(result) => {
                self.offer = None;
                if result.is_ok() {
                    self.voice.prepare();
                }
                self.note = result.err();
            }
            Message::Drag => return window::latest().and_then(window::drag),
            Message::Minimize => return window::latest().and_then(|id| window::minimize(id, true)),
            Message::Close => {
                self.hush();
                // Danach endet auch der Agent, denn mit dem Griff schließt sich seine Eingabe.
                let _ = self.cancel();
                self.run = None;
                if let Some(stoopd) = self.stoopd.take() {
                    stoopd.close();
                }
                _exit(0);
            }
        }
        Task::none()
    }

    // Daemon

    fn changed(&mut self, status: Status) -> Task<Message> {
        let (was_active, was_down) = (self.status.state == "active", self.is_down());
        self.status = status;
        let active = self.status.state == "active";
        // Nach dem eigenen Lauf bleibt die Sitzung noch einen Moment offen, das ist kein fremder.
        self.foreign = active && (self.foreign || !was_active && self.run.is_none() && !self.cancelling);
        // Einen fremden Agenten kann stoop nicht ruhen lassen, also behauptet es das auch nicht.
        self.paused &= !self.foreign;
        if self.is_killed() {
            self.stop_everything();
            if !was_down {
                return Task::batch([self.watch(), self.hold()]);
            }
        }
        self.watch()
    }

    fn hold(&mut self) -> Task<Message> {
        self.unlockable = Instant::now() + HOLD;
        Task::perform(async { tokio::time::sleep(HOLD).await }, |()| Message::Unlockable)
    }

    pub fn can_unlock(&self) -> bool {
        self.is_killed() && Instant::now() >= self.unlockable
    }

    fn watch(&self) -> Task<Message> {
        let Some(stoopd) = &self.stoopd else { return Task::none() };
        Task::perform(stoopd.changed(&self.status.state), Message::Changed)
    }

    fn lost(&mut self, why: String) -> Task<Message> {
        let Some(stoopd) = self.stoopd.take() else { return Task::none() };
        // Kann `close` kurz blockieren, wartet darauf ein anderer Thread.
        drop(spawn_or_drop(stoopd));
        let old = why.contains("daemon.wait");
        self.stop_everything();
        (self.foreign, self.cancelling, self.killing) = (false, false, false);
        self.note =
            Some(if old { "The running stoopd is older than this control center. Update it: cargo install stoopd".into() } else { why });
        connect(Duration::from_secs(1))
    }

    fn is_killed(&self) -> bool {
        self.status.state == "killed"
    }

    pub fn is_down(&self) -> bool {
        self.killing || self.is_killed()
    }

    /// Bedienelemente, über die ein laufender Agent seine Rechte ändern könnte, sind solange gesperrt.
    pub fn is_locked(&self) -> bool {
        self.run.is_some() || self.foreign || self.cancelling || self.is_down()
    }

    /// Not-Aus. Zuerst geht die Nachricht an den Daemon, alles andere ist Aufräumen.
    fn kill(&mut self) -> Task<Message> {
        let killed = self.stoopd.as_ref().map(Stoopd::kill);
        self.stop_everything();
        let Some(killed) = killed else {
            self.note = Some("stoopd is not running, so nothing can act on the desktop.".into());
            return Task::none();
        };
        self.killing = true;
        self.note = None;
        Task::batch([Task::perform(killed, Message::KillDone), self.hold()])
    }

    fn stop_everything(&mut self) {
        if let Some(run) = self.run.take() {
            run.handle.kill();
            self.remember(run.task, "Stopped by the kill switch.");
            self.line(Kind::Stopped, "By the kill switch");
        }
        self.pending = None;
        self.voice.off();
        self.hush();
        (self.hands_free, self.pressed, self.recording, self.paused) = (false, false, false, false);
        (self.hearing, self.late, self.decoding) = (false, false, false);
    }

    /// Verwirft, was gerade gesagt wird. Nach einem Abbruch darf daraus kein neuer Auftrag mehr werden.
    fn forget(&mut self) {
        self.voice.forget();
        (self.hearing, self.late, self.decoding, self.paused) = (false, false, false, false);
    }

    /// Ob du gerade mit stoop sprichst oder es das Gesagte noch versteht.
    fn is_heard(&self) -> bool {
        self.pressed || self.recording || self.decoding || self.hearing
    }

    // Agent

    fn begin(&mut self, task: String) -> Task<Message> {
        self.note = None;
        if self.is_down() {
            self.note = Some("Unlock first. The kill switch is still active.".into());
            return Task::none();
        }
        if self.stoopd.is_none() {
            return Task::none();
        }
        let cancel = self.cancel();
        let previous =
            self.previous.as_ref().filter(|(.., at)| at.elapsed() < CONTEXT).map(|(task, outcome, _)| (task.clone(), outcome.clone()));
        self.line(Kind::Task, &task);
        let job = Job { task, access: self.access, previous, turbo: self.turbo };
        if self.cancelling {
            self.pending = Some(job);
            return cancel;
        }
        self.launch(job)
    }

    fn launch(&mut self, job: Job) -> Task<Message> {
        if self.is_down() || self.stoopd.is_none() {
            return Task::none();
        }
        self.runs += 1;
        // Die alte Meldung läge sonst im Bild des Agenten.
        self.notify("", "");
        let (id, task) = (self.runs, job.task.clone());
        let (handle, events) = agent::start(job);
        self.run = Some(Run { id, task, phase: Phase::Thinking, resting: false, handle });
        let events = Task::run(events, move |event| Message::Agent(id, event));
        if !self.focused {
            return events;
        }
        // Dann gibt GNOME den Fokus dem Fenster darunter. Dort will der Agent tippen.
        self.hidden = true;
        Task::batch([window::latest().and_then(|id| window::minimize(id, true)), events])
    }

    fn pause(&mut self, on: bool) {
        self.note = match (on, self.run.is_some() || self.pending.is_some() || self.hands_free) {
            (true, _) if self.foreign => Some("This agent was not started here, so it cannot be paused. It can be stopped.".into()),
            (true, false) => Some("There is nothing to pause.".into()),
            (false, _) if !self.paused => Some("There is nothing to go on with.".into()),
            _ => {
                self.paused = on;
                None
            }
        };
    }

    /// Hält an, was gerade läuft: den eigenen Agenten, einen fremden oder die Sprachausgabe.
    fn cancel(&mut self) -> Task<Message> {
        self.hush();
        self.pending = None;
        self.paused = false;
        if let Some(run) = self.run.take() {
            run.handle.cancel();
            self.remember(run.task, "Interrupted by the user before it was finished.");
            self.line(Kind::Stopped, "By you");
        } else if !self.foreign {
            return Task::none();
        }
        let Some(stoopd) = &self.stoopd else { return Task::none() };
        self.cancelling = true;
        self.foreign = false;
        // Der Daemon lässt sofort alle Tasten los und nimmt von diesem Lauf nichts mehr an.
        Task::perform(stoopd.call("safety.cancel", json!({})), |_| Message::Cancelled)
    }

    fn progressed(&mut self, event: agent::Event) -> Task<Message> {
        match event {
            agent::Event::Phase { phase } => {
                if let Some(run) = &mut self.run
                    && run.phase != phase
                {
                    run.phase = phase;
                    self.note = None;
                }
            }
            agent::Event::Step { actions, .. } => {
                for action in actions {
                    let kind = if action.result == "Done." { Kind::Step } else { Kind::Failure };
                    self.line(kind, &action.label);
                }
            }
            agent::Event::End { result, text } => {
                self.note = None;
                self.paused = false;
                if let Some(run) = self.run.take() {
                    // Selbst wieder aufklappen kann sich ein Fenster unter Wayland nicht. Ein Klick auf die Meldung tut es.
                    if self.hidden {
                        self.notify(&run.task, &text);
                    }
                    self.remember(run.task, &text);
                }
                if result != Outcome::Killed {
                    self.line(if result == Outcome::Error { Kind::Failure } else { Kind::Answer }, &text);
                }
                if self.settings.speak_results && self.can_speak && matches!(result, Outcome::Done | Outcome::Stopped) {
                    let (task, handle) = Task::perform(speak::say(text, self.settings.language), |()| Message::Spoken).abortable();
                    self.speaking = Some(handle);
                    return task;
                }
            }
        }
        Task::none()
    }

    /// Zeigt eine GNOME-Meldung oder nimmt sie mit einem leeren Text wieder weg.
    fn notify(&mut self, title: &str, text: &str) {
        if self.notified == text.is_empty()
            && let Some(stoopd) = &self.stoopd
        {
            self.notified = !text.is_empty();
            drop(stoopd.call("desktop.notify", json!({ "title": title, "text": text })));
        }
    }

    fn remember(&mut self, task: String, outcome: &str) {
        self.previous = Some((task, outcome.into(), Instant::now()));
    }

    fn line(&mut self, kind: Kind, text: &str) {
        self.lines.push(Line { kind, text: text.split_whitespace().collect::<Vec<_>>().join(" ") });
        let excess = self.lines.len().saturating_sub(LINES);
        self.lines.drain(..excess);
    }

    // Stimme

    /// Ob Sprache bereitsteht. Sonst erscheint die Frage nach dem Download.
    fn is_voice_ready(&mut self) -> bool {
        let Some(backend) = &self.backend else {
            self.note = Some("No speech recognition is set up. See the README.".into());
            return false;
        };
        let voice = cfg!(feature = "local-stt").then_some(&VAD).filter(|vad| !vad.exists());
        let missing: Vec<_> = backend.missing().into_iter().chain(voice).collect();
        if missing.is_empty() {
            self.offer = None;
            return true;
        }
        self.offer.get_or_insert(Offer { models: missing, done: None, go_on: Arc::default() });
        false
    }

    fn press(&mut self) -> Task<Message> {
        if self.pressed || self.is_down() || self.stoopd.is_none() || !self.is_voice_ready() {
            return Task::none();
        }
        self.note = None;
        self.decoding = false;
        self.pressed = true;
        // „Listening“ erscheint erst, wenn wirklich Ton kommt. Was vorher gesagt wird, hört niemand.
        self.recording = self.voice.talk(true);
        self.hush();
        // Der eigene Agent ruht, bis klar ist, was du willst. Einen fremden kann stoop nur anhalten.
        if self.foreign { self.cancel() } else { Task::none() }
    }

    fn release(&mut self) {
        if std::mem::take(&mut self.pressed) {
            self.voice.talk(false);
        }
    }

    fn hands_free(&mut self, on: bool) {
        self.note = None;
        if on && !cfg!(feature = "local-stt") {
            self.note = Some("Hands-free needs a build with local speech recognition.".into());
        } else if !on || self.is_voice_ready() {
            self.hands_free = on;
            self.hearing = false;
            self.paused &= on || self.run.is_some();
            self.voice.hands_free(on);
        }
    }

    fn selected(&mut self) {
        self.voice.select(self.backend.clone(), self.settings.language);
        self.settings.save();
    }

    fn hush(&mut self) {
        if let Some(speaking) = self.speaking.take() {
            speaking.abort();
            speak::hush();
        }
    }

    fn heard(&mut self, event: voice::Event) -> Task<Message> {
        use voice::Event;
        match event {
            Event::Live => self.recording = self.pressed,
            Event::Level(level) => self.orb.hear(level),
            Event::Hearing(on) => {
                self.hearing = on;
                if on {
                    self.hush();
                }
            }
            Event::Late(on) => self.late = on,
            Event::Loading(on) => self.loading = on,
            Event::TalkOver(more) => {
                self.voice.talk_over();
                // War die Taste inzwischen wieder gedrückt, meldet erst `Live`, dass das Mikrofon etwas hört.
                self.recording &= self.pressed;
                self.decoding = more;
            }
            Event::NotUnderstood => {
                self.decoding = false;
                self.note = Some("I did not catch that. Hold the orb while you speak.".into());
            }
            Event::OnlyClicks => {
                self.decoding = false;
                self.note = Some("Only a click counts here. Choose Allow or Deny in the GNOME notification.".into());
            }
            Event::Failed(why) => {
                self.voice.off();
                // Wer sich auf ein gesprochenes „Stopp“ verlässt, soll keinen Agenten haben, der es nicht mehr hört.
                let task = if self.hands_free { self.cancel() } else { Task::none() };
                // Vielleicht war das Unverstandene ein „Stopp“. Und wen du ruhen lässt, der läuft deshalb nicht wieder los.
                self.paused = (self.paused || self.is_heard()) && self.run.is_some();
                (self.hands_free, self.pressed, self.recording) = (false, false, false);
                (self.hearing, self.late, self.decoding) = (false, false, false);
                self.note = Some(if self.paused { format!("{}. The agent is paused.", why.trim_end_matches('.')) } else { why });
                return task;
            }
            // Ab hier ist das Gesagte verstanden. Kill und Unlock gehen nur mit der Hand.
            Event::Interrupt(_) | Event::Heard(_) if self.is_down() => {}
            Event::Interrupt(text) => {
                (self.decoding, self.hearing) = (false, false);
                let runs = self.run.is_some() || self.foreign || self.pending.is_some() || self.speaking.is_some();
                let task = self.cancel();
                self.note = Some(match words::is_stop(&text) {
                    _ if runs => format!("Stopped, because you said “{}”.", short(&text)),
                    true => format!("You said “{}”, so nothing was started.", short(&text)),
                    false => format!("I heard “{}”. Say a whole sentence to start a task.", short(&text)),
                });
                return task;
            }
            Event::Pause | Event::Resume => {
                (self.decoding, self.hearing) = (false, false);
                self.pause(event == Event::Pause);
            }
            Event::Heard(text) => {
                (self.decoding, self.hearing) = (false, false);
                return self.begin(text);
            }
        }
        Task::none()
    }

    fn download(&mut self, yes: bool) -> Task<Message> {
        let Some(offer) = &mut self.offer else { return Task::none() };
        if !yes {
            self.offer = None;
            return Task::none();
        }
        if offer.done.is_some() {
            return Task::none();
        }
        offer.done = Some(0);
        offer.go_on.store(true, Ordering::Relaxed);
        let (models, go_on) = (offer.models.clone(), offer.go_on.clone());
        let wanted = go_on.clone();
        Task::stream(iced::stream::channel(8, async move |mut out: Sender<Message>| {
            let mut progress = out.clone();
            let work = move || {
                let mut before = 0;
                for model in models {
                    let mut shown = 0;
                    model.download(|done| {
                        // Ein Schritt je Megabyte reicht für den Balken.
                        if done >= shown + 1_000_000 {
                            shown = done;
                            let _ = progress.try_send(Message::Progress(before + done));
                        }
                        go_on.load(Ordering::Relaxed)
                    })?;
                    before += model.bytes;
                }
                Ok(())
            };
            let result = spawn_blocking(work).await.unwrap_or_else(|e| Err(e.to_string()));
            if wanted.load(Ordering::Relaxed) {
                let _ = out.send(Message::Downloaded(result)).await;
            }
        }))
    }

    // Anzeige

    pub fn mood(&self) -> Mood {
        if self.is_down() {
            return Mood::Locked;
        }
        if self.recording || self.hearing {
            return Mood::Listening;
        }
        match &self.run {
            _ if self.stoopd.is_none() => Mood::Offline,
            Some(run) if run.phase == Phase::Asking => Mood::Asking,
            _ if self.paused => Mood::Paused,
            Some(run) => match run.phase {
                Phase::Acting => Mood::Acting,
                _ => Mood::Thinking,
            },
            None if self.decoding || self.loading || self.pending.is_some() => Mood::Thinking,
            None if self.foreign => Mood::Acting,
            None if self.speaking.is_some() => Mood::Speaking,
            None => Mood::Idle,
        }
    }

    fn is_waiting(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.phase == Phase::Waiting)
    }

    pub fn title(&self) -> &'static str {
        match self.mood() {
            Mood::Offline => "Offline",
            Mood::Idle => "Ready",
            Mood::Listening => "Listening",
            Mood::Thinking if self.loading => "Loading speech model",
            Mood::Thinking if self.is_waiting() => "Waiting",
            Mood::Thinking => "Thinking",
            Mood::Acting if self.foreign => "Another agent is acting",
            Mood::Acting => "Acting",
            Mood::Asking => "Waiting for you",
            Mood::Paused => "Paused",
            Mood::Speaking => "Speaking",
            Mood::Locked if self.is_killed() => "Locked",
            Mood::Locked => "Stopping",
        }
    }

    pub fn hint(&self) -> String {
        if let Some(note) = &self.note {
            return note.clone();
        }
        let cloud = self.backend.as_ref().filter(|backend| backend.place() == Place::Cloud);
        match self.mood() {
            Mood::Offline => "Starting stoopd".into(),
            Mood::Idle if self.hands_free => match (cloud, self.access) {
                (Some(backend), _) => format!("Say “Stoop” and what to do. All you say goes to {backend}."),
                (None, Access::Full) => "Say “Stoop” and what to do. It runs without asking.".into(),
                (None, Access::Safe) => "Say “Stoop” and what to do".into(),
            },
            Mood::Idle => "Hold the orb or Space and speak".into(),
            Mood::Listening if self.pressed => "Let go when you are done".into(),
            Mood::Paused if self.hands_free => "Say “continue” or “Stoop” to go on".into(),
            Mood::Paused => "The desktop is yours until you go on".into(),
            Mood::Thinking if self.loading => "This takes up to half a minute the first time".into(),
            Mood::Thinking if self.run.is_none() => String::new(),
            Mood::Thinking if self.is_waiting() => "The model takes no more requests this minute. It goes on by itself.".into(),
            Mood::Thinking | Mood::Acting if self.hands_free => "Say “stop” or “pause”, or press Esc to cancel".into(),
            Mood::Thinking | Mood::Acting => "Press Esc to cancel, or hold Space to speak".into(),
            Mood::Asking => "Choose Allow or Deny in the GNOME notification".into(),
            Mood::Speaking if self.hands_free => "Say “stop” or press Esc for silence".into(),
            Mood::Speaking => "Press Esc for silence".into(),
            Mood::Listening => String::new(),
            Mood::Locked if self.status.killed_by.is_some() => "Nothing can act on your desktop until you unlock it".into(),
            Mood::Locked => String::new(),
        }
    }

    pub fn is_talkable(&self) -> bool {
        !self.is_down() && self.stoopd.is_some()
    }
}

unsafe extern "C" {
    /// Endet sofort und ohne Aufräumen. Rechnet beim geordneten Ende noch ein Thread auf der Grafikkarte, räumt der
    /// Treiber ihm die Daten weg, und das Programm stürzt ab. Darauf zu warten dauert beim ersten Start Sekunden.
    safe fn _exit(status: std::ffi::c_int) -> !;
}

/// Der letzte Besitzer wartet beim Aufräumen auf den Daemon, das soll nicht die Oberfläche anhalten.
fn spawn_or_drop(stoopd: Arc<Stoopd>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().spawn(move || drop(stoopd))
}

/// Gehörtes für einen Hinweis: ohne Satzzeichen am Ende, und von langen Sätzen nur das Ende, darin steckt das „Stopp“.
pub fn short(text: &str) -> String {
    let text = text.trim_end_matches(['.', '!', '?']);
    let excess = text.chars().count().saturating_sub(40);
    if excess == 0 { text.into() } else { ['…'].into_iter().chain(text.chars().skip(excess)).collect() }
}

fn input(event: Event, handled: Handled, _: window::Id) -> Option<Message> {
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, repeat: false, .. }) => match key.as_ref() {
            Key::Named(Named::Escape) => Some(Message::Cancel),
            Key::Named(Named::Space) if handled == Handled::Ignored && modifiers.is_empty() => Some(Message::Talk(true)),
            Key::Character("k") if modifiers == keyboard::Modifiers::CTRL => Some(Message::Kill),
            _ => None,
        },
        Event::Keyboard(keyboard::Event::KeyReleased { key: Key::Named(Named::Space), .. }) => Some(Message::Talk(false)),
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Some(Message::Release),
        Event::Window(window::Event::Focused) => Some(Message::Focus(true)),
        Event::Window(window::Event::Unfocused) => Some(Message::Focus(false)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Lines},
        os::unix::net::UnixStream,
    };

    use serde_json::Value;

    use super::*;

    /// Die andere Seite des Sockets. Aufgaben startet hier niemand, denn niemand führt die `Task`s aus.
    struct Daemon(Lines<BufReader<UnixStream>>);

    impl Daemon {
        fn method(&mut self) -> String {
            serde_json::from_str::<Value>(&self.0.next().unwrap().unwrap()).unwrap()["method"].as_str().unwrap().into()
        }

        fn is_silent(&mut self) -> bool {
            self.0.next().is_none_or(|line| line.is_err())
        }
    }

    fn app() -> (App, Daemon) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        theirs.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let mut app = App::new(settings::Settings::default(), Vec::new()).0;
        let mut daemon = Daemon(BufReader::new(theirs).lines());
        let _ = app.update(Message::Connected(Stoopd::with(ours, None)));
        assert_eq!(daemon.method(), "daemon.status");
        state(&mut app, &mut daemon, "idle");
        (app, daemon)
    }

    fn state(app: &mut App, daemon: &mut Daemon, state: &str) {
        let _ = app.update(Message::Changed(Ok(Status { state: state.into(), killed_by: None })));
        assert_eq!(daemon.method(), "daemon.wait");
    }

    fn start(app: &mut App, task: &str) {
        let _ = app.update(Message::Draft(task.into()));
        let _ = app.update(Message::Submit);
    }

    fn say(app: &mut App, text: &str) {
        let _ = app.update(Message::Voice(voice::Event::Heard(text.into())));
    }

    #[test]
    fn kill_reaches_the_daemon_before_anything_else() {
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        app.hands_free = true;
        let _ = app.update(Message::Kill);
        // Die Nachricht ist schon geschrieben, obwohl noch keine `Task` lief.
        assert_eq!(daemon.method(), "safety.kill");
        assert!(app.run.is_none() && !app.hands_free && app.mood() == Mood::Locked);
        state(&mut app, &mut daemon, "killed");
        let _ = app.update(Message::KillDone(Duration::ZERO));
        say(&mut app, "öffne bitte Firefox");
        start(&mut app, "Open Firefox");
        assert!(app.run.is_none() && app.mood() == Mood::Locked);
        // Ein zweiter Klick auf dieselbe Stelle entsperrt nicht gleich wieder.
        let _ = app.update(Message::Unlock);
        assert!(daemon.is_silent());
        app.unlockable = Instant::now();
        let _ = app.update(Message::Unlock);
        assert_eq!(daemon.method(), "daemon.reset");
        state(&mut app, &mut daemon, "idle");
        say(&mut app, "öffne bitte Firefox");
        assert!(app.run.is_some());
    }

    #[test]
    fn a_kill_from_elsewhere_ends_the_run_too() {
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        state(&mut app, &mut daemon, "killed");
        assert!(app.run.is_none() && app.is_down());
    }

    #[test]
    fn a_new_command_replaces_the_run_instead_of_waiting() {
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        let first = app.run.as_ref().unwrap().id;
        let _ = app.update(Message::Voice(voice::Event::Interrupt("nein öffne".into())));
        assert_eq!(daemon.method(), "safety.cancel");
        assert!(app.run.is_none());
        say(&mut app, "nein öffne den Editor");
        assert!(app.run.is_none(), "erst muss der Daemon den Abbruch bestätigen");
        let _ = app.update(Message::Cancelled);
        let run = app.run.as_ref().unwrap();
        assert_eq!((run.task.as_str(), run.id), ("nein öffne den Editor", first + 1));
        // Was der alte Agent noch meldet, gilt nicht mehr.
        let _ = app.update(Message::Agent(first, agent::Event::End { result: Outcome::Cancelled, text: String::new() }));
        assert!(app.run.is_some());
        assert!(daemon.is_silent());
    }

    #[test]
    fn a_deaf_hands_free_mode_stops_the_run() {
        for (hands_free, runs) in [(true, false), (false, true)] {
            let (mut app, mut daemon) = app();
            start(&mut app, "Open the calculator");
            app.hands_free = hands_free;
            let _ = app.update(Message::Voice(voice::Event::Failed("The microphone is not available".into())));
            assert!(app.run.is_some() == runs && !app.hands_free);
            assert_eq!(daemon.is_silent(), runs);
        }
    }

    #[test]
    fn a_broken_microphone_does_not_wake_a_paused_agent() {
        let (mut app, _daemon) = app();
        start(&mut app, "Open the calculator");
        let _ = app.update(Message::Pause(true));
        voice(&mut app, voice::Event::Failed("The microphone is not available".into()));
        assert!(app.paused && app.run.as_ref().unwrap().resting);
        let _ = app.update(Message::Pause(false));
        assert!(!app.run.as_ref().unwrap().resting);
        // Mitten im Sprechen: Das könnte ein „Stopp“ gewesen sein.
        voice(&mut app, voice::Event::TalkOver(true));
        voice(&mut app, voice::Event::Failed("The speech recognition failed".into()));
        assert!(app.paused && app.run.as_ref().unwrap().resting && app.note.as_ref().unwrap().contains("paused"));
    }

    #[test]
    fn a_pause_reaches_the_task_that_is_about_to_start() {
        let (mut app, _daemon) = app();
        start(&mut app, "Open the calculator");
        say(&mut app, "open Firefox");
        voice(&mut app, voice::Event::Pause);
        let _ = app.update(Message::Cancelled);
        assert!(app.paused && app.run.as_ref().unwrap().resting);
    }

    #[test]
    fn a_spoken_yes_leaves_the_agent_free() {
        let (mut app, _daemon) = app();
        start(&mut app, "Open the calculator");
        voice(&mut app, voice::Event::TalkOver(true));
        assert!(app.run.as_ref().unwrap().resting);
        voice(&mut app, voice::Event::OnlyClicks);
        assert!(!app.run.as_ref().unwrap().resting && app.note.is_some());
    }

    #[test]
    fn a_task_that_waits_for_the_old_one_can_be_stopped() {
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        say(&mut app, "open Firefox");
        assert!(app.run.is_none() && app.pending.is_some() && app.busy == Busy::Agent);
        voice(&mut app, voice::Event::Interrupt("Stopp".into()));
        let _ = app.update(Message::Cancelled);
        assert!(app.run.is_none() && app.pending.is_none() && app.busy == Busy::No);
        assert_eq!(daemon.method(), "safety.cancel");
    }

    #[test]
    fn stop_alone_starts_nothing() {
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        let _ = app.update(Message::Voice(voice::Event::Interrupt("Stopp".into())));
        assert_eq!(daemon.method(), "safety.cancel");
        let _ = app.update(Message::Cancelled);
        for text in ["Stopp", "Shop", "Open the calculator. Stop it!"] {
            let _ = app.update(Message::Voice(voice::Event::Interrupt(text.into())));
            assert!(app.run.is_none() && app.note.is_some(), "{text}");
        }
        assert!(daemon.is_silent());
    }

    fn voice(app: &mut App, event: voice::Event) {
        let _ = app.update(Message::Voice(event));
    }

    #[test]
    fn the_agent_rests_while_you_speak_and_while_paused() {
        use voice::Event;
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        let resting = |app: &App| app.run.as_ref().unwrap().resting;
        assert!(!resting(&app));
        // „Stoop …“, und dann kommt nichts Brauchbares
        voice(&mut app, Event::Hearing(true));
        assert!(resting(&app) && app.mood() == Mood::Listening);
        voice(&mut app, Event::Hearing(false));
        assert!(!resting(&app));
        voice(&mut app, Event::Late(true));
        assert!(resting(&app));
        voice(&mut app, Event::Late(false));

        voice(&mut app, Event::Hearing(true));
        voice(&mut app, Event::Pause);
        voice(&mut app, Event::Hearing(false));
        assert!(resting(&app) && app.mood() == Mood::Paused && app.busy == Busy::Paused);
        voice(&mut app, Event::Resume);
        assert!(!resting(&app) && app.busy == Busy::Agent);
        let _ = app.update(Message::Pause(true));
        assert!(resting(&app));
        // Ein neuer Auftrag ersetzt den ruhenden und ruht selbst nicht.
        say(&mut app, "open Firefox");
        assert_eq!(daemon.method(), "safety.cancel");
        let _ = app.update(Message::Cancelled);
        assert!(!resting(&app) && !app.paused);
        assert!(daemon.is_silent());
    }

    #[test]
    fn only_a_run_or_listening_can_be_paused() {
        let (mut app, _daemon) = app();
        voice(&mut app, voice::Event::Pause);
        assert!(!app.paused && app.note.is_some());
        app.hands_free = true;
        voice(&mut app, voice::Event::Pause);
        assert!(app.paused && app.mood() == Mood::Paused && app.busy == Busy::Paused && !app.is_locked());
        say(&mut app, "open Firefox");
        assert!(!app.paused && app.run.is_some());
    }

    #[test]
    fn nothing_claims_to_be_paused_that_is_not() {
        let (mut app, mut daemon) = app();
        app.hands_free = true;
        voice(&mut app, voice::Event::Pause);
        assert!(app.paused);
        // Ein Agent im Terminal beginnt: Der ruht nicht.
        state(&mut app, &mut daemon, "active");
        assert!(app.foreign && !app.paused && app.busy == Busy::Agent);
        voice(&mut app, voice::Event::Pause);
        assert!(!app.paused && app.note.as_ref().unwrap().contains("stopped"));
        state(&mut app, &mut daemon, "idle");
        voice(&mut app, voice::Event::Pause);
        assert!(app.paused);
        let _ = app.update(Message::HandsFree(false));
        assert!(!app.paused && app.busy == Busy::No);
    }

    #[test]
    fn the_window_steps_aside_only_when_it_has_the_focus() {
        for focused in [true, false] {
            let (mut app, _daemon) = app();
            let _ = app.update(Message::Focus(focused));
            start(&mut app, "Open the calculator");
            assert_eq!(app.hidden, focused);
            // Ohne Zuschauer dreht sich auch kein Orb.
            let _ = app.update(Message::Focus(false));
            let _ = app.update(Message::Focus(true));
            assert!(!app.hidden);
        }
    }

    #[test]
    fn a_running_agent_cannot_change_its_own_rights() {
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        let locked = |app: &mut App| {
            for message in [
                Message::Access(Access::Full),
                Message::HandsFree(true),
                Message::Draft("x".into()),
                Message::Speak(true),
                Message::Turbo(true),
            ] {
                let _ = app.update(message);
            }
            assert!(app.access == Access::Safe && !app.hands_free && app.draft.is_empty() && !app.settings.speak_results && !app.turbo);
        };
        locked(&mut app);
        let _ = app.update(Message::Agent(1, agent::Event::End { result: Outcome::Done, text: "ok".into() }));
        // Dasselbe gilt, wenn ein Agent im Terminal läuft. Den kann Esc hier trotzdem anhalten.
        state(&mut app, &mut daemon, "active");
        assert!(app.foreign);
        locked(&mut app);
        let _ = app.update(Message::Cancel);
        assert_eq!(daemon.method(), "safety.cancel");
        let _ = app.update(Message::Cancelled);
        state(&mut app, &mut daemon, "idle");
        let _ = app.update(Message::Access(Access::Full));
        assert!(app.access == Access::Full);
    }

    #[test]
    fn the_own_session_does_not_look_foreign_after_the_end() {
        let (mut app, mut daemon) = app();
        start(&mut app, "Open the calculator");
        state(&mut app, &mut daemon, "active");
        let _ = app.update(Message::Agent(1, agent::Event::End { result: Outcome::Done, text: "ok".into() }));
        assert!(!app.is_locked());
        assert_eq!(app.mood(), Mood::Idle);
    }
}
