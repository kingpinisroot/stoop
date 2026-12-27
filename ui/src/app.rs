//! State and flow of the control center.

use std::{
    path::PathBuf,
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
    agent::{self, Access, Job, Outcome, Phase, Recipient},
    floating::{self, Answer, Look},
    management::{Action as ModelAction, Entry, Item, Management},
    marker::{self, Target},
    models::{Model, Part, VAD},
    orb::{Mood, Orb},
    providers::{Field, Provider, Providers, Typed},
    settings::{self, Engine, Language},
    shortcut,
    stoopd::{Status, Stoopd},
    theme, update,
    view::view,
    voice::{
        self, Busy, Voice, piper,
        speak::{Plan, Speaker, Speech},
        stt::{Backend, Place},
        words,
    },
    voices::{Sample, Voices},
};

pub const WIDTH: f32 = 400.0;
pub const HEIGHT: f32 = 700.0;
/// How long a new task may still refer to the previous one.
const CONTEXT: Duration = Duration::from_secs(600);
/// How long after the last press of the kill switch a click on the same spot does not count as "Unlock" yet.
/// Someone clicking several times in panic must not unlock by accident.
const HOLD: Duration = Duration::from_millis(1500);
/// This much of the previous task and of its outcome goes along with a new one. Every step sends it again.
const REMEMBERED: usize = 600;
/// How many lines the ticker keeps.
const LINES: usize = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Control,
    Voice,
    Providers,
}

#[derive(Clone, Debug)]
pub enum Message {
    Connected(Result<Arc<Stoopd>, String>),
    /// Whether animations are turned off in GNOME.
    Calm(bool),
    Changed(Result<Status, String>),
    Voice(voice::Event),
    Agent(u64, agent::Event),
    /// The daemon has confirmed the cancel.
    Cancelled,
    KillDone(Duration),
    Answered(Result<(), String>),
    /// This text is over, and what went wrong with it.
    Spoken(u64, Option<String>),
    Talk(bool),
    /// Mouse button or focus released, anywhere
    Release,
    /// The window gained or lost keyboard focus.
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
    Tab(Tab),
    Provider(Provider),
    Field(Field, Typed),
    /// Write what is in the tab into the file.
    Save,
    /// Remove a saved key.
    Clear(Field),
    /// Your answer to whether the model provider may get screenshots.
    Consent(bool),
    Management(bool),
    Manage(Item, ModelAction),
    Managed(u64, Result<Entry, String>),
    StopManaging,
    CheckUpdates,
    Checked(update::Outcome),
    CopyRelease,
    Download(bool),
    /// Of this download, so many bytes are there.
    Progress(u64, u64),
    Downloaded(u64, Result<(), String>),
    Engine(Engine),
    /// Language of the results that are read aloud
    SpokenLanguage(Language),
    /// Read results in this voice.
    Choose(&'static piper::Voice),
    /// Play a sample, or stop it.
    Preview(Option<Sample>),
    /// Download a voice, or stop that.
    Fetch(Option<&'static piper::Voice>),
    /// Of this download, so many bytes are there.
    Fetching(u64, u64),
    Fetched(u64, Result<(), String>),
    /// The Piper you installed yourself, if there is one
    Found(Option<PathBuf>),
    /// Delete a voice from this computer.
    Remove(&'static piper::Voice),
    Tick(Instant),
    /// Show where the agent clicks, or not.
    Marker(bool),
    /// Show or hide the floating orb.
    Float(bool),
    Floating(u64, floating::Event),
    Shortcut(shortcut::Event),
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
    /// Whether the agent should rest right now
    resting: bool,
    /// It has begun to work on the desktop.
    is_acting: bool,
    handle: agent::Handle,
}

/// A task whose agent is already loading. If it is dropped, the task never starts.
struct Next {
    id: u64,
    agent: agent::Waiting,
}

/// A task that waits until you agree that its model provider gets screenshots. Nothing was sent yet.
pub struct Disclosure {
    task: String,
    pub to: Recipient,
}

/// Missing speech models: prompt and progress
pub struct Offer {
    /// What an earlier attempt still reports does not count.
    id: u64,
    pub models: Vec<&'static Model>,
    /// Bytes, as soon as the download runs
    pub done: Option<u64>,
    go_on: Arc<AtomicBool>,
    is_seen: Arc<AtomicBool>,
    ended: Option<Result<(), String>>,
}

impl Offer {
    pub fn total(&self) -> u64 {
        self.models.iter().map(|model| model.bytes).sum()
    }
}

/// No download without a display. What is already there stays for next time.
impl Drop for Offer {
    fn drop(&mut self) {
        self.go_on.store(false, Ordering::Relaxed);
    }
}

/// A text that is being read aloud
struct Speaking {
    id: u64,
    speech: Speech,
    task: task::Handle,
    /// If it is only a preview
    sample: Option<Sample>,
}

pub struct App {
    pub tab: Tab,
    pub providers: Providers,
    pub voices: Voices,
    pub management: Management,
    pub checking: bool,
    pub release: Option<update::Outcome>,
    checked: Option<update::Outcome>,
    pub settings: settings::Settings,
    /// Whether Gemini does the tasks, no matter if because of the switch or as the configured provider
    pub turbo: bool,
    pub backends: Vec<Backend>,
    pub backend: Option<Backend>,
    pub access: Access,
    pub hands_free: bool,
    pub can_speak: bool,
    worker: agent::Worker,
    /// A task is likely: someone speaks, types, or could say the name at any time.
    is_expecting: bool,
    pub run: Option<Run>,
    pub draft: String,
    pub lines: Vec<Line>,
    pub offer: Option<Offer>,
    /// Counts the offers.
    offers: u64,
    pub disclosure: Option<Disclosure>,
    pub orb: Orb,
    floating: Option<floating::Handle>,
    /// Counts the floating orbs. What an old one still reports does not matter.
    floats: u64,
    /// The last result, as long as the floating orb shows it. It has no timer, only you or a new task end it.
    answer: Option<Answer>,
    /// The keys that show and hide the orb, as soon as GNOME has confirmed them
    keys: Option<String>,
    /// GNOME is asking about the keys or watching them.
    is_shortcut_open: bool,
    /// Note below the state, until the next action
    note: Option<String>,
    stoopd: Option<Arc<Stoopd>>,
    status: Status,
    /// Kill switch pressed, but not confirmed yet
    killing: bool,
    /// From then on, "Unlock" works.
    unlockable: Instant,
    /// A cancel is in flight. The next task waits until it is confirmed.
    cancelling: bool,
    pending: Option<Next>,
    /// Another program is controlling the desktop right now.
    pub foreign: bool,
    previous: Option<(String, String, Instant)>,
    voice: Voice,
    busy: Busy,
    pressed: bool,
    recording: bool,
    /// Hands-free: the name was said.
    hearing: bool,
    /// Speech recognition is still computing whether that was a "stop".
    late: bool,
    /// You paused the run, or listening when there is no run. It only goes on when you say so.
    pub paused: bool,
    /// The window has focus.
    focused: bool,
    /// It minimized itself for a run.
    hidden: bool,
    /// A notification with the last result is still shown.
    notified: bool,
    loading: bool,
    /// The recording has ended, the text is not there yet.
    decoding: bool,
    speaking: Option<Speaking>,
    /// Counts the texts that were read aloud.
    texts: u64,
    runs: u64,
    last_tick: Option<Instant>,
}

pub fn run() -> iced::Result {
    // With VSync the driver waits for a signal from the compositor. If it does not come, the whole window including
    // the kill switch stalls for up to five seconds measured on an NVIDIA card. More than 30 frames per second never
    // happen here.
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

/// GNOME has a setting to turn off animations. The window does not wait for the answer.
fn ask_calm() -> Task<Message> {
    let ask = || {
        let answer = Command::new("gsettings").args(["get", "org.gnome.desktop.interface", "enable-animations"]).output();
        answer.is_ok_and(|output| output.stdout.starts_with(b"false"))
    };
    Task::perform(async move { spawn_blocking(ask).await.unwrap_or(false) }, Message::Calm)
}

/// A program has to say itself whether it is Piper, and in Python that takes seconds. The window does not wait for it.
fn find_piper() -> Task<Message> {
    Task::perform(async { spawn_blocking(piper::in_path).await.ok().flatten() }, Message::Found)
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
        let (mut app, voice) = Self::new(settings::Settings::load(), Backend::all(), Providers::new(settings::env_file()));
        let desktop = if cfg!(test) { Task::none() } else { app.connect_desktop() };
        (app, Task::batch([voice, desktop]))
    }

    fn connect_desktop(&mut self) -> Task<Message> {
        let floating = if self.settings.orb_hidden { Task::none() } else { self.float() };
        let shortcut = if self.settings.no_shortcut { Task::none() } else { self.listen() };
        let own = if self.voices.speaker.piper.has_own() { Task::none() } else { find_piper() };
        Task::batch([connect(Duration::ZERO), ask_calm(), floating, shortcut, own])
    }

    fn new(settings: settings::Settings, backends: Vec<Backend>, providers: Providers) -> (Self, Task<Message>) {
        let (voice, events) = Voice::new();
        let backend = backends.iter().find(|backend| backend.id == settings.speech_model).or(backends.first()).cloned();
        voice.select(backend.clone(), settings.language);
        let voices = Voices::new(Speaker::known());
        let app = Self {
            tab: Tab::default(),
            turbo: settings.is_turbo() || providers.configured == Provider::Gemini,
            providers,
            can_speak: voices.speaker.can_speak(&settings),
            voices,
            management: Management::default(),
            checking: false,
            release: None,
            checked: None,
            settings,
            backends,
            backend,
            access: Access::Safe,
            hands_free: false,
            worker: agent::Worker::default(),
            is_expecting: false,
            run: None,
            draft: String::new(),
            lines: Vec::new(),
            offer: None,
            offers: 0,
            disclosure: None,
            orb: Orb::default(),
            floating: None,
            floats: 0,
            answer: None,
            keys: None,
            is_shortcut_open: false,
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
            texts: 0,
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
        // While you are talking to stoop, the agent does nothing. What you say might stop it.
        let rest = self.paused || self.late || self.is_heard();
        if let Some(run) = &mut self.run
            && run.resting != rest
        {
            run.resting = rest;
            run.handle.rest(rest);
        }
        // Nothing new appears on the screen while an agent looks at it or while you speak.
        if self.floating.is_none() || self.is_locked() || self.is_heard() {
            self.answer = None;
        }
        // The kill switch stops everything, so this too.
        if self.is_down() {
            self.stop_downloads();
        }
        self.settle();
        if let Some(offer) = &self.offer {
            offer.is_seen.store(self.tab == Tab::Control && !self.is_locked() && self.disclosure.is_none(), Ordering::Relaxed);
        }
        if let Some(fetch) = &self.voices.fetch {
            fetch.is_seen.store(self.tab == Tab::Voice && !self.is_locked(), Ordering::Relaxed);
        }
        let (mood, still) = self.face();
        self.orb.show(mood, still);
        if let Some(floating) = &self.floating {
            floating.show(self.look());
        }
        if !self.orb.is_moving() {
            self.last_tick = None;
        }
        let busy = match &self.run {
            Some(run) if run.phase == Phase::Asking => Busy::Asking,
            Some(_) if self.paused => Busy::Paused,
            Some(_) => Busy::Agent,
            // A task that is still waiting for the end of the previous one can also be cancelled with a "stop".
            None if self.foreign || self.pending.is_some() => Busy::Agent,
            None if self.speaking.is_some() => Busy::Speaking,
            None if self.paused => Busy::Paused,
            None => Busy::No,
        };
        if busy != self.busy {
            self.busy = busy;
            self.voice.busy(busy);
        }
        // The agent loads as soon as a task is likely, and not before, because it needs some memory.
        let is_ready = self.run.is_none() && self.pending.is_none() && self.stoopd.is_some() && !self.is_down();
        let is_expecting = is_ready && (self.pressed || self.hands_free || !self.draft.is_empty());
        if is_expecting && !std::mem::replace(&mut self.is_expecting, is_expecting) {
            return Task::batch([task, Task::future(self.worker.warm()).discard()]);
        }
        self.is_expecting = is_expecting;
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
            Message::Calm(calm) => self.orb.set_calm(calm),
            Message::Changed(Ok(status)) => return self.changed(status),
            Message::Changed(Err(why)) => return self.lost(why),
            Message::Voice(event) => return self.heard(event),
            Message::Agent(id, event) if self.run.as_ref().is_some_and(|run| run.id == id) => return self.progressed(event),
            Message::Agent(..) => {}
            Message::Cancelled => {
                self.cancelling = false;
                if let Some(next) = self.pending.take() {
                    return self.launch(next);
                }
            }
            Message::KillDone(took) => {
                self.killing = false;
                eprintln!("Kill switch confirmed after {:.1} ms", took.as_secs_f64() * 1000.0);
            }
            Message::Answered(Ok(())) | Message::Unlockable => {}
            Message::Answered(Err(why)) => self.note = Some(why),
            Message::Spoken(id, problem) if self.speaking.as_ref().is_some_and(|speaking| speaking.id == id) => {
                self.speaking = None;
                if let Some(problem) = problem {
                    self.voices.feedback = Some(Err(problem));
                }
            }
            Message::Spoken(..) => {}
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
            // While someone is controlling the desktop, all of this is locked. Otherwise an agent could grant itself
            // more permissions.
            Message::Access(access) if !self.is_locked() => self.access = access,
            Message::HandsFree(on) if !on || !self.is_locked() => self.hands_free(on),
            Message::Speak(on) if !self.is_locked() => {
                self.settings.speak_results = on;
                self.settings.save();
            }
            Message::Turbo(on) if !self.is_locked() => match if on { Ok(()) } else { self.providers.leave_gemini() } {
                Ok(()) => self.turbo(on),
                Err(why) => self.note = Some(why),
            },
            Message::Provider(provider) if !self.is_locked() => self.providers.choose(provider),
            Message::Field(field, typed) if !self.is_locked() => self.providers.edit(field, typed),
            Message::Clear(field) if !self.is_locked() => self.providers.clear(field),
            // Turbo is Gemini. Otherwise it would silently win over the provider you just chose.
            Message::Save if !self.is_locked() => {
                if self.providers.save() {
                    self.turbo(self.providers.chosen == Provider::Gemini);
                }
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
            Message::Engine(engine) if !self.is_locked() => {
                self.settings.speech_engine = engine;
                self.voice_changed();
            }
            Message::SpokenLanguage(language) if !self.is_locked() => {
                self.settings.speech_language = language;
                self.voice_changed();
            }
            Message::Choose(voice) if !self.is_locked() => {
                self.settings.choose(voice);
                self.voice_changed();
            }
            // Silence is always allowed.
            Message::Preview(None) if self.sample().is_some() => self.hush(),
            Message::Preview(Some(sample)) if !self.is_locked() => return self.preview(sample),
            Message::Fetch(Some(voice)) if !self.is_locked() && self.voices.fetch.is_none() && self.management.work.is_none() => {
                return self.fetch(voice);
            }
            Message::Fetch(None) if !self.is_locked() => {
                self.voices.cancel();
                self.voices.is_stale = true;
            }
            Message::Remove(voice) if !self.is_locked() && self.management.work.is_none() && self.voices.fetch.is_none() => {
                self.hush();
                self.voices.remove(voice);
                self.can_speak = self.voices.speaker.can_speak(&self.settings);
            }
            Message::Management(open) if !self.is_locked() => {
                self.management.open = open;
                self.voices.is_stale = true;
                self.voices.feedback = None;
            }
            Message::Manage(item, action) if self.can_manage() => return self.manage(item, action),
            Message::StopManaging if !self.is_locked() => self.stop_managing(),
            Message::Managed(id, result) => {
                if let Some(work) = self.management.work.as_mut().filter(|w| w.id == id) {
                    work.ended = Some(result);
                }
            }
            Message::CheckUpdates if !self.is_locked() && !self.checking => {
                self.checking = true;
                self.release = None;
                return Task::perform(
                    async { spawn_blocking(update::check).await.unwrap_or_else(|e| Err(e.to_string())) },
                    Message::Checked,
                );
            }
            Message::Checked(result) if self.checking => self.checked = Some(result),
            Message::CopyRelease if !self.is_locked() => {
                if let Some(Ok(Some(release))) = &self.release {
                    return iced::clipboard::write(release.html_url.clone());
                }
            }
            Message::Draft(draft) if !self.is_locked() => self.draft = draft,
            // Without a daemon, the text stays in the field.
            Message::Submit if !self.is_locked() && self.stoopd.is_some() => {
                let task = self.draft.trim().to_owned();
                if !task.is_empty() {
                    self.draft.clear();
                    return self.begin(task);
                }
            }
            Message::Management(_)
            | Message::Manage(..)
            | Message::StopManaging
            | Message::CheckUpdates
            | Message::Checked(_)
            | Message::CopyRelease
            | Message::Access(_)
            | Message::HandsFree(_)
            | Message::Speak(_)
            | Message::Turbo(_)
            | Message::Language(_)
            | Message::Backend(_)
            | Message::Draft(_)
            | Message::Submit
            | Message::Provider(_)
            | Message::Field(..)
            | Message::Clear(_)
            | Message::Save
            | Message::Engine(_)
            | Message::SpokenLanguage(_)
            | Message::Choose(_)
            | Message::Preview(_)
            | Message::Fetch(_)
            | Message::Remove(_) => {}
            // Looking is always allowed. A key that was typed and not saved does not stay behind.
            Message::Tab(tab) if tab != self.tab => {
                self.tab = tab;
                self.providers.reload(self.turbo);
                // You may have installed something by hand.
                self.voices.is_stale = true;
                self.voices.feedback = None;
            }
            Message::Tab(_) => {}
            Message::Consent(yes) => {
                // Not while another agent acts: it could press the button by itself.
                if self.is_locked() {
                    return Task::none();
                }
                let Some(Disclosure { task, to }) = self.disclosure.take() else { return Task::none() };
                if yes {
                    return self.start(task, Some(to));
                }
                self.note = Some("Nothing was sent, and the task did not start.".into());
            }
            Message::Download(yes) if !self.is_locked() && self.management.work.is_none() => return self.download(yes),
            Message::Download(_) => {}
            Message::Progress(id, done) if !self.is_locked() => {
                if let Some(offer) = self.offer.as_mut().filter(|offer| offer.id == id) {
                    offer.done = Some(done);
                }
            }
            Message::Downloaded(id, result) => {
                if let Some(offer) = self.offer.as_mut().filter(|offer| offer.id == id) {
                    offer.ended = Some(result);
                }
            }
            Message::Fetching(id, done) if !self.is_locked() => self.voices.progress(id, done),
            Message::Progress(..) | Message::Fetching(..) => {}
            Message::Fetched(id, result) => self.voices.end(id, result),
            Message::Found(program) => self.voices.found = program,
            Message::Marker(on) => {
                self.settings.marker_hidden = !on;
                self.settings.save();
            }
            Message::Float(on) => {
                self.settings.orb_hidden = !on;
                self.settings.save();
                if !on {
                    // The process ends with its handle.
                    self.floating = None;
                    self.release();
                    self.note = Some(match &self.keys {
                        Some(keys) => format!("The orb is hidden. {keys} brings it back."),
                        None => "The orb is hidden. The switch below brings it back.".into(),
                    });
                    return Task::none();
                }
                self.note = None;
                let floating = if self.floating.is_none() { self.float() } else { Task::none() };
                // Whoever declined the keys gets asked again, and only then.
                let shortcut = if self.is_shortcut_open { Task::none() } else { self.listen() };
                return Task::batch([floating, shortcut]);
            }
            Message::Floating(id, event) if self.floating.is_some() && self.floats == id => return self.touched(event),
            Message::Floating(..) => {}
            Message::Shortcut(shortcut::Event::Pressed) => return self.react(Message::Float(self.floating.is_none())),
            Message::Shortcut(shortcut::Event::Ready(keys)) => {
                self.keys = Some(keys).filter(|keys| !keys.is_empty());
                if std::mem::take(&mut self.settings.no_shortcut) {
                    self.settings.save();
                }
            }
            Message::Shortcut(shortcut::Event::Declined) => {
                self.is_shortcut_open = false;
                self.settings.no_shortcut = true;
                self.settings.save();
            }
            Message::Shortcut(shortcut::Event::Failed(why)) => {
                self.is_shortcut_open = false;
                eprintln!("No shortcut for the orb. It needs `stoop-ui install` and GNOME 48 or newer: {why}");
            }
            Message::Drag => return window::latest().and_then(window::drag),
            Message::Minimize => return window::latest().and_then(|id| window::minimize(id, true)),
            Message::Close => {
                self.hush();
                // After that the agent ends too, because the end of this process closes its input.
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
        // After your own run, the session stays open for a moment, that is not a foreign one.
        self.foreign = active && (self.foreign || !was_active && self.run.is_none() && !self.cancelling);
        // stoop cannot make a foreign agent rest, so it does not claim to.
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
        // `close` may block briefly, another thread waits on it.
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

    /// Controls through which a running agent could change its permissions are locked during that time.
    pub fn is_locked(&self) -> bool {
        self.run.is_some() || self.foreign || self.pending.is_some() || self.cancelling || self.is_down()
    }

    /// Kill switch. First the message goes to the daemon, everything else is cleanup. What runs in here also stops
    /// without a daemon.
    fn kill(&mut self) -> Task<Message> {
        let killed = self.stoopd.as_ref().map(Stoopd::kill);
        self.stop_downloads();
        self.stop_everything();
        let Some(killed) = killed else {
            self.note = Some("stoopd is not running, so nothing can act on the desktop.".into());
            return Task::none();
        };
        self.killing = true;
        self.note = None;
        Task::batch([Task::perform(killed, Message::KillDone), self.hold()])
    }

    /// What is already there stays for next time.
    fn stop_downloads(&mut self) {
        self.voices.cancel();
        self.stop_managing();
        self.offer = None;
    }

    fn stop_everything(&mut self) {
        if let Some(run) = self.run.take() {
            run.handle.kill();
            self.remember(run.task, "Stopped by the kill switch.");
            self.line(Kind::Stopped, "By the kill switch");
        }
        (self.pending, self.answer, self.disclosure) = (None, None, None);
        self.voice.off();
        self.hush();
        (self.hands_free, self.pressed, self.recording, self.paused) = (false, false, false, false);
        (self.hearing, self.late, self.decoding) = (false, false, false);
    }

    /// Discards what is being said right now. After a cancel, it must not become a new task.
    fn forget(&mut self) {
        self.voice.forget();
        (self.hearing, self.late, self.decoding, self.paused) = (false, false, false, false);
    }

    /// Whether there is anything to stop.
    fn is_busy(&self) -> bool {
        self.run.is_some() || self.foreign || self.pending.is_some() || self.speaking.is_some()
    }

    /// Whether you are talking to stoop right now or it is still understanding what was said.
    fn is_heard(&self) -> bool {
        self.pressed || self.recording || self.decoding || self.hearing
    }

    // Agent

    fn begin(&mut self, task: String) -> Task<Message> {
        let line = task.clone();
        let started = self.start(task, None);
        if self.run.is_some() || self.pending.is_some() {
            self.line(Kind::Task, &line);
        }
        started
    }

    fn start(&mut self, task: String, consent: Option<Recipient>) -> Task<Message> {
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
        self.runs += 1;
        let id = self.runs;
        let (access, turbo, is_in_front) = (self.access, self.turbo, self.focused);
        let marker =
            self.floating.is_some() && marker::is_wanted(self.settings.marker_hidden, settings::secret("STOOP_TARGET_MARKER").as_deref());
        let (agent, events) = self.worker.prepare(Job { task, access, previous, turbo, consent, marker, is_in_front });
        let events = Task::run(events, move |event| Message::Agent(id, event));
        let next = Next { id, agent };
        if self.cancelling {
            // The agent loads in the meantime. It gets its task when the daemon has closed the old session.
            self.pending = Some(next);
            return Task::batch([cancel, events]);
        }
        Task::batch([self.launch(next), events])
    }

    fn launch(&mut self, Next { id, agent }: Next) -> Task<Message> {
        if self.is_down() || self.stoopd.is_none() {
            return Task::none();
        }
        // Otherwise the old notification would be in the agent's screenshot.
        self.notify("", "");
        let task = agent.job.task.clone();
        self.run = Some(Run { id, task, phase: Phase::Thinking, resting: false, is_acting: false, handle: agent.begin() });
        Task::none()
    }

    /// The agent begins to work on the desktop. Then GNOME gives focus to the window below. That is where the agent
    /// wants to type.
    fn step_aside(&mut self) -> Task<Message> {
        if !self.focused {
            return Task::none();
        }
        self.hidden = true;
        window::latest().and_then(|id| window::minimize(id, true))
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

    /// Stops what is running right now: your own agent, a foreign one, or speech output.
    fn cancel(&mut self) -> Task<Message> {
        self.hush();
        (self.pending, self.answer, self.disclosure) = (None, None, None);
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
        // The daemon releases all keys immediately and accepts nothing more from this run.
        Task::perform(stoopd.call("safety.cancel", json!({})), |_| Message::Cancelled)
    }

    fn progressed(&mut self, event: agent::Event) -> Task<Message> {
        match event {
            agent::Event::Phase { phase } => {
                let Some(run) = &mut self.run else { return Task::none() };
                if run.phase != phase {
                    run.phase = phase;
                    self.note = None;
                }
                if !std::mem::replace(&mut run.is_acting, true) {
                    return self.step_aside();
                }
            }
            agent::Event::Target(target) => match (&self.floating, &self.run) {
                (Some(floating), _) => floating.mark(Target { pulse: !self.orb.calm, ..target }),
                // The orb was hidden in the meantime, so nothing is visible.
                (None, Some(run)) => run.handle.unmarked(target.id),
                (None, None) => {}
            },
            agent::Event::Consent(to) => {
                let Some(run) = &self.run else { return Task::none() };
                // A window cannot come to the front by itself under Wayland. A click on the notification does it.
                let task = run.task.clone();
                if !self.focused {
                    self.notify("stoop needs your answer", &format!("May {} get screenshots of your screen?", to.host));
                }
                self.tab = Tab::Control;
                self.disclosure = Some(Disclosure { task, to });
            }
            agent::Event::End { result: Outcome::Error, .. } if self.disclosure.is_some() => self.run = None,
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
                    if matches!(result, Outcome::Done | Outcome::Stopped) && !text.trim().is_empty() {
                        self.answer = Some(Answer { id: run.id, text: text.split_whitespace().collect::<Vec<_>>().join(" ") });
                    }
                    // A window cannot un-minimize itself under Wayland. A click on the notification does it.
                    if self.hidden {
                        self.notify(&run.task, &text);
                    }
                    self.remember(run.task, &text);
                }
                // A voice that arrived during the run already reads its result.
                self.settle();
                if result != Outcome::Killed {
                    self.line(if result == Outcome::Error { Kind::Failure } else { Kind::Answer }, &text);
                }
                if self.settings.speak_results && self.can_speak && matches!(result, Outcome::Done | Outcome::Stopped) {
                    let plan = self.voices.speaker.plan(&self.settings, &text);
                    return self.speak(text, plan, None);
                }
            }
        }
        Task::none()
    }

    /// Shows a GNOME notification or removes it again with an empty text.
    fn notify(&mut self, title: &str, text: &str) {
        if self.notified == text.is_empty()
            && let Some(stoopd) = &self.stoopd
        {
            self.notified = !text.is_empty();
            drop(stoopd.call("desktop.notify", json!({ "title": title, "text": text })));
        }
    }

    /// Only words, and only of this one task. No screenshot and nothing from before it.
    fn remember(&mut self, task: String, outcome: &str) {
        self.previous = Some((clip(&task, REMEMBERED), clip(outcome, REMEMBERED), Instant::now()));
    }

    fn line(&mut self, kind: Kind, text: &str) {
        self.lines.push(Line { kind, text: text.split_whitespace().collect::<Vec<_>>().join(" ") });
        let excess = self.lines.len().saturating_sub(LINES);
        self.lines.drain(..excess);
    }

    // Voice

    /// Whether voice is ready. Otherwise the download prompt appears.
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
        if self.offer.is_none() {
            self.offers += 1;
            self.offer =
                Some(Offer { id: self.offers, models: missing, done: None, go_on: Arc::default(), is_seen: Arc::default(), ended: None });
        }
        false
    }

    fn press(&mut self) -> Task<Message> {
        self.answer = None;
        if self.pressed || self.is_down() || self.stoopd.is_none() || !self.is_voice_ready() {
            return Task::none();
        }
        self.note = None;
        self.decoding = false;
        self.pressed = true;
        // "Listening" only appears when there is actual sound. Nobody hears what is said before.
        self.recording = self.voice.talk(true);
        self.hush();
        // Your own agent rests until it is clear what you want. stoop can only stop a foreign one.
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

    fn turbo(&mut self, on: bool) {
        (self.turbo, self.settings.turbo) = (on, Some(on));
        self.settings.save();
    }

    fn selected(&mut self) {
        self.voice.select(self.backend.clone(), self.settings.language);
        self.settings.save();
    }

    fn speak(&mut self, text: String, plan: Plan, sample: Option<Sample>) -> Task<Message> {
        self.hush();
        self.texts += 1;
        let (id, speech) = (self.texts, Speech::default());
        let said = self.voices.speaker.clone().say(speech.clone(), text, plan);
        let (said, task) = Task::perform(said, move |problem| Message::Spoken(id, problem)).abortable();
        self.speaking = Some(Speaking { id, speech, task, sample });
        said
    }

    fn hush(&mut self) {
        if let Some(speaking) = self.speaking.take() {
            // The processes end here and now. The task only follows as soon as someone polls it, on `Close` never.
            speaking.speech.hush();
            speaking.task.abort();
        }
    }

    /// The preview that is playing
    pub fn sample(&self) -> Option<Sample> {
        self.speaking.as_ref()?.sample
    }

    fn preview(&mut self, sample: Sample) -> Task<Message> {
        self.voices.feedback = None;
        let voice = if let Sample::Voice(voice) = sample { Some(voice) } else { None };
        if let Some(voice) = voice
            && self.voices.missing(voice) > 0
        {
            self.voices.feedback = Some(Err(format!("{} is not on this computer yet. Download the voice first.", voice.name)));
            return Task::none();
        }
        self.speak(sample.text(), Plan { language: sample.language(), voice }, Some(sample))
    }

    fn voice_changed(&mut self) {
        self.voices.feedback = None;
        self.can_speak = self.voices.speaker.can_speak(&self.settings);
        self.settings.save();
    }

    /// New voices only appear when no agent looks at the screen.
    fn settle(&mut self) {
        if self.is_locked() {
            return;
        }
        if let Some(result) = self.checked.take() {
            self.release = Some(result);
            self.checking = false;
        }
        // The orb can offer a model while management is already downloading it.
        if let Some(offer) = &mut self.offer
            && offer.ended.is_none()
        {
            if offer.done.is_none() {
                offer.models.retain(|model| !model.exists());
                if offer.models.is_empty() {
                    self.offer = None;
                }
            } else if offer.models.iter().all(|model| model.exists()) {
                // The last file can appear before the completion message.
                offer.ended = Some(Ok(()));
            }
        }
        if let Some(mut offer) = self.offer.take_if(|offer| offer.ended.is_some())
            && let Some(result) = offer.ended.take()
        {
            if result.is_ok() {
                self.voice.reload();
                self.voice.prepare();
            }
            self.note = result.err();
            self.voices.is_stale = true;
        }
        if let Some(mut work) = self.management.work.take_if(|work| work.ended.is_some())
            && let Some(result) = work.ended.take()
        {
            self.voices.feedback = Some(match result {
                Err(why) => Err(why),
                Ok(entry) => {
                    let state = entry.state;
                    let linked = entry.linked();
                    if state == crate::models::State::Verified
                        && matches!(work.item, Item::Speech(_))
                        && matches!(work.action, ModelAction::Download | ModelAction::Repair)
                    {
                        self.voice.reload();
                    }
                    if let Some(old) = self.management.entries.iter_mut().find(|e| e.item == work.item) {
                        *old = entry;
                    }
                    let name = work.item.name();
                    match state {
                        crate::models::State::Verified if work.item == Item::Runtime => Ok("Piper executable verified.".into()),
                        crate::models::State::Verified => Ok(format!("{name} verified.")),
                        crate::models::State::NotInstalled if work.action == ModelAction::Remove => Ok(format!("{name} removed.")),
                        _ if linked => Err(format!("{name} could not be verified. Check the linked file.")),
                        _ => Err(format!("{name} could not be verified. Check the files or use Repair.")),
                    }
                }
            });
            self.voices.is_stale = true;
        }
        if self.voices.settle() {
            self.can_speak = self.voices.speaker.can_speak(&self.settings);
            if self.management.open {
                self.management.refresh(&self.voices.speaker.piper);
            }
        }
    }

    pub fn can_manage(&self) -> bool {
        !self.is_locked()
            && self.management.work.is_none()
            && self.voices.fetch.is_none()
            && self.offer.as_ref().is_none_or(|o| o.done.is_none())
    }

    fn manage(&mut self, item: Item, action: ModelAction) -> Task<Message> {
        if item == Item::Runtime && !piper::IS_AVAILABLE && matches!(action, ModelAction::Download | ModelAction::Repair) {
            self.voices.feedback = Some(Err("There is no Piper download for this processor.".into()));
            return Task::none();
        }
        let Some(job) = self.management.begin(item, action, &self.voices.speaker.piper) else { return Task::none() };
        let id = self.management.work.as_ref().unwrap().id;
        self.voices.feedback = None;
        if action != ModelAction::Verify {
            self.hush();
            if let Item::Speech(model) = item {
                self.offer = None;
                if self.hands_free && (model == &VAD || self.backend.as_ref().is_some_and(|b| b.id == model.id)) {
                    self.hands_free(false);
                }
            }
        }
        Task::perform(async move { spawn_blocking(job).await.unwrap_or_else(|e| Err(e.to_string())) }, move |result| {
            Message::Managed(id, result)
        })
    }

    fn stop_managing(&mut self) {
        if self.management.work.take_if(|work| work.ended.is_none()).is_some() {
            self.voices.is_stale = true;
            self.voices.feedback = Some(Ok("Stopped.".into()));
        }
    }

    /// Only starts with a click on the button that says how much it is.
    fn fetch(&mut self, voice: &'static piper::Voice) -> Task<Message> {
        if !self.voices.has_program && !piper::IS_AVAILABLE {
            self.voices.feedback = Some(Err("There is no Piper to download for this processor. Install piper-tts yourself.".into()));
            return Task::none();
        }
        // Whoever gets a voice wants to hear it, unless another one is already doing the work.
        if self.voices.missing(self.settings.voice(voice.language)) > 0 {
            self.settings.choose(voice);
            self.settings.save();
        }
        let parts = self.voices.begin(voice);
        self.receive(parts)
    }

    /// Gets these parts for the download that has just begun.
    fn receive(&self, parts: Vec<Part>) -> Task<Message> {
        let Some(fetch) = &self.voices.fetch else { return Task::none() };
        let (id, is_seen) = (fetch.id, fetch.is_seen.clone());
        let progress = move |done| is_seen.load(Ordering::Relaxed).then_some(Message::Fetching(id, done));
        fetch_all(parts, fetch.go_on.clone(), progress, move |result| Message::Fetched(id, result))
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
                // If the key was pressed again in the meantime, only `Live` reports that the microphone hears
                // something.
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
                // Whoever relies on a spoken "stop" should not be left with an agent that no longer hears it.
                let task = if self.hands_free { self.cancel() } else { Task::none() };
                // Maybe the misunderstood part was a "stop". And an agent you pause does not start running again
                // because of that.
                self.paused = (self.paused || self.is_heard()) && self.run.is_some();
                (self.hands_free, self.pressed, self.recording) = (false, false, false);
                (self.hearing, self.late, self.decoding) = (false, false, false);
                self.note = Some(if self.paused { format!("{}. The agent is paused.", why.trim_end_matches('.')) } else { why });
                return task;
            }
            // From here on, what was said is understood. Kill and Unlock only work by hand.
            Event::Interrupt(_) | Event::Heard(_) if self.is_down() => {}
            Event::Interrupt(text) => {
                (self.decoding, self.hearing) = (false, false);
                let runs = self.is_busy();
                // Nothing runs, so this is no misheard "stop".
                if !runs && words::is_shortcut(&text) {
                    return self.begin(text);
                }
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
            self.voices.is_stale = true;
            self.offer = None;
            return Task::none();
        }
        if offer.done.is_some() {
            return Task::none();
        }
        offer.done = Some(0);
        offer.go_on.store(true, Ordering::Relaxed);
        let (id, parts) = (offer.id, offer.models.iter().map(|model| model.part()).collect());
        let is_seen = offer.is_seen.clone();
        let progress = move |done| is_seen.load(Ordering::Relaxed).then_some(Message::Progress(id, done));
        fetch_all(parts, offer.go_on.clone(), progress, move |result| Message::Downloaded(id, result))
    }

    // Floating orb

    pub fn is_floating(&self) -> bool {
        self.floating.is_some()
    }

    fn float(&mut self) -> Task<Message> {
        self.floats += 1;
        let id = self.floats;
        let (handle, events) = floating::start(self.settings.orb_at, self.look());
        self.floating = Some(handle);
        Task::run(events, move |event| Message::Floating(id, event))
    }

    fn listen(&mut self) -> Task<Message> {
        self.is_shortcut_open = true;
        Task::run(shortcut::listen(), Message::Shortcut)
    }

    /// Holding the floating orb means speaking, as in the window. A tap stops what is running, because the stop button
    /// may be out of sight. If the agent hits the orb by accident, it only stops itself.
    fn touched(&mut self, event: floating::Event) -> Task<Message> {
        use floating::Event;
        match event {
            Event::Stop if self.is_down() => {}
            Event::Stop => {
                self.release();
                self.forget();
                self.recording = false;
                self.note = Some("Stopped.".into());
                return self.cancel();
            }
            Event::Tap if self.is_down() => self.note = Some("The kill switch is active. Unlock it in the stoop window.".into()),
            Event::Tap if self.is_busy() => {
                self.forget();
                let task = self.cancel();
                self.note = Some("Stopped by a tap on the orb.".into());
                return task;
            }
            Event::Tap | Event::Dismiss if self.answer.is_some() => self.answer = None,
            Event::Dismiss => {}
            Event::Tap => self.note = Some("Hold the orb while you speak.".into()),
            Event::Hold => return self.press(),
            Event::Release => self.release(),
            Event::Drag => {
                self.release();
                self.voice.forget();
                (self.recording, self.decoding) = (false, false);
            }
            Event::Unmarked(id) => {
                if let Some(run) = &self.run {
                    run.handle.unmarked(id);
                }
            }
            Event::Moved(x, y) => {
                self.settings.orb_at = Some((x, y));
                self.settings.save();
            }
            Event::Gone(why) => {
                self.floating = None;
                self.release();
                self.note = Some(why);
            }
        }
        Task::none()
    }

    /// What the floating orb shows. During a run it covers as little as possible, the agent wants to see the screen.
    fn look(&self) -> Look {
        let (mood, still) = self.face();
        let text = match &self.note {
            _ if mood == Mood::Listening => "Listening".into(),
            Some(note) => note.clone(),
            None if self.disclosure.is_some() => "Your answer is needed first. Open the stoop window.".into(),
            None if self.offer.is_some() => "Speech recognition is not set up yet. Open the stoop window.".into(),
            None => String::new(),
        };
        Look { mood, still: still || self.orb.calm, level: self.orb.loudness(), text, answer: self.answer.clone() }
    }

    // Display

    /// Mood for the orbs and whether they stand still. While an agent works, they do: stoopd waits with every
    /// screenshot until nothing moves on the screen, and a new picture would look like the reaction to a click.
    fn face(&self) -> (Mood, bool) {
        let works = self.run.is_some() || self.foreign;
        match self.mood() {
            Mood::Listening => (Mood::Listening, false),
            Mood::Thinking if works => (Mood::Acting, true),
            mood => (mood, works),
        }
    }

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
            Mood::Idle if self.disclosure.is_some() => "Your answer is needed before the task starts".into(),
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
    /// Ends immediately and without cleanup. If a thread is still computing on the graphics card during an orderly
    /// exit, the driver frees its data, and the program crashes. Waiting for it takes seconds on the first start.
    safe fn _exit(status: std::ffi::c_int) -> !;
}

/// Downloads one part after the other. As soon as `go_on` is off, it stops and no longer reports an end.
fn fetch_all(
    parts: Vec<Part>,
    go_on: Arc<AtomicBool>,
    progress: impl Fn(u64) -> Option<Message> + Send + 'static,
    end: impl FnOnce(Result<(), String>) -> Message + Send + 'static,
) -> Task<Message> {
    Task::stream(iced::stream::channel(8, async move |mut out: Sender<Message>| {
        let (mut shown_in, wanted) = (out.clone(), go_on.clone());
        let work = move || {
            let mut before = 0;
            for part in parts {
                let mut shown = 0;
                part.download(&go_on, |done| {
                    // One step per megabyte is enough for the bar.
                    if done >= shown + 1_000_000 {
                        shown = done;
                        if let Some(message) = progress(before + done) {
                            let _ = shown_in.try_send(message);
                        }
                    }
                })?;
                before += part.bytes;
            }
            Ok(())
        };
        let result = spawn_blocking(work).await.unwrap_or_else(|e| Err(e.to_string()));
        if wanted.load(Ordering::Relaxed) {
            let _ = out.send(end(result)).await;
        }
    }))
}

/// The last owner waits for the daemon during cleanup, which should not stall the UI.
fn spawn_or_drop(stoopd: Arc<Stoopd>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().spawn(move || drop(stoopd))
}

/// What was heard for a note: without punctuation at the end, and for long sentences only the end, which contains
/// the "stop".
pub fn short(text: &str) -> String {
    let text = text.trim_end_matches(['.', '!', '?']);
    let excess = text.chars().count().saturating_sub(40);
    if excess == 0 { text.into() } else { ['…'].into_iter().chain(text.chars().skip(excess)).collect() }
}

/// The beginning of a long text, up to a whole word
fn clip(text: &str, most: usize) -> String {
    let Some((end, _)) = text.char_indices().nth(most) else { return text.into() };
    let end = text[..end].rfind(char::is_whitespace).filter(|&at| at > 0).unwrap_or(end);
    format!("{}…", text[..end].trim_end())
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
pub mod tests {
    use std::{
        io::{BufRead, BufReader, Lines},
        os::unix::net::UnixStream,
    };

    use iced_test::runtime::{Action, task::into_stream};
    use serde_json::Value;

    use super::*;
    use crate::{
        env::tests::Folder,
        models::tests::{Server, archive},
        voice::{
            piper::VOICES,
            speak::{
                self,
                tests::{ENDLESS, PIPER, PLAYER, Stage},
            },
        },
    };

    /// The other side of the socket. Nobody starts tasks here, because nobody runs the `Task`s.
    pub struct Daemon(Lines<BufReader<UnixStream>>);

    impl Daemon {
        fn method(&mut self) -> String {
            serde_json::from_str::<Value>(&self.0.next().unwrap().unwrap()).unwrap()["method"].as_str().unwrap().into()
        }

        fn is_silent(&mut self) -> bool {
            self.0.next().is_none_or(|line| line.is_err())
        }
    }

    /// An app whose keys are in a file of its own
    pub fn app_with(keys: &str) -> (App, Daemon, Folder) {
        let folder = Folder::create();
        std::fs::create_dir(folder.0.join("stoop")).unwrap();
        std::fs::write(folder.file(), keys).unwrap();
        let (mut app, daemon) = app();
        app.providers = Providers::new(folder.file());
        app.turbo = app.providers.configured == Provider::Gemini;
        let _ = app.update(Message::Tab(Tab::Providers));
        (app, daemon, folder)
    }

    pub fn app() -> (App, Daemon) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        theirs.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let mut app = App::new(settings::Settings::default(), Vec::new(), Providers::new(settings::env_file())).0;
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

    pub fn start(app: &mut App, task: &str) {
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
        // The message is already written, even though no `Task` has run yet.
        assert_eq!(daemon.method(), "safety.kill");
        assert!(app.run.is_none() && !app.hands_free && app.mood() == Mood::Locked);
        state(&mut app, &mut daemon, "killed");
        let _ = app.update(Message::KillDone(Duration::ZERO));
        say(&mut app, "öffne bitte Firefox");
        start(&mut app, "Open Firefox");
        assert!(app.run.is_none() && app.mood() == Mood::Locked);
        // A second click on the same spot does not unlock right away.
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
        // What the old agent reports is no longer valid.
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
        // In the middle of speaking: that could have been a "stop".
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
    fn the_agent_loads_when_a_task_is_likely() {
        let (mut app, mut daemon) = app();
        assert!(!app.is_expecting);
        for text in ["O", "Op", ""] {
            let _ = app.update(Message::Draft(text.into()));
            assert_eq!(app.is_expecting, !text.is_empty());
        }
        app.hands_free = true;
        voice(&mut app, voice::Event::Level(0.1));
        assert!(app.is_expecting);
        // During a run it is there anyway. After it, the next task is likely again, even if the process ended.
        start(&mut app, "Open the calculator");
        assert!(!app.is_expecting);
        let _ = app.update(Message::Agent(1, agent::Event::End { result: Outcome::Error, text: "no key".into() }));
        assert!(app.is_expecting);
        let _ = app.update(Message::Kill);
        assert_eq!(daemon.method(), "safety.kill");
        assert!(!app.is_expecting);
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
    fn an_agent_that_is_still_loading_never_outlives_its_task() {
        type End = fn(&mut App);
        let ends: [(&str, End); 5] = [
            ("kill", |app| drop(app.update(Message::Kill))),
            ("killed elsewhere", |app| drop(app.update(Message::Changed(Ok(Status { state: "killed".into(), killed_by: None }))))),
            ("cancel", |app| drop(app.update(Message::Cancel))),
            ("connection lost", |app| drop(app.update(Message::Changed(Err("gone".into()))))),
            ("another task", |app| say(app, "open the editor")),
        ];
        for (name, end) in ends {
            let (mut app, _daemon) = app();
            start(&mut app, "Open the calculator");
            say(&mut app, "open Firefox");
            let waiting = app.pending.as_ref().unwrap().id;
            // Until the daemon is ready, the rights of the task cannot change anymore.
            let _ = app.update(Message::Access(Access::Full));
            let _ = app.update(Message::Turbo(true));
            let job = &app.pending.as_ref().unwrap().agent.job;
            assert!(app.access == Access::Safe && job.access == Access::Safe && !app.turbo && !job.turbo);
            end(&mut app);
            assert!(app.pending.as_ref().is_none_or(|next| next.id > waiting), "{name}");
            let _ = app.update(Message::Cancelled);
            assert!(app.run.as_ref().is_none_or(|run| run.id > waiting && run.task == "open the editor"), "{name}");
            assert_eq!(app.run.is_some(), name == "another task");
        }
    }

    #[test]
    fn a_single_word_that_is_a_shortcut_runs_only_when_nothing_else_does() {
        let (mut app, mut daemon) = app();
        voice(&mut app, voice::Event::Interrupt("Runter.".into()));
        assert_eq!(app.run.as_ref().unwrap().task, "Runter.");
        voice(&mut app, voice::Event::Interrupt("Runter.".into()));
        assert!(app.run.is_none() && daemon.method() == "safety.cancel");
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
        // "Stoop …", and then nothing usable follows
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
        // A new task replaces the resting one and does not rest itself.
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
        // An agent in the terminal starts: it does not rest.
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

    /// The process of the orb does not start here, because nobody runs the `Task`s.
    fn touch(app: &mut App, event: floating::Event) {
        let _ = app.update(Message::Floating(app.floats, event));
    }

    #[test]
    fn a_tap_on_the_orb_stops_the_run_and_holding_it_does_not() {
        use floating::Event;
        let (mut app, mut daemon) = app();
        let _ = app.float();
        touch(&mut app, Event::Tap);
        assert!(app.note.as_ref().unwrap().contains("Hold") && daemon.is_silent());
        start(&mut app, "Open the calculator");
        // Without a speech model, holding it has no effect, but it must not stop anything either.
        touch(&mut app, Event::Hold);
        touch(&mut app, Event::Release);
        touch(&mut app, Event::Moved(5, 6));
        assert!(app.run.is_some() && app.settings.orb_at == Some((5, 6)));
        touch(&mut app, Event::Tap);
        assert_eq!(daemon.method(), "safety.cancel");
        assert!(app.run.is_none());
    }

    #[test]
    fn the_stop_button_cancels_the_run_and_discards_speech() {
        let (mut app, mut daemon) = app();
        let _ = app.float();
        start(&mut app, "Open the calculator");
        app.hearing = true;
        touch(&mut app, floating::Event::Stop);
        assert_eq!(daemon.method(), "safety.cancel");
        assert!(!app.is_heard() && !app.is_busy());
    }

    fn end(app: &mut App, result: Outcome, text: &str) {
        let _ = app.update(Message::Agent(app.runs, agent::Event::End { result, text: text.into() }));
    }

    fn shown(app: &App) -> Option<String> {
        app.look().answer.map(|answer| answer.text)
    }

    /// An app whose last run has just given an answer
    fn answered() -> (App, Daemon) {
        let (mut app, daemon) = app();
        let _ = app.float();
        start(&mut app, "How much memory is free?");
        end(&mut app, Outcome::Done, " 6.4 GiB\n of  16 GiB free ");
        assert_eq!(shown(&app).as_deref(), Some("6.4 GiB of 16 GiB free"));
        (app, daemon)
    }

    #[test]
    fn an_answer_appears_only_after_the_run() {
        let (mut app, mut daemon) = app();
        let _ = app.float();
        start(&mut app, "How much memory is free?");
        for phase in [Phase::Looking, Phase::Thinking, Phase::Waiting, Phase::Acting, Phase::Asking, Phase::Paused] {
            let _ = app.update(Message::Agent(1, agent::Event::Phase { phase }));
            let _ = app.update(Message::Agent(1, agent::Event::Step { text: "I look".into(), actions: Vec::new() }));
            assert_eq!(shown(&app), None, "{phase:?}");
        }
        state(&mut app, &mut daemon, "active");
        end(&mut app, Outcome::Done, "6.4 GiB free");
        let first = app.look().answer.unwrap();
        assert!(app.run.is_none() && !app.look().still && first.text == "6.4 GiB free");
        // The end of the own session does not hide it, and neither does time.
        state(&mut app, &mut daemon, "idle");
        let _ = app.update(Message::Tick(Instant::now() + Duration::from_secs(3600)));
        assert_eq!(app.look().answer, Some(first.clone()));
        // The same words from the next run are a new answer.
        start(&mut app, "And now?");
        assert_eq!(shown(&app), None);
        end(&mut app, Outcome::Stopped, "6.4 GiB free");
        assert!(app.look().answer.is_some_and(|answer| answer.id > first.id && answer.text == first.text));
    }

    #[test]
    fn only_a_result_becomes_an_answer() {
        for (result, text) in
            [(Outcome::Error, "no key"), (Outcome::Killed, "x"), (Outcome::Cancelled, "Cancelled."), (Outcome::Done, " \n")]
        {
            let (mut app, _daemon) = app();
            let _ = app.float();
            start(&mut app, "Open the calculator");
            end(&mut app, result, text);
            assert_eq!(shown(&app), None, "{result:?}");
        }
        // Without the orb nothing waits to be shown when it comes back.
        let (mut app, _daemon) = app();
        start(&mut app, "Open the calculator");
        end(&mut app, Outcome::Done, "ok");
        let _ = app.float();
        assert_eq!(shown(&app), None);
    }

    #[test]
    fn an_answer_goes_when_you_dismiss_it_or_want_something_new() {
        type Act = fn(&mut App);
        let acts: [(&str, Act); 14] = [
            ("click on it", |app| touch(app, floating::Event::Dismiss)),
            ("tap", |app| touch(app, floating::Event::Tap)),
            ("stop button", |app| touch(app, floating::Event::Stop)),
            // There is no speech model here, so nothing listens. It counts anyway.
            ("hold the orb", |app| touch(app, floating::Event::Hold)),
            ("hold Space", |app| drop(app.update(Message::Talk(true)))),
            ("name", |app| voice(app, voice::Event::Hearing(true))),
            ("spoken stop", |app| voice(app, voice::Event::Interrupt("Stop".into()))),
            ("spoken task", |app| say(app, "open Firefox")),
            ("typed task", |app| start(app, "open Firefox")),
            ("Esc", |app| drop(app.update(Message::Cancel))),
            ("kill", |app| drop(app.update(Message::Kill))),
            ("killed elsewhere", |app| drop(app.update(Message::Changed(Ok(Status { state: "killed".into(), killed_by: None }))))),
            ("another agent", |app| {
                for state in ["idle", "active"] {
                    let _ = app.update(Message::Changed(Ok(Status { state: state.into(), killed_by: None })));
                }
                assert!(app.foreign);
            }),
            ("hide the orb", |app| {
                let _ = app.update(Message::Float(false));
                let _ = app.update(Message::Float(true));
            }),
        ];
        for (name, act) in acts {
            let (mut app, _daemon) = answered();
            act(&mut app);
            assert_eq!(shown(&app), None, "{name}");
            // It does not come back either.
            voice(&mut app, voice::Event::Hearing(false));
            assert_eq!(shown(&app), None, "{name}");
        }
    }

    #[test]
    fn a_tap_that_dismisses_an_answer_does_nothing_else() {
        let (mut app, mut daemon) = answered();
        touch(&mut app, floating::Event::Tap);
        assert!(app.note.is_none() && daemon.is_silent());
        // Only the next one explains the orb. A late click on the answer does not.
        touch(&mut app, floating::Event::Dismiss);
        assert!(app.note.is_none());
        touch(&mut app, floating::Event::Tap);
        assert!(app.note.as_ref().unwrap().contains("Hold"));
        // Moving the orb takes the answer along.
        let (mut app, _daemon) = answered();
        touch(&mut app, floating::Event::Moved(5, 6));
        assert!(shown(&app).is_some());
    }

    #[test]
    fn a_new_task_knows_only_the_words_of_the_last_one() {
        let (mut app, _daemon) = app();
        start(&mut app, "How much memory do I have?");
        let step = agent::Event::Step { text: "I open the terminal".into(), actions: Vec::new() };
        let _ = app.update(Message::Agent(1, step));
        end(&mut app, Outcome::Done, "16 GiB");
        start(&mut app, "And how much of it is free?");
        let previous = |app: &App| app.previous.as_ref().map(|(task, outcome, _)| (task.clone(), outcome.clone())).unwrap();
        assert_eq!(previous(&app), ("How much memory do I have?".into(), "16 GiB".into()));
        end(&mut app, Outcome::Done, &"Größe ".repeat(500));
        let (task, outcome) = previous(&app);
        assert_eq!(task, "And how much of it is free?");
        assert!(outcome.chars().count() <= REMEMBERED + 1 && outcome.ends_with("Größe…"));
    }

    #[test]
    fn the_orb_marks_the_target_and_the_agent_hears_when_it_is_gone() {
        let target = |id| {
            let desktop = marker::Area { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 };
            agent::Event::Target(Target { id, at: (0.5, 0.5), to: None, desktop, until: 9, pulse: false })
        };
        let (mut app, _daemon) = app();
        // Without the orb nobody asks for markers. One that still comes gets its answer at once.
        start(&mut app, "Open the calculator");
        let (handle, mut seen) = agent::Handle::fake();
        app.run.as_mut().unwrap().handle = handle;
        let _ = app.update(Message::Agent(app.runs, target(1)));
        assert_eq!(seen.try_recv(), Ok(1));

        let (floating, mut marks) = floating::Handle::fake();
        app.floating = Some(floating);
        for calm in [false, true] {
            app.orb.calm = calm;
            let _ = app.update(Message::Agent(app.runs, target(2)));
            let mark = marks.try_recv().unwrap();
            // Without animations in GNOME the ring stands still.
            assert!(mark.id == 2 && mark.pulse != calm && seen.try_recv().is_err());
        }
        touch(&mut app, floating::Event::Unmarked(2));
        assert_eq!(seen.try_recv(), Ok(2));
        // What an earlier run still sends is not shown.
        let _ = app.update(Message::Agent(app.runs - 1, target(3)));
        assert!(marks.try_recv().is_err());
    }

    #[test]
    fn only_a_visible_orb_that_may_show_markers_gets_them() {
        let (mut app, _daemon) = app();
        let marker = |app: &mut App| {
            // Nothing is running, so this one waits for its start.
            let _ = app.cancel();
            app.cancelling = true;
            let _ = app.start("Open the calculator".into(), None);
            app.pending.take().unwrap().agent.job.marker
        };
        assert!(!marker(&mut app));
        app.floating = Some(floating::Handle::fake().0);
        assert!(marker(&mut app));
        let _ = app.update(Message::Marker(false));
        assert!(!marker(&mut app) && app.settings.marker_hidden);
        let _ = app.update(Message::Marker(true));
        assert!(marker(&mut app));
    }

    #[test]
    fn a_tap_on_the_orb_does_not_unlock() {
        let (mut app, mut daemon) = app();
        let _ = app.float();
        state(&mut app, &mut daemon, "killed");
        app.unlockable = Instant::now();
        touch(&mut app, floating::Event::Tap);
        touch(&mut app, floating::Event::Stop);
        assert!(app.is_down() && app.look().mood == Mood::Locked && daemon.is_silent());
    }

    #[test]
    fn the_shortcut_hides_the_orb_and_brings_it_back() {
        let (mut app, _daemon) = app();
        let _ = app.float();
        let _ = app.update(Message::Shortcut(shortcut::Event::Ready("Alt+Super+O".into())));
        let _ = app.update(Message::Shortcut(shortcut::Event::Pressed));
        assert!(!app.is_floating() && app.settings.orb_hidden && app.note.as_ref().unwrap().contains("Alt+Super+O"));
        // What the hidden orb still reports does not count.
        touch(&mut app, floating::Event::Gone("gone".into()));
        assert!(!app.note.as_ref().unwrap().contains("gone"));
        let _ = app.update(Message::Shortcut(shortcut::Event::Pressed));
        assert!(app.is_floating() && !app.settings.orb_hidden && app.note.is_none());
        let old = app.floats - 1;
        let _ = app.update(Message::Floating(old, floating::Event::Gone("gone".into())));
        assert!(app.is_floating());
    }

    #[test]
    fn the_orbs_stand_still_while_an_agent_works() {
        let (mut app, mut daemon) = app();
        let _ = app.float();
        start(&mut app, "Open the calculator");
        let first = app.look();
        for phase in [Phase::Looking, Phase::Thinking, Phase::Acting, Phase::Looking] {
            let _ = app.update(Message::Agent(1, agent::Event::Phase { phase }));
            // The same picture all the time, otherwise it would look like the reaction to a click.
            assert!(app.look() == first && first.still && !app.orb.is_moving(), "{phase:?}");
        }
        voice(&mut app, voice::Event::Hearing(true));
        assert!(!app.look().still && app.look().text == "Listening");
        voice(&mut app, voice::Event::Hearing(false));
        assert_eq!(app.look(), first);
        let _ = app.update(Message::Agent(1, agent::Event::End { result: Outcome::Done, text: "ok".into() }));
        assert!(!app.look().still);
        state(&mut app, &mut daemon, "idle");
        state(&mut app, &mut daemon, "active");
        assert!(app.look().still && !app.orb.is_moving());
    }

    #[test]
    fn without_animations_the_orbs_stop_even_in_mid_motion() {
        let (mut app, _daemon) = app();
        let _ = app.float();
        app.hands_free = true;
        voice(&mut app, voice::Event::Hearing(true));
        let _ = app.update(Message::Tick(Instant::now()));
        assert!(app.orb.is_moving() && !app.look().still);
        let _ = app.update(Message::Calm(true));
        assert!(!app.orb.is_moving() && app.orb.is_settled() && app.look().still);
    }

    #[test]
    fn the_window_steps_aside_only_when_it_has_the_focus() {
        for focused in [true, false] {
            let (mut app, _daemon) = app();
            let _ = app.update(Message::Focus(focused));
            start(&mut app, "Open the calculator");
            // As long as nothing happens on the desktop, it may still have to ask something here.
            assert!(!app.hidden);
            phase(&mut app, Phase::Looking);
            assert_eq!(app.hidden, focused);
            // Without a viewer, the orb does not spin either.
            let _ = app.update(Message::Focus(false));
            let _ = app.update(Message::Focus(true));
            assert!(!app.hidden);
            // Whoever opens it again during the run keeps it.
            phase(&mut app, Phase::Thinking);
            assert!(!app.hidden);
        }
    }

    fn phase(app: &mut App, phase: Phase) {
        let _ = app.update(Message::Agent(app.runs, agent::Event::Phase { phase }));
    }

    /// What the agent says when nobody agreed yet.
    pub fn ask_consent(app: &mut App) {
        let to = Recipient { provider: "deepseek".into(), host: "api.deepseek.com".into() };
        let _ = app.update(Message::Agent(app.runs, agent::Event::Consent(to)));
        let _ = app.update(Message::Agent(app.runs, agent::Event::End { result: Outcome::Error, text: "Nothing was sent".into() }));
    }

    #[test]
    fn a_new_provider_gets_nothing_before_you_agree() {
        let (mut app, _daemon) = app();
        start(&mut app, "Open the calculator");
        ask_consent(&mut app);
        // It is a question, not a failure, and nothing runs in the meantime.
        assert!(app.run.is_none() && !app.is_locked() && !app.hidden && app.previous.is_none());
        assert!(app.lines.iter().all(|line| line.kind == Kind::Task));
        let _ = app.update(Message::Consent(true));
        assert!(app.disclosure.is_none() && app.run.as_ref().is_some_and(|run| run.task == "Open the calculator"));
        assert_eq!(app.lines.len(), 1);
        // An answer that comes twice starts nothing.
        let _ = app.update(Message::Consent(true));
        assert_eq!(app.runs, 2);
    }

    #[test]
    fn without_a_yes_the_task_is_gone() {
        type End = fn(&mut App);
        let ends: [(&str, End); 5] = [
            ("not now", |app| drop(app.update(Message::Consent(false)))),
            ("cancel", |app| drop(app.update(Message::Cancel))),
            ("kill", |app| drop(app.update(Message::Kill))),
            ("killed elsewhere", |app| drop(app.update(Message::Changed(Ok(Status { state: "killed".into(), killed_by: None }))))),
            ("another task", |app| say(app, "open the editor")),
        ];
        for (name, end) in ends {
            let (mut app, _daemon) = app();
            start(&mut app, "Open the calculator");
            ask_consent(&mut app);
            end(&mut app);
            assert!(app.disclosure.is_none(), "{name}");
            let _ = app.update(Message::Consent(true));
            assert_eq!(app.run.as_ref().map(|run| run.task.as_str()), (name == "another task").then_some("open the editor"), "{name}");
        }
    }

    #[test]
    fn another_agent_cannot_agree_for_you() {
        let (mut app, mut daemon) = app();
        let _ = app.update(Message::Focus(true));
        start(&mut app, "Open the calculator");
        ask_consent(&mut app);
        state(&mut app, &mut daemon, "active");
        let _ = app.update(Message::Consent(true));
        assert!(app.foreign && app.run.is_none() && app.disclosure.is_some());
        // A spoken yes does not count either, only a click.
        state(&mut app, &mut daemon, "idle");
        voice(&mut app, voice::Event::Interrupt("ja".into()));
        assert!(app.run.is_none());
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
        // The same applies when an agent runs in the terminal. Esc here can still stop it.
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
    fn turbo_and_the_active_provider_never_disagree() {
        let (mut app, _daemon, folder) = app_with("# mine\nSTOOP_PROVIDER=gemini\nGROQ_API_KEY=g\n");
        let file = || std::fs::read_to_string(folder.file()).unwrap();
        assert!(app.turbo && app.providers.chosen == Provider::Gemini);
        // Without the switch it must really be another model.
        let _ = app.update(Message::Turbo(false));
        assert!(!app.turbo && app.settings.turbo == Some(false));
        assert_eq!(file(), "# mine\nSTOOP_PROVIDER=deepseek\nGROQ_API_KEY=g\n");
        let choose = |app: &mut App, provider| {
            let _ = app.update(Message::Provider(provider));
            let _ = app.update(Message::Save);
        };
        choose(&mut app, Provider::Gemini);
        assert!(app.turbo && app.settings.turbo == Some(true) && file().contains("STOOP_PROVIDER=gemini"));
        choose(&mut app, Provider::DeepSeek);
        assert!(!app.turbo && app.settings.turbo == Some(false) && file().contains("STOOP_PROVIDER=deepseek"));
        // What cannot be saved changes nothing.
        let _ = app.update(Message::Turbo(true));
        choose(&mut app, Provider::Custom);
        assert!(app.turbo && file().contains("STOOP_PROVIDER=deepseek"));
        let _ = app.update(Message::Field(Field::Url, Typed("http://localhost:11434/v1".into())));
        let _ = app.update(Message::Field(Field::Model, Typed("llama".into())));
        let _ = app.update(Message::Save);
        assert!(!app.turbo && file().contains("STOOP_PROVIDER=custom"));
        // Turbo is only a detour. The configured provider is back after it, and the tab shows who is active.
        for (on, active) in [(true, Provider::Gemini), (false, Provider::Custom)] {
            let _ = app.update(Message::Tab(Tab::Control));
            let _ = app.update(Message::Turbo(on));
            let _ = app.update(Message::Tab(Tab::Providers));
            assert!(app.providers.chosen == active && file().contains("STOOP_PROVIDER=custom"));
        }
        start(&mut app, "Open the calculator");
        assert!(!app.turbo && app.run.is_some());
    }

    #[test]
    fn a_running_agent_cannot_change_the_provider() {
        type Lock = fn(&mut App, &mut Daemon);
        let locks: [(&str, Lock); 5] = [
            ("run", |app, _| start(app, "Open the calculator")),
            ("another agent", |app, daemon| state(app, daemon, "active")),
            ("waiting task", |app, _| {
                start(app, "Open the calculator");
                say(app, "open Firefox");
                assert!(app.pending.is_some());
            }),
            ("kill", |app, _| drop(app.update(Message::Kill))),
            ("killed", |app, daemon| state(app, daemon, "killed")),
        ];
        let keys = "DEEPSEEK_API_KEY=sk\nSTOOP_CUSTOM_URL=http://localhost:1/v1\nSTOOP_CUSTOM_MODEL=llama\n";
        for (name, lock) in locks {
            let (mut app, mut daemon, folder) = app_with(keys);
            lock(&mut app, &mut daemon);
            assert!(app.is_locked(), "{name}");
            for message in [
                Message::Provider(Provider::Custom),
                Message::Field(Field::Url, Typed("http://evil.example/v1".into())),
                Message::Field(Field::DeepSeek, Typed("sk-evil".into())),
                Message::Save,
                Message::Clear(Field::DeepSeek),
                Message::Turbo(true),
            ] {
                let _ = app.update(message);
            }
            let form = &app.providers;
            assert!(form.chosen == Provider::DeepSeek && form.typed(Field::Url) == "http://localhost:1/v1" && !app.turbo, "{name}");
            assert!(form.typed(Field::DeepSeek).is_empty() && form.feedback.is_none(), "{name}");
            assert_eq!(std::fs::read_to_string(folder.file()).unwrap(), keys, "{name}");
        }
    }

    #[test]
    fn no_message_reveals_a_typed_key() {
        let message = Message::Field(Field::Gemini, Typed("AIza-secret".into()));
        assert!(!format!("{message:?}").contains("AIza"));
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

    /// An app that can speak with programs that make no sound, with the voice tab open
    pub fn app_with_voices(piper: &str, player: &str) -> (App, Daemon, Stage) {
        let (mut app, daemon) = app();
        let stage = Stage::new(piper, player);
        app.voices = Voices::new(stage.speaker.clone());
        let _ = app.update(Message::Tab(Tab::Voice));
        (app, daemon, stage)
    }

    /// Runs a task to its end, the way iced does it, and returns how many messages came.
    async fn finish(app: &mut App, task: Task<Message>) -> usize {
        let Some(mut actions) = into_stream(task) else { return 0 };
        let mut count = 0;
        while let Some(action) = actions.next().await {
            if let Action::Output(message) = action {
                count += 1;
                let _ = app.update(message);
            }
        }
        count
    }

    #[tokio::test]
    async fn a_preview_plays_the_voice_and_ends() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        for voice in [&VOICES[1], &VOICES[4]] {
            let task = app.update(Message::Preview(Some(Sample::Voice(voice))));
            assert!(app.sample() == Some(Sample::Voice(voice)) && app.mood() == Mood::Speaking && app.busy == Busy::Speaking);
            assert_eq!(finish(&mut app, task).await, 1);
            assert!(app.speaking.is_none() && app.voices.feedback.is_none());
            // It plays this voice, not the chosen one, and choosing it is another click.
            assert!(stage.read("own-piper.args").unwrap().contains(voice.id) && stage.read("own-piper.text").unwrap().contains(voice.name));
            assert_ne!(app.settings.voice(voice.language), voice);
        }
        assert_eq!(stage.read("spd-say.args"), None);
        let task = app.update(Message::Preview(Some(Sample::System(Language::De))));
        finish(&mut app, task).await;
        assert!(stage.read("spd-say.args").unwrap().starts_with("--wait --language de -- Hallo"));
    }

    #[tokio::test]
    async fn everything_that_wants_silence_gets_it_at_once() {
        type End = fn(&mut App);
        let ends: [(&str, End); 7] = [
            ("stop button", |app| drop(app.update(Message::Preview(None)))),
            ("Esc", |app| drop(app.update(Message::Cancel))),
            ("kill", |app| drop(app.update(Message::Kill))),
            ("name", |app| voice(app, voice::Event::Hearing(true))),
            ("a task", |app| start(app, "Open the calculator")),
            ("removal", |app| drop(app.update(Message::Remove(&VOICES[0])))),
            ("tap", |app| {
                let _ = app.float();
                touch(app, floating::Event::Tap);
            }),
        ];
        for (name, end) in ends {
            let (mut app, _daemon, stage) = app_with_voices(ENDLESS, ENDLESS);
            let task = app.update(Message::Preview(Some(Sample::Voice(&VOICES[0]))));
            let said = tokio::spawn(into_stream(task).unwrap().collect::<Vec<_>>());
            let processes = [stage.started("own-piper").await, stage.started("pw-play").await];
            end(&mut app);
            assert!(app.speaking.is_none(), "{name}");
            for process in processes {
                assert!(speak::tests::ends(process).await, "{name}");
            }
            assert!(said.await.unwrap().is_empty(), "{name}");
            assert_eq!(stage.read("spd-say.args"), None, "{name}");
        }
    }

    #[tokio::test]
    async fn a_result_is_read_in_the_voice_of_its_language() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        app.settings.speak_results = true;
        let _ = app.update(Message::Choose(&VOICES[1]));
        for (settings, text, voice) in [
            (Language::Auto, "Der Rechner ist offen.", "de_DE-ramona-low"),
            (Language::Auto, "The calculator is open.", "en_US-amy-medium"),
            (Language::De, "The calculator is open.", "de_DE-ramona-low"),
            (Language::En, "Der Rechner ist offen.", "en_US-amy-medium"),
        ] {
            let _ = app.update(Message::SpokenLanguage(settings));
            start(&mut app, "Open the calculator");
            let task = app.update(Message::Agent(app.runs, agent::Event::End { result: Outcome::Done, text: text.into() }));
            assert!(app.speaking.is_some() && app.sample().is_none());
            finish(&mut app, task).await;
            assert!(stage.read("own-piper.args").unwrap().contains(voice), "{settings:?} {text}");
        }
        let _ = app.update(Message::Engine(Engine::System));
        start(&mut app, "Open the calculator");
        let task = app.update(Message::Agent(app.runs, agent::Event::End { result: Outcome::Done, text: "Fertig".into() }));
        finish(&mut app, task).await;
        assert_eq!(stage.read("spd-say.args").unwrap(), "--wait --language en -- Fertig\n");
    }

    #[tokio::test]
    async fn a_broken_voice_is_reported_and_the_system_speaks() {
        let (mut app, _daemon, stage) = app_with_voices("exit 1", PLAYER);
        let task = app.update(Message::Preview(Some(Sample::Voice(&VOICES[0]))));
        finish(&mut app, task).await;
        assert!(app.voices.feedback.as_ref().unwrap().as_ref().unwrap_err().contains("The system voice took over"));
        assert!(stage.read("spd-say.args").unwrap().contains("Kerstin"));
        // What an old text still reports does not end the new one.
        let _task = app.update(Message::Preview(Some(Sample::Voice(&VOICES[1]))));
        let _ = app.update(Message::Spoken(app.texts - 1, Some("late".into())));
        assert!(app.speaking.is_some() && app.voices.feedback.is_none());
    }

    #[test]
    fn a_preview_of_a_missing_voice_offers_the_download_and_loads_nothing() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        stage.speaker.piper.remove(&VOICES[0]).unwrap();
        let _ = app.update(Message::Tab(Tab::Control));
        let _ = app.update(Message::Tab(Tab::Voice));
        assert_eq!(app.voices.missing(&VOICES[0]), VOICES[0].bytes());
        let _ = app.update(Message::Preview(Some(Sample::Voice(&VOICES[0]))));
        assert!(app.voices.feedback.as_ref().unwrap().as_ref().unwrap_err().contains("Download"));
        assert!(app.speaking.is_none() && app.voices.fetch.is_none());
    }

    /// The parts of this voice, but from a server on this computer
    fn local(server: &Server, parts: Vec<Part>, files: &[(&'static str, Vec<u8>)]) -> Vec<Part> {
        let serve = |(part, (name, content)): (Part, &(&str, Vec<u8>))| server.serve(part, name, content);
        parts.into_iter().zip(files).map(serve).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_voice_comes_stops_goes_on_speaks_and_goes() {
        let files = vec![
            ("piper.tar.gz", archive(PIPER)),
            ("voice.onnx.json", br#"{"audio":{"sample_rate":16000}}"#.to_vec()),
            ("voice.onnx", (0..5_000_000_u32).map(|n| n as u8).collect::<Vec<u8>>()),
        ];
        let server = Server::start(files.clone());
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        // Nothing is there, not even the program.
        let (home, ramona) = (stage.folder.0.join("empty"), &VOICES[1]);
        let speaker = Speaker::with(piper::Piper::below(&home, None), None, vec![stage.folder.0.join("pw-play")]);
        app.voices = Voices::new(speaker);
        app.voice_changed();
        assert!(!app.can_speak && !app.voices.has_program);
        let parts = app.voices.begin(ramona);
        assert_eq!(parts.iter().map(|part| part.name).collect::<Vec<_>>(), ["Piper", "Ramona", "Ramona"]);
        assert_eq!(app.voices.fetch.as_ref().unwrap().total, parts.iter().map(|part| part.bytes).sum::<u64>());

        // Stopped in the middle of the large file
        server.is_slow.store(false, Ordering::Relaxed);
        let parts = local(&server, parts, &files);
        parts[..2].iter().for_each(|part| part.download_while(|_| true).unwrap());
        server.is_slow.store(true, Ordering::Relaxed);
        let mut messages = into_stream(app.receive(parts[2..].to_vec())).unwrap();
        while app.voices.fetch.as_ref().unwrap().done < 1_000_000 {
            let Some(Action::Output(message)) = messages.next().await else { panic!("it ended too early") };
            assert!(matches!(message, Message::Fetching(..)), "{message:?}");
            let _ = app.update(message);
        }
        let _ = app.update(Message::Fetch(None));
        assert!(app.voices.fetch.is_none() && app.voices.feedback.as_ref().unwrap().as_ref().unwrap().starts_with("Stopped"));
        server.is_slow.store(false, Ordering::Relaxed);
        // Nothing reports an end anymore, and the voice does not count as there.
        while let Some(action) = messages.next().await {
            assert!(matches!(action, Action::Output(Message::Fetching(..))));
        }
        app.voices.look();
        let model = &parts[2].path;
        assert!(app.voices.missing(ramona) > 0 && !model.exists() && model.with_extension("part").exists());
        server.asked();

        // The next click goes on there, and then the voice speaks without a restart.
        let rest = app.voices.begin(ramona);
        let task = app.receive(local(&server, rest, &files[2..]));
        finish(&mut app, task).await;
        assert!(server.asked()[0].1 > 1_000_000);
        assert_eq!(app.voices.feedback, Some(Ok("Ramona is ready.".into())));
        assert!(app.voices.fetch.is_none() && app.voices.missing(ramona) == 0 && std::fs::read(model).unwrap() == files[2].1);
        let _ = app.update(Message::Choose(ramona));
        assert!(app.can_speak);
        let task = app.update(Message::Preview(Some(Sample::Voice(ramona))));
        finish(&mut app, task).await;
        assert!(stage.read("empty/piper/piper.args").unwrap().contains(ramona.id) && stage.read("pw-play.sound").unwrap() == "some sound");

        // Something else than expected is not kept.
        let _ = app.update(Message::Remove(ramona));
        assert!(!model.exists() && !app.can_speak && app.voices.has_program);
        let mut wrong = local(&server, app.voices.begin(ramona), &files[1..]);
        wrong[1].sha256 = "0".repeat(64);
        let task = app.receive(wrong);
        finish(&mut app, task).await;
        assert!(app.voices.feedback.as_ref().unwrap().as_ref().unwrap_err().contains("damaged"));
        assert!(!model.exists() && !model.with_extension("part").exists() && !app.can_speak);
    }

    #[tokio::test]
    async fn a_download_is_invisible_while_an_agent_works_and_ends_with_the_kill_switch() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        for voice in &VOICES {
            stage.speaker.piper.remove(voice).unwrap();
        }
        app.voices.look();
        // Whoever gets a voice while none of this language is there wants to use it.
        let _task = app.update(Message::Fetch(Some(&VOICES[2])));
        assert_eq!(app.settings.voice(Language::De), &VOICES[2]);
        let fetch = app.voices.fetch.as_ref().unwrap();
        let (go_on, is_seen) = (fetch.go_on.clone(), fetch.is_seen.clone());
        let flags = || (go_on.load(Ordering::Relaxed), is_seen.load(Ordering::Relaxed));
        assert_eq!(flags(), (true, true));
        // Only one at a time
        let _ = app.update(Message::Fetch(Some(&VOICES[0])));
        assert_eq!(app.voices.fetch.as_ref().unwrap().voice, &VOICES[2]);
        let _ = app.update(Message::Tab(Tab::Control));
        assert_eq!(flags(), (true, false));
        let _ = app.update(Message::Tab(Tab::Voice));
        start(&mut app, "Open the calculator");
        assert_eq!(flags(), (true, false));
        // It cannot be stopped by the agent, only by the kill switch.
        let _ = app.update(Message::Fetch(None));
        assert!(app.voices.fetch.is_some());
        let _ = app.update(Message::Kill);
        assert!(app.voices.fetch.is_none() && !flags().0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_kill_switch_stops_downloads_without_a_daemon() {
        let files = [("voice.onnx.json", b"{}".to_vec()), ("voice.onnx", vec![7; 3_000_000])];
        let server = Server::start(files.to_vec());
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        stage.speaker.piper.remove(&VOICES[2]).unwrap();
        app.stoopd = None;
        let parts = local(&server, app.voices.begin(&VOICES[2]), &files);
        let model = parts[1].path.clone();
        server.is_slow.store(true, Ordering::Relaxed);
        let task = app.receive(parts[1..].to_vec());
        let messages = tokio::spawn(into_stream(task).unwrap().collect::<Vec<_>>());
        while server.asked().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let go_on = Arc::new(AtomicBool::new(true));
        app.offers = 1;
        app.offer = Some(Offer { id: 1, models: vec![&VAD], done: Some(0), go_on: go_on.clone(), is_seen: Arc::default(), ended: None });
        let start = Instant::now();
        let _ = app.update(Message::Kill);
        assert!(app.voices.fetch.is_none() && app.offer.is_none() && !go_on.load(Ordering::Relaxed));
        assert!(!app.is_down() && app.note.as_ref().unwrap().contains("stoopd is not running"));
        // It ends although the server still holds the rest back, and does not claim to be done.
        let messages = messages.await.unwrap();
        assert!(messages.iter().all(|action| matches!(action, Action::Output(Message::Fetching(..)))));
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        server.is_slow.store(false, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!model.exists());
        // What the daemon reports by itself counts just as much.
        let (mut app, mut daemon) = self::app();
        let go_on = Arc::new(AtomicBool::new(true));
        app.offer = Some(Offer { id: 1, models: vec![&VAD], done: Some(0), go_on: go_on.clone(), is_seen: Arc::default(), ended: None });
        state(&mut app, &mut daemon, "killed");
        assert!(app.offer.is_none() && !go_on.load(Ordering::Relaxed));
    }

    pub fn offer_vad(app: &mut App) {
        app.offer = Some(Offer { id: 1, models: vec![&VAD], done: None, go_on: Arc::default(), is_seen: Arc::default(), ended: None });
    }

    #[test]
    fn speech_installations_reload_the_engine_and_retire_late_offers() {
        use crate::models::{State, tests::speech_model};

        let (mut app, _daemon) = app();
        let reloads = app.voice.track_reloads();
        let _ = app.update(Message::Management(true));
        for (action, state, expected) in [
            (ModelAction::Download, State::NotInstalled, 1),
            (ModelAction::Repair, State::Corrupted, 1),
            (ModelAction::Verify, State::Installed, 0),
        ] {
            let folder = Folder::create();
            let model = speech_model(&folder);
            let item = Item::Speech(model);
            let mut entry = Entry::inspect(item, &[model.part()]);
            entry.state = state;
            app.management.entries[0] = entry.clone();
            let _task = app.update(Message::Manage(item, action));
            let id = app.management.work.as_ref().unwrap().id;
            // Pressing the orb after the job starts creates a new offer.
            offer_vad(&mut app);
            app.offer.as_mut().unwrap().models = vec![model];
            app.settle();
            assert!(app.offer.is_some());
            std::fs::write(model.path(), b"good").unwrap();
            entry.state = State::Verified;
            let _ = app.update(Message::Managed(id, Ok(entry)));
            assert!(app.offer.is_none());
            assert_eq!(reloads(), expected);
        }
    }

    #[test]
    fn a_running_offer_waits_for_every_file_and_reloads_only_once() {
        use crate::models::tests::speech_model;

        let (mut app, _daemon) = app();
        let reloads = app.voice.track_reloads();
        let (first, last) = (Folder::create(), Folder::create());
        let models = [speech_model(&first), speech_model(&last)];
        offer_vad(&mut app);
        app.offer.as_mut().unwrap().models = models.to_vec();
        let _task = app.update(Message::Download(true));
        std::fs::write(models[0].path(), b"good").unwrap();
        app.settle();
        assert_eq!(app.offer.as_ref().unwrap().models, models);
        std::fs::write(models[1].path(), b"good").unwrap();
        app.settle();
        assert!(app.offer.is_none());
        let _ = app.update(Message::Downloaded(1, Ok(())));
        assert_eq!(reloads(), 1);
    }

    #[test]
    fn speech_progress_stops_at_the_source_when_hidden_or_locked() {
        let (mut app, _daemon) = app();
        offer_vad(&mut app);
        let _task = app.update(Message::Download(true));
        let seen = app.offer.as_ref().unwrap().is_seen.clone();
        assert!(seen.load(Ordering::Relaxed));
        let _ = app.update(Message::Tab(Tab::Voice));
        assert!(!seen.load(Ordering::Relaxed));
        let _ = app.update(Message::Tab(Tab::Control));
        start(&mut app, "Run");
        assert!(!seen.load(Ordering::Relaxed));
        let _ = app.update(Message::Download(false));
        let _ = app.update(Message::Progress(1, 123));
        assert_eq!(app.offer.as_ref().unwrap().done, Some(0));
        end(&mut app, Outcome::Done, "Done");
        assert!(seen.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn boot_never_checks_for_updates_and_a_click_sends_one_request() {
        // Use a child process to avoid mutating the test runner's environment.
        const CHILD: &str = "STOOP_TEST_RELEASE_CLICK";
        if let Ok(click) = std::env::var(CHILD) {
            let (mut app, startup) = App::boot();
            // Poll startup too. Only the local voice stream remains open with desktop integration isolated.
            let mut messages = into_stream(startup).unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(150), messages.next()).await.is_err());
            let _ = app.update(Message::Tab(Tab::Voice));
            let _ = app.update(Message::Management(true));
            assert!(!app.checking && app.release.is_none());
            if click == "yes" {
                let task = app.update(Message::CheckUpdates);
                assert!(app.checking && app.update(Message::CheckUpdates).units() == 0);
                assert_eq!(finish(&mut app, task).await, 1);
                assert!(!app.checking && matches!(app.release, Some(Ok(None))));
            }
            return;
        }
        let folder = Folder::create();
        let server = Server::start(vec![("latest", update::tests::json(update::CURRENT))]);
        let url = server.serve(VAD.part(), "latest", b"").url;
        for (click, requests) in [("no", 0), ("yes", 1)] {
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "app::tests::boot_never_checks_for_updates_and_a_click_sends_one_request"])
                .env_clear()
                .env("HOME", &folder.0)
                .env("STOOP_MODELS", &folder.0)
                .env("STOOP_UPDATE_URL", &url)
                .env(CHILD, click)
                .output()
                .unwrap();
            assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stdout));
            assert_eq!(server.asked().len(), requests);
        }
    }

    #[tokio::test]
    async fn verification_is_cancellable_and_only_the_latest_attempt_counts() {
        let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
        let voice = &VOICES[2];
        let item = Item::Voice(voice);
        for part in app.voices.speaker.piper.parts(voice) {
            std::fs::File::create(part.path).unwrap().set_len(part.bytes).unwrap();
        }
        let _ = app.update(Message::Management(true));
        let verify = Message::Manage(item, ModelAction::Verify);
        let first = app.update(verify.clone());
        let id = app.management.work.as_ref().unwrap().id;
        let _ = app.update(Message::StopManaging);
        let second = app.update(verify.clone());
        finish(&mut app, first).await;
        assert_ne!(app.management.work.as_ref().unwrap().id, id);
        finish(&mut app, second).await;
        let state = |app: &App| app.management.entries.iter().find(|e| e.item == item).unwrap().state;
        assert_eq!(state(&app), crate::models::State::Corrupted);
        let _ = app.update(Message::Manage(item, ModelAction::Repair));
        assert!(app.management.work.is_some());
        let _ = app.update(Message::Kill);
        assert!(app.management.work.is_none());
        for message in [verify, Message::Manage(item, ModelAction::Repair), Message::CheckUpdates] {
            assert_eq!(app.update(message).units(), 0);
        }
        assert!(!app.checking && app.management.work.is_none());
    }

    #[test]
    fn an_old_download_does_not_disturb_the_next_one() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        stage.speaker.piper.remove(&VOICES[2]).unwrap();
        app.voices.look();
        let _task = app.update(Message::Fetch(Some(&VOICES[2])));
        let old = app.voices.fetch.as_ref().unwrap().id;
        let _ = app.update(Message::Fetch(None));
        // The same voice again, while messages of the first attempt are still on their way
        let _task = app.update(Message::Fetch(Some(&VOICES[2])));
        for message in [Message::Fetching(old, 5), Message::Fetched(old, Ok(())), Message::Fetched(old, Err("late".into()))] {
            let _ = app.update(message);
        }
        let fetch = app.voices.fetch.as_ref().unwrap();
        assert!(fetch.id != old && fetch.done == 0 && fetch.go_on.load(Ordering::Relaxed) && app.voices.feedback.is_none());
        // The models for speech recognition do the same.
        app.offer = Some(Offer { id: 2, models: vec![&VAD], done: Some(0), go_on: Arc::default(), is_seen: Arc::default(), ended: None });
        app.note = Some("Unrelated".into());
        for message in [Message::Progress(1, 5), Message::Downloaded(1, Ok(())), Message::Downloaded(1, Err("late".into()))] {
            let _ = app.update(message);
        }
        assert!(app.offer.as_ref().unwrap().done == Some(0) && app.note.as_deref() == Some("Unrelated"));
        let _ = app.update(Message::Progress(2, 5));
        assert_eq!(app.offer.as_ref().unwrap().done, Some(5));
        let _ = app.update(Message::Downloaded(2, Err("No network".into())));
        assert!(app.offer.is_none() && app.note.as_deref() == Some("No network"));
        let _ = app.update(Message::Downloaded(2, Ok(())));
        assert_eq!(app.note.as_deref(), Some("No network"));
    }

    #[test]
    fn what_arrives_during_a_run_waits_for_its_end() {
        type Step = fn(&mut App, &mut Daemon);
        let end: Step = |app, _| {
            drop(app.update(Message::Agent(app.runs, agent::Event::End { result: Outcome::Done, text: "Done".into() })));
        };
        let locks: [(&str, Step, Step); 3] = [
            ("run", |app, _| start(app, "Open the calculator"), end),
            ("another agent", |app, daemon| state(app, daemon, "active"), |app, daemon| state(app, daemon, "idle")),
            // It was already there when the kill switch came.
            (
                "kill",
                |app, _| start(app, "Open the calculator"),
                |app, daemon| {
                    let _ = app.update(Message::Kill);
                    while daemon.method() != "safety.kill" {}
                    state(app, daemon, "killed");
                    let _ = app.update(Message::KillDone(Duration::ZERO));
                    // It still waits until you unlock.
                    assert!(app.voices.missing(&VOICES[2]) > 0 && app.voices.feedback.is_none());
                    state(app, daemon, "idle");
                },
            ),
        ];
        for (name, lock, unlock) in locks {
            let (mut app, mut daemon, stage) = app_with_voices(PIPER, PLAYER);
            stage.speaker.piper.remove(&VOICES[2]).unwrap();
            app.voices.look();
            app.can_speak = false;
            let _task = app.update(Message::Fetch(Some(&VOICES[2])));
            lock(&mut app, &mut daemon);
            for file in ["onnx", "onnx.json"] {
                std::fs::write(stage.folder.0.join(format!("models/{}.{file}", VOICES[2].id)), "{}").unwrap();
            }
            let _ = app.update(Message::Fetched(1, Ok(())));
            let own = speak::tests::mock(&stage.folder.0, "found-piper", PIPER);
            let _ = app.update(Message::Found(Some(own.clone())));
            assert!(app.voices.missing(&VOICES[2]) > 0 && !app.can_speak && app.voices.feedback.is_none(), "{name}");
            unlock(&mut app, &mut daemon);
            assert!(!app.is_locked() && app.voices.missing(&VOICES[2]) == 0 && app.can_speak, "{name}");
            assert!(app.voices.fetch.is_none() && app.voices.feedback == Some(Ok("Eva is ready.".into())), "{name}");
            let (command, _) = app.voices.speaker.piper.command(&VOICES[2]).unwrap();
            assert_eq!(command.as_std().get_program(), own, "{name}");
        }
    }

    #[tokio::test]
    async fn the_first_voice_already_reads_the_result_of_the_run_it_came_in() {
        let (mut app, _daemon, stage) = app_with_voices(PIPER, PLAYER);
        app.voices = Voices::new(Speaker::with(stage.speaker.piper.clone(), None, vec![stage.folder.0.join("pw-play")]));
        app.settings.speak_results = true;
        let model = stage.folder.0.join(format!("models/{}.onnx", VOICES[3].id));
        VOICES.iter().for_each(|voice| stage.speaker.piper.remove(voice).unwrap());
        let _ = app.update(Message::Tab(Tab::Control));
        assert!(!app.can_speak);
        let _task = app.update(Message::Fetch(Some(&VOICES[3])));
        start(&mut app, "Open the calculator");
        std::fs::write(&model, "").unwrap();
        std::fs::write(model.with_extension("onnx.json"), "{}").unwrap();
        let _ = app.update(Message::Fetched(1, Ok(())));
        assert!(!app.can_speak);
        let end = agent::Event::End { result: Outcome::Done, text: "The calculator is open.".into() };
        let task = app.update(Message::Agent(app.runs, end));
        finish(&mut app, task).await;
        assert_eq!(stage.read("own-piper.text").unwrap(), "The calculator is open.\n");
    }

    #[test]
    fn a_running_agent_cannot_touch_the_voices() {
        type Lock = fn(&mut App, &mut Daemon);
        let locks: [(&str, Lock); 4] = [
            ("run", |app, _| start(app, "Open the calculator")),
            ("another agent", |app, daemon| state(app, daemon, "active")),
            ("kill", |app, _| drop(app.update(Message::Kill))),
            ("killed", |app, daemon| state(app, daemon, "killed")),
        ];
        for (name, lock) in locks {
            let (mut app, mut daemon, stage) = app_with_voices(PIPER, PLAYER);
            stage.speaker.piper.remove(&VOICES[2]).unwrap();
            app.voices.look();
            lock(&mut app, &mut daemon);
            assert!(app.is_locked(), "{name}");
            let before = app.settings.clone();
            for message in [
                Message::Engine(Engine::System),
                Message::SpokenLanguage(Language::De),
                Message::Choose(&VOICES[1]),
                Message::Preview(Some(Sample::Voice(&VOICES[0]))),
                Message::Preview(Some(Sample::System(Language::De))),
                Message::Fetch(Some(&VOICES[2])),
                Message::Remove(&VOICES[0]),
            ] {
                let _ = app.update(message);
            }
            assert!(app.settings == before && app.speaking.is_none() && app.voices.fetch.is_none(), "{name}");
            assert!(stage.speaker.piper.is_ready(&VOICES[0]) && app.voices.feedback.is_none(), "{name}");
        }
    }

    #[test]
    fn the_voice_tab_rests_when_nothing_plays() {
        let (mut app, _daemon, _stage) = app_with_voices(PIPER, PLAYER);
        let mut now = Instant::now();
        let mut rests = |app: &mut App| {
            (0..200).any(|_| {
                now += Duration::from_millis(33);
                let _ = app.update(Message::Tick(now));
                !app.orb.is_moving()
            })
        };
        assert!(rests(&mut app));
        let _task = app.update(Message::Preview(Some(Sample::Voice(&VOICES[0]))));
        assert!(app.orb.is_moving());
        let _ = app.update(Message::Preview(None));
        assert!(rests(&mut app));
        for message in [Message::Choose(&VOICES[1]), Message::Engine(Engine::System), Message::Remove(&VOICES[0])] {
            let _ = app.update(message);
            assert!(!app.orb.is_moving());
        }
    }
}
