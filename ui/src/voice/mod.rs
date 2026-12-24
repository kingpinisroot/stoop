//! Sprachsteuerung: Mikrofon, Sprecherkennung und Spracherkennung in eigenen Threads.
//!
//! Ein laufender Agent wartet nie auf das Ende eines Satzes. Schon während jemand spricht, schaut die Erkennung
//! mehrmals je Sekunde auf das bisher Gesagte und meldet [`Event::Interrupt`], sobald es kein Geräusch mehr ist.

pub mod mic;
pub mod segment;
pub mod speak;
pub mod stt;
pub mod words;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use crate::{models, settings::Language};
use mic::{Mic, PATIENCE, RATE};
use segment::{Edge, FRAME, Segmenter};
use stt::{Backend, Transcriber};
use words::{Meaning, meaning};

/// Nach dem Loslassen der Sprechtaste gehört noch so viel Ton dazu, sonst fehlt die letzte Silbe.
const TAIL: usize = RATE as usize / 5;
/// Kürzer hat niemand etwas gesagt.
const SHORTEST: usize = RATE as usize * 2 / 5;
/// So lange hält die Sprechtaste höchstens.
const LONGEST: usize = RATE as usize * 60;
/// So viele stille Rahmen nach einem einzelnen Wort reichen, um es für ein „Stopp“ zu halten (0,2 Sekunden).
const PAUSE: usize = 6;
/// Danach gibt ein unbenutztes Modell seinen Speicher frei.
const UNLOAD: Duration = Duration::from_secs(300);

/// Was gerade passiert und wen Sprache deshalb unterbricht.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Busy {
    #[default]
    No,
    Agent,
    /// Der Agent wartet auf den Klick bei einer Rückfrage.
    Asking,
    /// Das Mikrofon hört die eigene Sprachausgabe mit.
    Speaking,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Der erste Ton ist da, ab jetzt geht nichts mehr verloren.
    Open,
    /// Lautstärke von 0 bis 1, nur solange jemand spricht
    Level(f32),
    /// Hands-free: Jemand fängt an oder hört auf zu sprechen.
    Hearing(bool),
    Loading(bool),
    /// Sofort anhalten. Mit `stop` war das schon alles, sonst folgt noch ein [`Event::Heard`].
    Interrupt { text: String, stop: bool },
    /// Ein fertiger Satz. `took` ist die Rechenzeit nach dem Ende des Satzes.
    Heard { text: String, pushed: bool, took: Duration },
    /// Die Aufnahme mit der Sprechtaste ist im Kasten.
    TalkOver,
    NotUnderstood,
    /// Jemand hat eine Rückfrage mit „Ja“ beantwortet. Das zählt nicht.
    OnlyClicks,
    Failed(String),
}

enum Input {
    Audio(Vec<f32>),
    Failed(String),
    /// Das Mikrofon wurde gerade geöffnet.
    Opened,
    Talk(bool),
    HandsFree(bool),
    Busy(Busy),
    Use(Option<Backend>, Language),
    Quit,
}

/// Der Griff für die Oberfläche. Das Mikrofon hängt direkt daran, damit es sofort aufgeht, auch wenn die
/// Erkennung noch rechnet oder ihr Modell lädt.
pub struct Voice {
    inputs: Sender<Input>,
    events: UnboundedSender<Event>,
    mic: Option<Mic>,
    /// Ob gerade die Lautstärke interessiert.
    meter: Arc<AtomicBool>,
    pressed: bool,
    hands_free: bool,
    engine: Option<JoinHandle<()>>,
}

impl Voice {
    pub fn new() -> (Self, UnboundedReceiver<Event>) {
        let (inputs, receiver) = mpsc::channel();
        let (events, stream) = unbounded();
        let meter = Arc::new(AtomicBool::new(false));
        let engine = Engine::new(events.clone(), meter.clone());
        let engine = thread::Builder::new().name("voice".into()).spawn(move || engine.run(&receiver));
        let engine = engine.inspect_err(|e| eprintln!("No thread for the speech recognition: {e}")).ok();
        (Self { inputs, events, mic: None, meter, pressed: false, hands_free: false, engine }, stream)
    }

    pub fn select(&self, backend: Option<Backend>, language: Language) {
        self.send(Input::Use(backend, language));
    }

    pub fn busy(&self, busy: Busy) {
        self.send(Input::Busy(busy));
    }

    /// Sprechtaste. Beim Loslassen bleibt das Mikrofon noch bis [`Event::TalkOver`] offen.
    pub fn talk(&mut self, pressed: bool) {
        self.pressed = pressed;
        if pressed {
            self.meter.store(true, Ordering::Relaxed);
            self.open();
        }
        self.send(Input::Talk(pressed));
    }

    /// Nach [`Event::TalkOver`]. Vielleicht ist die Taste schon wieder gedrückt.
    pub fn talk_over(&mut self) {
        if !self.pressed {
            self.meter.store(false, Ordering::Relaxed);
            self.close_unused();
        }
    }

    pub fn hands_free(&mut self, on: bool) {
        self.hands_free = on;
        self.send(Input::HandsFree(on));
        if on { self.open() } else { self.close_unused() }
    }

    /// Schließt das Mikrofon und vergisst alles, was noch nicht verarbeitet ist.
    pub fn off(&mut self) {
        (self.pressed, self.hands_free) = (false, false);
        self.meter.store(false, Ordering::Relaxed);
        self.mic = None;
        self.send(Input::HandsFree(false));
    }

    /// Wartet, bis beide Threads fertig sind. Rechnet beim Ende des Programms noch einer auf der Grafikkarte,
    /// räumt der Treiber ihm die Daten weg, und das Programm stürzt ab.
    pub fn close(&mut self) {
        let microphone = self.mic.take().and_then(|mut mic| mic.thread.take());
        self.send(Input::Quit);
        let start = Instant::now();
        for thread in [microphone, self.engine.take()].into_iter().flatten() {
            while !thread.is_finished() && start.elapsed() < Duration::from_secs(4) {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn close_unused(&mut self) {
        if !self.pressed && !self.hands_free {
            self.mic = None;
        }
    }

    fn open(&mut self) {
        if self.mic.is_some() {
            return;
        }
        self.send(Input::Opened);
        let (inputs, failed, events, meter) = (self.inputs.clone(), self.inputs.clone(), self.events.clone(), self.meter.clone());
        let (mut fresh, mut sum, mut count) = (true, 0.0, 0);
        let heard = move |pcm: &[f32]| {
            if std::mem::take(&mut fresh) {
                let _ = events.unbounded_send(Event::Open);
            }
            sum += pcm.iter().map(|sample| sample * sample).sum::<f32>();
            count += pcm.len();
            if count >= RATE as usize / 20 {
                if meter.load(Ordering::Relaxed) {
                    let _ = events.unbounded_send(Event::Level(loudness(sum / count as f32)));
                }
                (sum, count) = (0.0, 0);
            }
            let _ = inputs.send(Input::Audio(pcm.into()));
        };
        self.mic = Some(Mic::open(heard, move |why| drop(failed.send(Input::Failed(why)))));
    }

    fn send(&self, input: Input) {
        let _ = self.inputs.send(input);
    }
}

/// Von -50 dB bis -10 dB, so wie das Ohr es hört.
fn loudness(power: f32) -> f32 {
    ((10.0 * power.max(1e-9).log10() + 50.0) / 40.0).clamp(0.0, 1.0)
}

struct Talk {
    pcm: Vec<f32>,
    /// Nach dem Loslassen: bei so vielen Werten ist Schluss.
    end: usize,
}

struct Engine {
    events: UnboundedSender<Event>,
    meter: Arc<AtomicBool>,
    backend: Option<Backend>,
    language: Language,
    speech: Option<Box<dyn Transcriber>>,
    ears: Option<Ears>,
    busy: Busy,
    hands_free: bool,
    talk: Option<Talk>,
    segmenter: Segmenter,
    /// Ton, der noch keinen ganzen Rahmen füllt
    rest: Vec<f32>,
    /// Was der laufende Satz schon unterbrochen hat
    interrupted: Option<Busy>,
    /// Länge des Satzes beim letzten Blick darauf
    glanced: usize,
    opened: Option<Instant>,
    /// Mit `STOOP_TRACE=1` steht jede Erkennung im Terminal.
    trace: bool,
}

/// Die Sprecherkennung. Tests ersetzen sie durch eine einfache Funktion.
type Ears = Box<dyn FnMut(&[f32]) -> f32 + Send>;

impl Engine {
    fn new(events: UnboundedSender<Event>, meter: Arc<AtomicBool>) -> Self {
        Self {
            events,
            meter,
            backend: None,
            language: Language::Auto,
            speech: None,
            ears: None,
            busy: Busy::No,
            hands_free: false,
            talk: None,
            segmenter: Segmenter::default(),
            rest: Vec::new(),
            interrupted: None,
            glanced: 0,
            opened: None,
            trace: std::env::var_os("STOOP_TRACE").is_some(),
        }
    }

    fn run(mut self, inputs: &Receiver<Input>) {
        loop {
            let wait = match (self.opened, &self.speech) {
                (Some(at), _) => PATIENCE.saturating_sub(at.elapsed()),
                (None, Some(_)) if !self.hands_free && self.talk.is_none() => UNLOAD,
                _ => Duration::MAX,
            };
            // `recv_timeout` verträgt keine unendliche Dauer.
            let input = if wait == Duration::MAX { inputs.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { inputs.recv_timeout(wait) };
            match input {
                Ok(Input::Quit) => return,
                Ok(input) => self.take(input),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) if self.opened.take().is_some() => {
                    self.tell(Event::Failed("There is no sound from the microphone".into()));
                }
                Err(RecvTimeoutError::Timeout) => (self.speech, self.ears) = (None, None),
            }
            // Erst aufholen, dann rechnen.
            while let Ok(input) = inputs.try_recv() {
                if matches!(input, Input::Quit) {
                    return;
                }
                self.take(input);
            }
            self.glance();
        }
    }

    fn tell(&self, event: Event) {
        let _ = self.events.unbounded_send(event);
    }

    fn take(&mut self, input: Input) {
        match input {
            Input::Audio(pcm) => self.audio(&pcm),
            Input::Failed(why) => {
                self.opened = None;
                self.tell(Event::Failed(why));
            }
            Input::Opened => self.opened = Some(Instant::now()),
            Input::Talk(true) => {
                self.talk = Some(Talk { pcm: Vec::new(), end: LONGEST });
                self.forget_sentence();
                self.prepare();
            }
            Input::Talk(false) => match &mut self.talk {
                Some(talk) => talk.end = (talk.pcm.len() + TAIL).min(LONGEST),
                // Die Aufnahme war schon voll.
                None => self.tell(Event::TalkOver),
            },
            Input::HandsFree(on) => {
                self.hands_free = on;
                self.forget_sentence();
                if on {
                    self.prepare();
                } else if self.talk.take().is_some() || self.opened.take().is_some() {
                    self.tell(Event::TalkOver);
                }
            }
            Input::Busy(busy) => self.busy = busy,
            Input::Quit => {}
            Input::Use(backend, language) => {
                self.language = language;
                if self.backend != backend {
                    (self.backend, self.speech) = (backend, None);
                    if self.hands_free {
                        self.prepare();
                    }
                }
            }
        }
    }

    fn forget_sentence(&mut self) {
        if self.segmenter.active {
            self.hearing(false);
        }
        self.segmenter.reset();
        self.rest.clear();
        self.interrupted = None;
    }

    /// Lädt die Modelle, solange noch niemand auf sie wartet.
    fn prepare(&mut self) {
        let mut done = Ok(());
        if self.speech.is_none()
            && let Some(backend) = &self.backend
        {
            self.tell(Event::Loading(true));
            done = backend.load().map(|speech| self.speech = Some(speech));
            self.tell(Event::Loading(false));
        }
        #[cfg(feature = "local-stt")]
        if self.hands_free && self.ears.is_none() {
            done = done.and(stt::local::Vad::load(&models::VAD).map(|mut vad| {
                self.ears = Some(Box::new(move |frame: &[f32]| vad.probability(frame)));
            }));
        }
        if let Err(why) = done {
            self.tell(Event::Failed(why));
        }
    }

    fn audio(&mut self, pcm: &[f32]) {
        self.opened = None;
        if let Some(talk) = &mut self.talk {
            talk.pcm.extend(pcm);
            if talk.pcm.len() >= talk.end {
                self.finish_talk();
            }
            return;
        }
        if !self.hands_free {
            return;
        }
        self.rest.extend(pcm);
        let rest = std::mem::take(&mut self.rest);
        let frames = rest.chunks_exact(FRAME);
        self.rest = frames.remainder().into();
        for frame in frames {
            let Some(ears) = &mut self.ears else { return };
            let probability = ears(frame);
            match self.segmenter.push(frame, probability) {
                None => {}
                Some(Edge::Start) => {
                    self.glanced = self.segmenter.speech.len();
                    self.hearing(true);
                }
                Some(Edge::Noise) => {
                    self.interrupted = None;
                    self.hearing(false);
                }
                Some(Edge::End) => {
                    self.hearing(false);
                    self.finish_sentence();
                }
            }
        }
    }

    fn hearing(&self, on: bool) {
        self.meter.store(on, Ordering::Relaxed);
        self.tell(Event::Hearing(on));
    }

    fn transcribe(&mut self, pcm: &[f32]) -> Option<String> {
        let speech = self.speech.as_mut()?;
        let start = Instant::now();
        let result = speech.transcribe(pcm, self.language);
        if self.trace {
            eprintln!("[voice] {} ms of sound in {} ms: {result:?}", pcm.len() * 1000 / RATE as usize, start.elapsed().as_millis());
        }
        match result {
            Ok(text) => Some(text),
            Err(why) => {
                self.tell(Event::Failed(why));
                None
            }
        }
    }

    fn finish_talk(&mut self) {
        let Some(talk) = self.talk.take() else { return };
        self.tell(Event::TalkOver);
        let start = Instant::now();
        let text = if talk.pcm.len() < SHORTEST { Some(String::new()) } else { self.transcribe(&talk.pcm) };
        match text {
            Some(text) if meaning(&text) != Meaning::Nothing => self.tell(Event::Heard { text, pushed: true, took: start.elapsed() }),
            Some(_) => self.tell(Event::NotUnderstood),
            None => {}
        }
    }

    /// Schaut in einen Satz, der noch läuft, solange er etwas unterbrechen könnte.
    fn glance(&mut self) {
        let length = self.segmenter.speech.len();
        let pause = self.backend.as_ref().map_or(Duration::ZERO, Backend::glance).as_millis() as usize * RATE as usize / 1000;
        if !self.segmenter.active || self.busy == Busy::No || self.interrupted.is_some() || length < self.glanced + pause {
            return;
        }
        self.glanced = length;
        let pcm = self.segmenter.speech.clone();
        let Some(text) = self.transcribe(&pcm) else { return };
        if self.busy == Busy::Asking && words::is_answer(&text) {
            return;
        }
        let stop = words::is_stop(&text);
        let meaning = meaning(&text);
        // Ein einzelnes anderes Wort kann noch der Anfang von allem sein, deshalb zählt es erst nach einer kleinen Pause.
        let word = meaning == Meaning::Stop && self.segmenter.silent >= PAUSE;
        if stop || self.busy != Busy::Speaking && (word || meaning == Meaning::Command) {
            self.interrupted = Some(self.busy);
            self.tell(Event::Interrupt { text, stop: stop || word });
        }
    }

    fn finish_sentence(&mut self) {
        let interrupted = self.interrupted.take();
        let busy = interrupted.unwrap_or(self.busy);
        let start = Instant::now();
        let pcm = std::mem::take(&mut self.segmenter.speech);
        let Some(text) = self.transcribe(&pcm) else { return };
        let interrupt = |text: &str, stop| {
            if interrupted.is_none() {
                self.tell(Event::Interrupt { text: text.into(), stop });
            }
        };
        match (busy, meaning(&text)) {
            (_, Meaning::Nothing) => {}
            (Busy::No, _) => self.tell(Event::Heard { text, pushed: false, took: start.elapsed() }),
            (Busy::Speaking, _) => {
                if words::is_stop(&text) {
                    interrupt(&text, true);
                }
            }
            (Busy::Asking, _) if words::is_answer(&text) => self.tell(Event::OnlyClicks),
            (_, Meaning::Command) => {
                interrupt(&text, false);
                self.tell(Event::Heard { text, pushed: false, took: start.elapsed() });
            }
            _ => interrupt(&text, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Statt Ton: Der erste Wert jedes Rahmens ist die Nummer des Worts, 0 ist Stille.
    struct Script(&'static [&'static str]);

    impl Transcriber for Script {
        fn transcribe(&mut self, pcm: &[f32], _: Language) -> Result<String, String> {
            let mut words: Vec<&str> = Vec::new();
            let mut last = 0;
            for frame in pcm.chunks(FRAME) {
                let word = frame[0] as usize;
                if word != last && word > 0 {
                    words.push(self.0[word - 1]);
                }
                last = word;
            }
            Ok(words.join(" "))
        }
    }

    fn engine(busy: Busy, script: &'static [&'static str]) -> (Engine, UnboundedReceiver<Event>) {
        let (events, stream) = unbounded();
        let mut engine = Engine::new(events, Arc::default());
        engine.speech = Some(Box::new(Script(script)));
        engine.ears = Some(Box::new(|frame: &[f32]| f32::from(frame[0] > 0.0)));
        (engine.hands_free, engine.busy) = (true, busy);
        (engine, stream)
    }

    /// Spricht jedes Wort zehn Rahmen lang und danach eine Sekunde nichts.
    fn say(engine: &mut Engine, stream: &mut UnboundedReceiver<Event>, words: usize) -> Vec<(usize, Event)> {
        let mut seen = Vec::new();
        for frame in 0..words * 10 + 32 {
            let word = if frame < words * 10 { frame / 10 + 1 } else { 0 };
            engine.take(Input::Audio(vec![word as f32; FRAME]));
            engine.glance();
            while let Ok(event) = stream.try_recv() {
                if !matches!(event, Event::Hearing(_)) {
                    // Rechenzeit ist hier ohne Bedeutung.
                    let event = if let Event::Heard { text, pushed, .. } = event { Event::Heard { text, pushed, took: Duration::ZERO } } else { event };
                    seen.push((frame, event));
                }
            }
        }
        seen
    }

    fn interrupt(text: &str, stop: bool) -> Event {
        Event::Interrupt { text: text.into(), stop }
    }

    fn heard(text: &str) -> Event {
        Event::Heard { text: text.into(), pushed: false, took: Duration::ZERO }
    }

    #[test]
    fn stop_interrupts_while_the_word_is_still_spoken() {
        let (mut e, mut s) = engine(Busy::Agent, &["Stopp", "sofort"]);
        let seen = say(&mut e, &mut s, 2);
        assert_eq!(seen.iter().map(|(_, event)| event.clone()).collect::<Vec<_>>(), [interrupt("Stopp", true)]);
        assert!(seen[0].0 < 10, "erst bei Rahmen {}", seen[0].0);
    }

    #[test]
    fn a_new_command_interrupts_first_and_arrives_in_full() {
        let (mut e, mut s) = engine(Busy::Agent, &["öffne", "lieber", "den", "Rechner"]);
        let seen = say(&mut e, &mut s, 4);
        assert_eq!(seen.iter().map(|(_, event)| event.clone()).collect::<Vec<_>>(), [interrupt("öffne lieber", false), heard("öffne lieber den Rechner")]);
        assert!(seen[0].0 < 20);
        // Die Oberfläche hat den Lauf beim ersten Ereignis beendet. Der Satz gehört trotzdem noch dazu.
        let (mut e, mut s) = engine(Busy::Agent, &["Stopp", "öffne", "den", "Rechner"]);
        for frame in 0..80 {
            if e.interrupted.is_some() {
                e.take(Input::Busy(Busy::No));
            }
            e.take(Input::Audio(vec![if frame < 40 { frame / 10 + 1 } else { 0 } as f32; FRAME]));
            e.glance();
        }
        let events: Vec<Event> = std::iter::from_fn(|| s.try_recv().ok()).filter(|event| matches!(event, Event::Interrupt { .. })).collect();
        assert_eq!(events, [interrupt("Stopp", true)]);
    }

    #[test]
    fn a_misheard_word_stops_too() {
        let (mut e, mut s) = engine(Busy::Agent, &["Shop"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, interrupt("Shop", true));
    }

    #[test]
    fn a_yes_does_not_answer_the_question() {
        let (mut e, mut s) = engine(Busy::Asking, &["Ja"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, Event::OnlyClicks);
        let (mut e, mut s) = engine(Busy::Asking, &["Yeah", "eleven"]);
        assert_eq!(say(&mut e, &mut s, 2), [(41, Event::OnlyClicks)]);
        let (mut e, mut s) = engine(Busy::Asking, &["Nein"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, interrupt("Nein", true));
    }

    #[test]
    fn own_voice_is_ignored_except_for_stop() {
        let (mut e, mut s) = engine(Busy::Speaking, &["The", "calculator", "is", "open"]);
        assert_eq!(say(&mut e, &mut s, 4), []);
        let (mut e, mut s) = engine(Busy::Speaking, &["Stop"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, interrupt("Stop", true));
    }

    #[test]
    fn idle_sentences_arrive_once() {
        let (mut e, mut s) = engine(Busy::No, &["öffne", "Firefox"]);
        let seen = say(&mut e, &mut s, 2);
        assert_eq!(seen.into_iter().map(|(_, event)| event).collect::<Vec<_>>(), [heard("öffne Firefox")]);
    }

    #[test]
    fn push_to_talk_keeps_the_last_syllable() {
        let (mut e, mut s) = engine(Busy::No, &["Rechner"]);
        e.hands_free = false;
        e.take(Input::Talk(true));
        (0..14).for_each(|_| e.take(Input::Audio(vec![1.0; FRAME])));
        e.take(Input::Talk(false));
        assert!(s.try_recv().is_err());
        (0..7).for_each(|_| e.take(Input::Audio(vec![0.0; FRAME])));
        assert_eq!(s.try_recv().unwrap(), Event::TalkOver);
        assert!(matches!(s.try_recv().unwrap(), Event::Heard { text, pushed: true, .. } if text == "Rechner"));
        // Nur kurz angetippt
        e.take(Input::Talk(true));
        e.take(Input::Talk(false));
        (0..7).for_each(|_| e.take(Input::Audio(vec![0.0; FRAME])));
        assert_eq!((s.try_recv().unwrap(), s.try_recv().unwrap()), (Event::TalkOver, Event::NotUnderstood));
    }
}
