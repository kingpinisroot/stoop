//! The tab for voices: which ones are on this computer, and what is being downloaded or played.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::{
    models::Part,
    settings::Language,
    voice::{
        piper::{VOICES, Voice},
        speak::Speaker,
    },
};

/// What a preview plays
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    Voice(&'static Voice),
    /// The speech output of the system, in this language
    System(Language),
}

impl Sample {
    pub fn language(self) -> Language {
        match self {
            Self::Voice(voice) => voice.language,
            Self::System(language) => language,
        }
    }

    /// With hands-free on, the microphone hears this too. So there is no "stop" in it, and not the name.
    pub fn text(self) -> String {
        let name = if let Self::Voice(voice) = self { voice.name } else { "stoop" };
        match (self, self.language()) {
            (Self::Voice(_), Language::De) => format!("Hallo, ich bin {name}. So klingt es, wenn ich dir ein Ergebnis vorlese."),
            (Self::Voice(_), _) => format!("Hello, I am {name}. This is how I read a result to you."),
            (Self::System(_), Language::De) => "Hallo, so hört es sich an, wenn dein System dir ein Ergebnis vorliest.".into(),
            (Self::System(_), _) => "Hello, this is how your system reads a result to you.".into(),
        }
    }
}

/// A download that is running
#[derive(Debug)]
pub struct Fetch {
    /// What an earlier attempt still reports does not count.
    pub id: u64,
    pub voice: &'static Voice,
    pub total: u64,
    pub done: u64,
    pub go_on: Arc<AtomicBool>,
    /// Whether anyone can see the progress. While an agent works, nothing may move on the screen.
    pub is_seen: Arc<AtomicBool>,
    /// How it ended. That waits here until it may appear on the screen.
    ended: Option<Result<(), String>>,
}

/// No download without a display. What is already there stays for next time.
impl Drop for Fetch {
    fn drop(&mut self) {
        self.go_on.store(false, Ordering::Relaxed);
    }
}

#[derive(Debug)]
pub struct Voices {
    pub speaker: Speaker,
    /// How much each of [`VOICES`] still has to download before it can speak
    missing: [u64; VOICES.len()],
    pub has_program: bool,
    pub fetch: Option<Fetch>,
    /// Counts the downloads.
    fetches: u64,
    /// Something may have changed on the disk.
    pub is_stale: bool,
    /// The Piper you installed yourself, if it turned out to be one after the start
    pub found: Option<PathBuf>,
    /// What came of the last click
    pub feedback: Option<Result<String, String>>,
}

impl Voices {
    pub fn new(speaker: Speaker) -> Self {
        let mut new = Self {
            speaker,
            missing: Default::default(),
            has_program: false,
            fetch: None,
            fetches: 0,
            is_stale: false,
            found: None,
            feedback: None,
        };
        new.look();
        new
    }

    /// Looks up what is on the disk, so that drawing the window does not have to.
    pub fn look(&mut self) {
        let piper = &self.speaker.piper;
        self.has_program = piper.has_program();
        self.missing = VOICES.each_ref().map(|voice| piper.missing(voice).iter().map(|part| part.bytes).sum());
    }

    /// Bytes until this voice can speak, 0 if it can
    pub fn missing(&self, voice: &Voice) -> u64 {
        VOICES.iter().position(|known| known == voice).map_or(0, |at| self.missing[at])
    }

    /// Begins a download. The caller has to fetch these parts, as long as [`Fetch::go_on`] says so.
    pub fn begin(&mut self, voice: &'static Voice) -> Vec<Part> {
        let parts = self.speaker.piper.missing(voice);
        self.feedback = None;
        self.fetches += 1;
        self.fetch = Some(Fetch {
            id: self.fetches,
            voice,
            total: parts.iter().map(|part| part.bytes).sum(),
            done: 0,
            go_on: Arc::new(AtomicBool::new(true)),
            is_seen: Arc::new(AtomicBool::new(true)),
            ended: None,
        });
        parts
    }

    /// So much of this download is there.
    pub fn progress(&mut self, id: u64, done: u64) {
        if let Some(fetch) = self.fetch.as_mut().filter(|fetch| fetch.id == id) {
            fetch.done = done;
        }
    }

    /// This download has ended by itself. Nothing changes before [`Voices::settle`].
    pub fn end(&mut self, id: u64, result: Result<(), String>) {
        if let Some(fetch) = self.fetch.as_mut().filter(|fetch| fetch.id == id) {
            fetch.ended = Some(result);
        }
    }

    /// Shows everything that has happened since the last time, and says whether there was anything. While an agent works,
    /// nobody may call this: it would take the new picture for the result of its click.
    pub fn settle(&mut self) -> bool {
        if let Some(mut fetch) = self.fetch.take_if(|fetch| fetch.ended.is_some())
            && let Some(result) = fetch.ended.take()
        {
            self.feedback = Some(result.map(|()| format!("{} is ready.", fetch.voice.name)));
            self.is_stale = true;
        }
        if let Some(program) = self.found.take() {
            self.speaker.piper.adopt(program);
            self.is_stale = true;
        }
        let is_stale = std::mem::take(&mut self.is_stale);
        if is_stale {
            self.look();
        }
        is_stale
    }

    /// Stops the download. If it had already ended, there is nothing to stop anymore.
    pub fn cancel(&mut self) {
        if let Some(fetch) = self.fetch.take_if(|fetch| fetch.ended.is_none()) {
            self.feedback = Some(Ok(format!("Stopped. The next click goes on with {} where it was.", fetch.voice.name)));
        }
    }

    pub fn remove(&mut self, voice: &Voice) {
        let result = self.speaker.piper.remove(voice);
        self.look();
        self.feedback = Some(result.map(|()| format!("{} was removed.", voice.name)));
    }
}
