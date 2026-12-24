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
/// Bei einer Rückfrage zählt ein einzelnes Wort erst nach so vielen stillen Rahmen (0,2 Sekunden).
const PAUSE: usize = 6;
/// Hands-free ist alles, was kürzer dauert (0,7 Sekunden), höchstens ein „Stopp“ und nie ein Auftrag.
const BRIEF: usize = 22;
/// So lange darf ein Blick auf den Satz rechnen. Danach hält der Agent an, ohne auf die Erkennung zu warten.
const LATE: Duration = Duration::from_secs(1);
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
    /// Lautstärke von 0 bis 1, nur solange jemand spricht
    Level(f32),
    /// Hands-free: Jemand fängt an oder hört auf zu sprechen.
    Hearing(bool),
    Loading(bool),
    /// Sofort anhalten. Der Text ist leer, wenn die Erkennung noch rechnet. Ein neuer Auftrag folgt als [`Event::Heard`].
    Interrupt(String),
    /// Ein fertiger Satz
    Heard(String),
    /// Zu kurz gesprochen für einen Auftrag. Oft ist das ein verhörtes „Stopp“.
    Brief(String),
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
        let (mut sum, mut count) = (0.0, 0);
        let heard = move |pcm: &[f32]| {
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
    /// Was der laufende Satz schon unterbrochen hat, und mit wie vielen Wörtern für „Stopp“
    interrupted: Option<(Busy, usize)>,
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
            let input =
                if wait == Duration::MAX { inputs.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { inputs.recv_timeout(wait) };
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
        let text = if talk.pcm.len() < SHORTEST { Some(String::new()) } else { self.transcribe(&talk.pcm) };
        match text {
            Some(text) if meaning(&text) != Meaning::Nothing => self.tell(Event::Heard(text)),
            Some(_) => self.tell(Event::NotUnderstood),
            None => {}
        }
    }

    /// Schaut in einen Satz, der noch läuft, solange er etwas unterbrechen könnte.
    fn glance(&mut self) {
        let length = self.segmenter.speech.len();
        let pause = self.backend.as_ref().map_or(Duration::ZERO, Backend::glance).as_millis() as usize * RATE as usize / 1000;
        if !self.segmenter.is_word() || self.busy == Busy::No || self.interrupted.is_some() || length < self.glanced + pause {
            return;
        }
        self.glanced = length;
        let pcm = self.segmenter.speech.clone();
        let (text, late) = self.transcribe_in_time(&pcm);
        let text = text.unwrap_or_default();
        let stop = words::is_stop(&text);
        let clear = match (self.busy, meaning(&text)) {
            (_, Meaning::Nothing) => false,
            // Jedes Wort hält den Agenten an, auch ein verhörtes oder halbes.
            (Busy::Agent, _) => true,
            (Busy::Asking, _) if words::is_answer(&text) => false,
            // Ein einzelnes Wort kann hier noch der Anfang einer Antwort sein.
            (Busy::Asking, meaning) => stop || meaning == Meaning::Command || self.segmenter.silent >= PAUSE,
            _ => stop,
        };
        if clear || late {
            self.interrupted = Some((self.busy, if stop { words::words(&text).len() } else { 0 }));
        }
        if clear && !late {
            self.tell(Event::Interrupt(text));
        }
    }

    /// Hält einen Agenten nach [`LATE`] an, wenn die Erkennung dann noch rechnet. Das meldet der zweite Wert.
    fn transcribe_in_time(&mut self, pcm: &[f32]) -> (Option<String>, bool) {
        if self.busy != Busy::Agent {
            return (self.transcribe(pcm), false);
        }
        let (done, waiting) = mpsc::channel::<()>();
        let events = self.events.clone();
        thread::scope(|scope| {
            let clock = scope.spawn(move || {
                let late = waiting.recv_timeout(LATE) == Err(RecvTimeoutError::Timeout);
                late && events.unbounded_send(Event::Interrupt(String::new())).is_ok()
            });
            let text = self.transcribe(pcm);
            drop(done);
            (text, clock.join().unwrap_or_default())
        })
    }

    fn finish_sentence(&mut self) {
        let interrupted = self.interrupted.take();
        let (busy, stop_words) = interrupted.unwrap_or((self.busy, 0));
        let brief = self.segmenter.spoken() < BRIEF;
        let pcm = std::mem::take(&mut self.segmenter.speech);
        if brief && interrupted.is_some() {
            return;
        }
        let Some(text) = self.transcribe(&pcm) else { return };
        let interrupt = |text: &str| {
            if interrupted.is_none() {
                self.tell(Event::Interrupt(text.into()));
            }
        };
        // War schon ein „Stopp“ zu hören, braucht ein Auftrag dahinter mehr als ein weiteres Wort. Sonst hat die
        // Erkennung nur dasselbe Wort beim zweiten Mal falsch verstanden („Hör auf“ als „Hüre rauf“).
        let only_stop = brief || stop_words > 0 && words::words(&text).len() < stop_words + 2;
        match (busy, meaning(&text)) {
            (_, Meaning::Nothing) => {}
            (Busy::No, _) => self.tell(if brief { Event::Brief(text) } else { Event::Heard(text) }),
            (Busy::Speaking, _) => {
                if words::is_stop(&text) {
                    interrupt(&text);
                }
            }
            (Busy::Asking, _) if words::is_answer(&text) => self.tell(Event::OnlyClicks),
            (_, Meaning::Command) if !only_stop => {
                interrupt(&text);
                self.tell(Event::Heard(text));
            }
            _ => interrupt(&text),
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
                    seen.push((frame, event));
                }
            }
        }
        seen
    }

    fn interrupt(text: &str) -> Event {
        Event::Interrupt(text.into())
    }

    fn heard(text: &str) -> Event {
        Event::Heard(text.into())
    }

    #[test]
    fn stop_interrupts_while_the_word_is_still_spoken() {
        let (mut e, mut s) = engine(Busy::Agent, &["Stopp", "sofort"]);
        let seen = say(&mut e, &mut s, 2);
        assert_eq!(seen.iter().map(|(_, event)| event.clone()).collect::<Vec<_>>(), [interrupt("Stopp")]);
        assert!(seen[0].0 < 10, "erst bei Rahmen {}", seen[0].0);
    }

    #[test]
    fn a_new_command_interrupts_first_and_arrives_in_full() {
        let (mut e, mut s) = engine(Busy::Agent, &["öffne", "lieber", "den", "Rechner"]);
        let seen = say(&mut e, &mut s, 4);
        assert_eq!(
            seen.iter().map(|(_, event)| event.clone()).collect::<Vec<_>>(),
            [interrupt("öffne"), heard("öffne lieber den Rechner")]
        );
        assert!(seen[0].0 < 10);
        // Die Oberfläche hat den Lauf beim ersten Ereignis beendet. Der Satz gehört trotzdem noch dazu.
        let (mut e, mut s) = engine(Busy::Agent, &["Stopp", "öffne", "den", "Rechner"]);
        for frame in 0..80 {
            if e.interrupted.is_some() {
                e.take(Input::Busy(Busy::No));
            }
            e.take(Input::Audio(vec![if frame < 40 { frame / 10 + 1 } else { 0 } as f32; FRAME]));
            e.glance();
        }
        let events: Vec<Event> = std::iter::from_fn(|| s.try_recv().ok()).filter(|event| matches!(event, Event::Interrupt(_))).collect();
        assert_eq!(events, [interrupt("Stopp")]);
    }

    #[test]
    fn a_misheard_word_stops_too() {
        let (mut e, mut s) = engine(Busy::Agent, &["Shop"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, interrupt("Shop"));
    }

    /// „Hör auf“ ist beim ersten Blick richtig, am Ende des Satzes aber falsch verstanden.
    #[test]
    fn a_stop_misheard_at_the_end_starts_nothing() {
        struct Fickle(usize, [&'static str; 2]);
        impl Transcriber for Fickle {
            fn transcribe(&mut self, _: &[f32], _: Language) -> Result<String, String> {
                self.0 += 1;
                Ok(self.1[usize::from(self.0 > 1)].into())
            }
        }
        for (texts, words) in [(["Hör auf", "Hüre rauf"], 1), (["Hör auf", "Hüre rauf"], 4), (["", "Habt ihr"], 1)] {
            let (mut e, mut s) = engine(Busy::Agent, &[]);
            e.speech = Some(Box::new(Fickle(0, texts)));
            let events: Vec<Event> = say(&mut e, &mut s, words).into_iter().map(|(_, event)| event).collect();
            assert_eq!(events.len(), 1, "{events:?}");
            assert!(matches!(events[0], Event::Interrupt(_)));
        }
        let (mut e, mut s) = engine(Busy::No, &["Habt"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, Event::Brief("Habt".into()));
    }

    #[test]
    fn a_slow_recognition_stops_the_agent_in_time() {
        struct Slow;
        impl Transcriber for Slow {
            fn transcribe(&mut self, _: &[f32], _: Language) -> Result<String, String> {
                thread::sleep(LATE + Duration::from_millis(300));
                Ok("öffne den Rechner".into())
            }
        }
        let (mut e, mut s) = engine(Busy::Agent, &[]);
        e.speech = Some(Box::new(Slow));
        let start = Instant::now();
        let events: Vec<Event> = say(&mut e, &mut s, 4).into_iter().map(|(_, event)| event).collect();
        // Einmal beim Blick und einmal am Ende gerechnet
        assert!(start.elapsed() < LATE * 3);
        assert_eq!(events, [interrupt(""), heard("öffne den Rechner")]);
    }

    #[test]
    fn a_yes_does_not_answer_the_question() {
        let (mut e, mut s) = engine(Busy::Asking, &["Ja"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, Event::OnlyClicks);
        let (mut e, mut s) = engine(Busy::Asking, &["Yeah", "eleven"]);
        assert_eq!(say(&mut e, &mut s, 2), [(41, Event::OnlyClicks)]);
        let (mut e, mut s) = engine(Busy::Asking, &["Nein"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, interrupt("Nein"));
    }

    #[test]
    fn own_voice_is_ignored_except_for_stop() {
        let (mut e, mut s) = engine(Busy::Speaking, &["The", "calculator", "is", "open"]);
        assert_eq!(say(&mut e, &mut s, 4), []);
        let (mut e, mut s) = engine(Busy::Speaking, &["Stop"]);
        assert_eq!(say(&mut e, &mut s, 1).last().unwrap().1, interrupt("Stop"));
    }

    #[test]
    fn idle_sentences_arrive_once() {
        let (mut e, mut s) = engine(Busy::No, &["öffne", "jetzt", "Firefox"]);
        let seen = say(&mut e, &mut s, 3);
        assert_eq!(seen.into_iter().map(|(_, event)| event).collect::<Vec<_>>(), [heard("öffne jetzt Firefox")]);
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
        assert_eq!(s.try_recv().unwrap(), heard("Rechner"));
        // Nur kurz angetippt
        e.take(Input::Talk(true));
        e.take(Input::Talk(false));
        (0..7).for_each(|_| e.take(Input::Audio(vec![0.0; FRAME])));
        assert_eq!((s.try_recv().unwrap(), s.try_recv().unwrap()), (Event::TalkOver, Event::NotUnderstood));
    }
}
