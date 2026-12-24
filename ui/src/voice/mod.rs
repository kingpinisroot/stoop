//! Sprachsteuerung: Mikrofon, Sprecherkennung und Spracherkennung in eigenen Threads.
//!
//! Hands-free gilt nur, was mit dem Namen „Stoop“ beginnt. Ein laufender Agent wartet dabei nie auf das Ende eines
//! Satzes: Schon während jemand spricht, schaut die Erkennung mehrmals je Sekunde auf das bisher Gesagte und meldet
//! ein „Stopp“ sofort, auch ohne den Namen davor.

pub mod mic;
pub mod segment;
pub mod speak;
pub mod stt;
pub mod words;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use crate::settings::Language;
use mic::{Mic, PATIENCE, RATE};
use segment::{Edge, FRAME, Segmenter};
use stt::{Backend, Transcriber};
use words::{Meaning, after_name, meaning};

/// Nach dem Loslassen der Sprechtaste gehört noch so viel Ton dazu, sonst fehlt die letzte Silbe.
const TAIL: usize = RATE as usize / 5;
/// Kürzer hat niemand etwas gesagt.
const SHORTEST: usize = RATE as usize * 2 / 5;
/// So lange hält die Sprechtaste höchstens.
const LONGEST: usize = RATE as usize * 60;
/// Beginnt der Ton mitten im Laut, verschluckt die Erkennung das erste Wort. Mit so viel Stille davor seltener.
const LEAD: usize = RATE as usize * 3 / 10;
/// Der Name steht am Anfang. Weiter als 2,5 Sekunden schaut niemand danach.
const WINDOW: usize = 78 * FRAME;
/// Seltener schaut die Erkennung hin, wenn nichts läuft oder jemand schon so viele Werte lang über etwas anderes
/// spricht (1,5 Sekunden). Sonst rechnete die Grafikkarte neben jedem Gespräch dauernd mit.
const CALM: Duration = Duration::from_millis(400);
const CHATTER: usize = RATE as usize * 3 / 2;
/// Ein Satz, der jemand anderem gilt, ist nach 0,3 Sekunden Stille vorbei. Der nächste könnte mit dem Namen beginnen.
const APART: usize = 10;
/// Ein Auftrag darf kleine Pausen haben. Nach 0,6 Sekunden steht fest, ob er mitten im Satz hängt.
const CHECK: usize = 18;
const PATIENT: usize = 28;
const UNFINISHED: usize = 60;
/// Nach dem Namen allein ist so lange Zeit für den Auftrag (8 Sekunden).
const ATTENTIVE: usize = 250;
/// Ein einzelnes Wort ohne den Namen zählt nur, wenn es für sich steht: so viele stille Rahmen davor …
const ALONE: usize = 22;
/// … und so viele danach.
const PAUSE: usize = 6;
/// Was höchstens so lange dauert (0,7 Sekunden), kann ein verhörtes „Stopp“ sein.
const BRIEF: usize = 22;
/// So lange darf ein Blick auf den Satz rechnen. Danach hält der Agent inne, ohne auf die Erkennung zu warten.
const LATE: Duration = Duration::from_secs(1);
/// Ein offenes Mikrofon liefert auch Stille. Kommt so lange gar nichts, ist es weg.
const DEAF: Duration = Duration::from_secs(3);
/// Danach gibt ein unbenutztes Modell seinen Speicher frei.
const UNLOAD: Duration = Duration::from_secs(300);

/// Was gerade passiert. Davon hängt ab, welche Wörter ohne den Namen zählen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Busy {
    #[default]
    No,
    Agent,
    /// Der Agent wartet auf den Klick bei einer Rückfrage.
    Asking,
    /// Alles ruht, bis jemand „Weiter“ sagt.
    Paused,
    /// Das Mikrofon hört die eigene Sprachausgabe mit.
    Speaking,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Das Mikrofon liefert Ton.
    Live,
    /// Lautstärke von 0 bis 1, nur solange jemand mit stoop spricht
    Level(f32),
    /// Hands-free: Der Name ist gefallen, oder der Satz danach ist zu Ende.
    Hearing(bool),
    /// Die Erkennung kommt nicht nach. Bis klar ist, ob das ein „Stopp“ war, soll der Agent ruhen.
    Late(bool),
    Loading(bool),
    /// Sofort anhalten. Was danach noch gesagt wird, gehört nicht mehr dazu.
    Interrupt(String),
    Pause,
    Resume,
    /// Ein fertiger Auftrag, ohne den Namen
    Heard(String),
    /// Die Aufnahme mit der Sprechtaste ist im Kasten. Ob noch eine Antwort der Erkennung folgt, steht dabei.
    TalkOver(bool),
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
    Prepare,
    /// Alles vergessen, was bis hierhin gesagt wurde.
    Forget,
    Busy(Busy),
    Use(Option<Backend>, Language),
}

/// Der Griff für die Oberfläche. Das Mikrofon hängt direkt daran, damit es sofort aufgeht, auch wenn die
/// Erkennung noch rechnet oder ihr Modell lädt.
pub struct Voice {
    inputs: Sender<Input>,
    events: UnboundedSender<Event>,
    mic: Option<Mic>,
    /// Ob gerade die Lautstärke interessiert.
    meter: Arc<AtomicBool>,
    /// So viele [`Input::Forget`] sind noch unterwegs. Bis dahin zählt nichts Verstandenes.
    forgetting: Arc<AtomicUsize>,
    pressed: bool,
    hands_free: bool,
}

impl Voice {
    pub fn new() -> (Self, UnboundedReceiver<Event>) {
        let (inputs, receiver) = mpsc::channel();
        let (events, stream) = unbounded();
        let (meter, forgetting) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let engine = Engine::new(events.clone(), meter.clone(), forgetting.clone());
        if let Err(e) = thread::Builder::new().name("voice".into()).spawn(move || engine.run(&receiver)) {
            eprintln!("No thread for the speech recognition: {e}");
        }
        (Self { inputs, events, mic: None, meter, forgetting, pressed: false, hands_free: false }, stream)
    }

    pub fn select(&self, backend: Option<Backend>, language: Language) {
        self.send(Input::Use(backend, language));
    }

    /// Lädt das Modell schon vor dem ersten Satz. Beim allerersten Mal braucht die Grafikkarte dafür einige Sekunden.
    pub fn prepare(&self) {
        self.send(Input::Prepare);
    }

    pub fn busy(&self, busy: Busy) {
        self.send(Input::Busy(busy));
    }

    /// Verwirft, was gerade gesagt wird oder noch in der Erkennung steckt. Das Mikrofon bleibt, wie es ist.
    pub fn forget(&self) {
        self.forgetting.fetch_add(1, Ordering::Relaxed);
        self.send(Input::Forget);
    }

    /// Sprechtaste. Beim Loslassen bleibt das Mikrofon noch bis [`Event::TalkOver`] offen. War es schon vorher offen,
    /// liefert der Druck `true`. Sonst folgt [`Event::Live`], sobald wirklich Ton kommt.
    pub fn talk(&mut self, pressed: bool) -> bool {
        self.pressed = pressed;
        let open = self.mic.is_some();
        if pressed {
            self.meter.store(true, Ordering::Relaxed);
            self.open();
        }
        self.send(Input::Talk(pressed));
        open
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
        self.forget();
        self.send(Input::HandsFree(false));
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
    /// So viel davon ist Vorlauf.
    lead: usize,
    /// Nach dem Loslassen: bei so vielen Werten ist Schluss.
    end: usize,
}

/// Wem der laufende Satz gilt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sentence {
    #[default]
    Unknown,
    Mine,
    Other,
}

struct Engine {
    events: UnboundedSender<Event>,
    meter: Arc<AtomicBool>,
    forgetting: Arc<AtomicUsize>,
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
    sentence: Sentence,
    /// Ob der Name so deutlich fiel, dass er auch ohne den fertigen Text gilt.
    sure: bool,
    /// Der laufende Satz hat schon etwas bewirkt. Danach zählt darin nur noch ein klares „Stopp“.
    obeyed: bool,
    /// Der laufende Satz begann nach einer Pause.
    alone: bool,
    /// Stille Rahmen seit dem letzten Satz
    quiet: usize,
    /// So viele stille Rahmen lang gilt der nächste Satz auch ohne den Namen.
    attentive: usize,
    /// Ob [`Event::Hearing`] gerade an ist
    hearing: bool,
    /// Der Text des eigenen Satzes bis zu seiner letzten Pause
    draft: Option<String>,
    /// Länge des Satzes beim letzten Blick darauf
    glanced: usize,
    /// Der letzte Blick fiel schon in die Stille danach. Bis zum nächsten Laut käme immer dasselbe heraus.
    settled: bool,
    opened: Option<Instant>,
    /// Mit `STOOP_TRACE=1` steht jede Erkennung im Terminal.
    trace: bool,
}

/// Die Sprecherkennung. Tests ersetzen sie durch eine einfache Funktion.
type Ears = Box<dyn FnMut(&[f32]) -> f32 + Send>;

impl Engine {
    fn new(events: UnboundedSender<Event>, meter: Arc<AtomicBool>, forgetting: Arc<AtomicUsize>) -> Self {
        Self {
            events,
            meter,
            forgetting,
            backend: None,
            language: Language::Auto,
            speech: None,
            ears: None,
            busy: Busy::No,
            hands_free: false,
            talk: None,
            segmenter: Segmenter::default(),
            rest: Vec::new(),
            sentence: Sentence::Unknown,
            sure: false,
            obeyed: false,
            alone: false,
            quiet: ALONE,
            attentive: 0,
            hearing: false,
            draft: None,
            glanced: 0,
            settled: false,
            opened: None,
            trace: std::env::var_os("STOOP_TRACE").is_some(),
        }
    }

    fn run(mut self, inputs: &Receiver<Input>) {
        loop {
            let wait = match (self.opened, &self.speech) {
                (Some(at), _) => PATIENCE.saturating_sub(at.elapsed()),
                _ if self.hands_free => DEAF,
                (None, Some(_)) if self.talk.is_none() => UNLOAD,
                _ => Duration::MAX,
            };
            // `recv_timeout` verträgt keine unendliche Dauer.
            let input =
                if wait == Duration::MAX { inputs.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { inputs.recv_timeout(wait) };
            match input {
                Ok(input) => self.take(input),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) if self.opened.take().is_some() || self.hands_free => {
                    self.hands_free = false;
                    self.tell(Event::Failed("There is no sound from the microphone".into()));
                }
                Err(RecvTimeoutError::Timeout) => (self.speech, self.ears) = (None, None),
            }
            // Erst aufholen, dann rechnen.
            while let Ok(input) = inputs.try_recv() {
                self.take(input);
            }
            self.glance();
        }
    }

    fn tell(&self, event: Event) {
        let result = matches!(event, Event::Heard(_) | Event::Interrupt(_) | Event::Pause | Event::Resume | Event::NotUnderstood);
        if !result || self.forgetting.load(Ordering::Relaxed) == 0 {
            let _ = self.events.unbounded_send(event);
        }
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
                // Bei offenem Mikrofon ist der Anfang schon da, auch wenn der Finger später kommt als das Wort.
                let mut pcm = if self.hands_free { self.segmenter.recent() } else { Vec::new() };
                pcm.append(&mut self.rest);
                self.talk = Some(Talk { lead: pcm.len(), end: LONGEST + pcm.len(), pcm });
                self.forget_sentence();
                self.prepare();
            }
            Input::Talk(false) => match &mut self.talk {
                Some(talk) => talk.end = talk.end.min(talk.pcm.len() + TAIL),
                // Die Aufnahme war schon voll oder ist vergessen.
                None => self.tell(Event::TalkOver(false)),
            },
            Input::HandsFree(on) => {
                self.hands_free = on;
                self.forget_sentence();
                if on {
                    self.prepare();
                } else if self.talk.take().is_some() || self.opened.take().is_some() {
                    self.tell(Event::TalkOver(false));
                }
            }
            Input::Prepare => self.prepare(),
            Input::Forget => {
                self.forgetting.fetch_sub(1, Ordering::Relaxed);
                self.forget_sentence();
                self.talk = None;
                // Vielleicht hat die Oberfläche inzwischen gelesen, dass noch ein Text folgt.
                self.tell(Event::TalkOver(false));
            }
            Input::Busy(busy) => {
                // Beginnt ein Agent mitten in einem Gespräch, muss ein „Stopp“ darin trotzdem zählen.
                if self.busy == Busy::No && self.sentence == Sentence::Other {
                    (self.sentence, self.obeyed) = (Sentence::Unknown, true);
                }
                self.busy = busy;
            }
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

    /// Was noch folgt, bis der Satz zu Ende ist, zählt nur, wenn es selbst mit dem Namen beginnt.
    fn forget_sentence(&mut self) {
        self.segmenter.reset();
        self.rest.clear();
        (self.sentence, self.draft, self.attentive, self.quiet) = (Sentence::Unknown, None, 0, 0);
        self.attention(false);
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
            done = done.and(stt::local::Vad::load(&crate::models::VAD).map(|mut vad| {
                self.ears = Some(Box::new(move |frame: &[f32]| vad.probability(frame)));
            }));
        }
        if let Err(why) = done {
            self.tell(Event::Failed(why));
        }
    }

    fn audio(&mut self, pcm: &[f32]) {
        // Ein Gerät, das gerade aufwacht, liefert zuerst Nullen. Ein stummgeschaltetes liefert nichts anderes.
        if let Some(at) = self.opened
            && (pcm.iter().any(|sample| *sample != 0.0) || at.elapsed() > Duration::from_millis(500))
        {
            self.opened = None;
            self.tell(Event::Live);
            if self.trace {
                eprintln!("[voice] first sound {} ms after opening the microphone", at.elapsed().as_millis());
            }
        }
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
        let (frames, remainder) = rest.as_chunks::<FRAME>();
        self.rest = remainder.into();
        for frame in frames {
            let Some(ears) = &mut self.ears else { return };
            let probability = ears(frame);
            let patience = self.patience();
            match self.segmenter.push(frame, probability, patience) {
                None if self.segmenter.active => {
                    if self.segmenter.silent == 0 {
                        (self.draft, self.settled) = (None, false);
                    }
                }
                None => self.wait_for_more(),
                Some(Edge::Start) => {
                    self.sure = self.attentive > 0;
                    self.sentence = if self.sure { Sentence::Mine } else { Sentence::Unknown };
                    self.alone = std::mem::take(&mut self.quiet) >= ALONE;
                    (self.glanced, self.settled, self.obeyed, self.draft) = (self.segmenter.speech.len(), false, false, None);
                }
                Some(Edge::Noise) => {
                    self.quiet = self.segmenter.silent;
                    if self.attentive == 0 {
                        self.attention(false);
                    }
                }
                Some(Edge::End) => {
                    self.finish_sentence();
                    self.quiet = self.segmenter.silent;
                }
            }
        }
    }

    /// Ein stiller Rahmen zwischen zwei Sätzen
    fn wait_for_more(&mut self) {
        self.quiet += 1;
        if self.attentive > 0 {
            self.attentive -= 1;
            if self.attentive == 0 {
                self.attention(false);
            }
        }
    }

    /// Nach so vielen stillen Rahmen ist der laufende Satz zu Ende.
    fn patience(&self) -> usize {
        let draft = self.draft.as_deref().map(|text| after_name(text).unwrap_or(text));
        match (self.sentence, draft) {
            // Anhalten, Pause und Weiter brauchen keine Bedenkzeit.
            (Sentence::Mine, Some(text)) if words::is_stop(text) || matches!(meaning(text), Meaning::Pause | Meaning::Resume) => CHECK,
            (Sentence::Mine, Some(text)) if words::is_unfinished(text) => UNFINISHED,
            (Sentence::Mine, _) => PATIENT,
            // „Also … ich glaube“ ist kein verhörtes „Stopp“.
            (Sentence::Unknown, _) if self.alone && self.busy != Busy::No && self.segmenter.spoken() < BRIEF => ALONE,
            _ => APART,
        }
    }

    /// Ob stoop gerade gemeint ist.
    fn attention(&mut self, on: bool) {
        if self.hearing != on {
            self.hearing = on;
            self.meter.store(on, Ordering::Relaxed);
            self.tell(Event::Hearing(on));
        }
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
        let is_wanted = self.forgetting.load(Ordering::Relaxed) == 0;
        self.tell(Event::TalkOver(is_wanted));
        if !is_wanted {
            return;
        }
        let mut pcm: Vec<f32> = (talk.lead..LEAD).map(|n| (n as f32 * 1.7).sin() * 0.0005).collect();
        let text = if talk.pcm.len() - talk.lead < SHORTEST {
            Some(String::new())
        } else {
            pcm.extend(talk.pcm);
            self.transcribe(&pcm)
        };
        match text {
            // Der Grund ist schon gemeldet.
            None => self.tell(Event::TalkOver(false)),
            Some(text) if self.obey(after_name(&text).unwrap_or(&text)) => {}
            Some(_) => self.tell(Event::NotUnderstood),
        }
    }

    /// Schaut in einen Satz, der noch läuft: ob er mit dem Namen beginnt und ob er etwas anhalten soll.
    fn glance(&mut self) {
        let length = self.segmenter.speech.len();
        let often = self.backend.as_ref().map_or(Duration::ZERO, Backend::glance);
        let is_calm = self.busy == Busy::No || self.sentence == Sentence::Unknown && length > CHATTER + segment::BEFORE * FRAME;
        let pause = if is_calm { often.max(CALM) } else { often }.as_millis() as usize * RATE as usize / 1000;
        let is_due = length >= self.glanced + pause && !self.settled;
        match self.sentence {
            _ if !self.segmenter.is_word() => {}
            Sentence::Other => {}
            Sentence::Mine if self.segmenter.silent >= CHECK => {
                if self.draft.is_none() {
                    let pcm = self.segmenter.speech.clone();
                    self.draft = self.transcribe(&pcm);
                }
            }
            // „Stoop, stopp“ wartet nicht auf das Ende des Satzes, und was dahinter kommt, gehört nicht mehr dazu.
            Sentence::Mine if is_due && length <= WINDOW && matches!(self.busy, Busy::Agent | Busy::Asking) => {
                (self.glanced, self.settled) = (length, self.segmenter.silent >= PAUSE);
                let pcm = self.segmenter.speech.clone();
                let text = self.transcribe(&pcm).unwrap_or_default();
                let text = after_name(&text).unwrap_or(&text);
                if words::is_urgent(text) {
                    self.tell(Event::Interrupt(text.into()));
                    (self.sentence, self.attentive) = (Sentence::Other, 0);
                    self.attention(false);
                }
            }
            Sentence::Mine => {}
            Sentence::Unknown if self.busy == Busy::No && length > WINDOW => self.sentence = Sentence::Other,
            Sentence::Unknown if !is_due => {}
            Sentence::Unknown => {
                (self.glanced, self.settled) = (length, self.segmenter.silent >= PAUSE);
                let pcm = self.segmenter.speech[length.saturating_sub(WINDOW)..].to_vec();
                let (text, late) = self.transcribe_in_time(&pcm);
                let text = text.unwrap_or_default();
                if length <= WINDOW && !self.obeyed && after_name(&text).is_some() {
                    (self.sentence, self.sure) = (Sentence::Mine, words::is_clear_name(&text));
                    self.attention(true);
                } else {
                    self.overhear(&text, false);
                }
                if late {
                    self.tell(Event::Late(false));
                }
            }
        }
    }

    /// Lässt einen Agenten nach [`LATE`] innehalten, wenn die Erkennung dann noch rechnet. Das meldet der zweite Wert.
    fn transcribe_in_time(&mut self, pcm: &[f32]) -> (Option<String>, bool) {
        if self.busy != Busy::Agent {
            return (self.transcribe(pcm), false);
        }
        let (done, waiting) = mpsc::channel::<()>();
        let events = self.events.clone();
        thread::scope(|scope| {
            let clock = scope.spawn(move || {
                let late = waiting.recv_timeout(LATE) == Err(RecvTimeoutError::Timeout);
                late && events.unbounded_send(Event::Late(true)).is_ok()
            });
            let text = self.transcribe(pcm);
            drop(done);
            (text, clock.join().unwrap_or_default())
        })
    }

    fn finish_sentence(&mut self) {
        let pcm = std::mem::take(&mut self.segmenter.speech);
        let (sentence, draft) = (std::mem::take(&mut self.sentence), self.draft.take());
        if sentence == Sentence::Other || sentence == Sentence::Unknown && self.speech.is_none() {
            return;
        }
        let start = if sentence == Sentence::Unknown { &pcm[..pcm.len().min(WINDOW)] } else { &pcm[..] };
        let Some(mut text) = draft.or_else(|| self.transcribe(start)) else { return };
        if sentence == Sentence::Unknown {
            if self.obeyed || after_name(&text).is_none() {
                if pcm.len() > WINDOW && self.busy != Busy::No {
                    text = self.transcribe(&pcm[pcm.len() - WINDOW..]).unwrap_or_default();
                }
                return self.overhear(&text, true);
            }
            if pcm.len() > WINDOW {
                self.sure = words::is_clear_name(&text);
                text = self.transcribe(&pcm).unwrap_or_default();
            }
        }
        let named = after_name(&text);
        if named.is_none() && !self.sure {
            // „Stup…“ war doch der Anfang von „Stupide Idee“.
            self.attention(false);
            return self.overhear(&text, true);
        }
        if self.obey(named.unwrap_or(&text)) {
            self.attentive = 0;
        } else if self.busy == Busy::Paused && words::is_clear_name(&text) {
            // Ein verhörtes „Stopp“ soll niemanden wecken. Ein deutliches „Stoop“ allein heißt „Weiter“.
            self.tell(Event::Resume);
            self.attentive = 0;
        } else if named.is_some() || sentence == Sentence::Unknown {
            self.attentive = ATTENTIVE;
            self.attention(true);
        }
        if self.attentive == 0 {
            self.attention(false);
        }
    }

    /// Tut, was jemand zu stoop gesagt hat. `false`, wenn es nichts zu tun gab.
    fn obey(&mut self, text: &str) -> bool {
        let event = match meaning(text) {
            Meaning::Nothing => return false,
            // Solange etwas läuft, startet aus „Das ist falsch, hör auf!“ kein neuer Auftrag.
            _ if matches!(self.busy, Busy::Agent | Busy::Asking) && words::is_urgent(text) => Event::Interrupt(text.into()),
            _ if self.busy == Busy::Asking && words::is_answer(text) && !words::is_stop(text) => Event::OnlyClicks,
            Meaning::Approval => return false,
            Meaning::Stop => Event::Interrupt(text.into()),
            Meaning::Pause => Event::Pause,
            Meaning::Resume => Event::Resume,
            Meaning::Command => Event::Heard(text.into()),
        };
        self.tell(event);
        true
    }

    /// Hört Sätze mit, die nicht mit dem Namen beginnen. Ein klares „Stopp“ zählt sofort, ein einzelnes Wort nur, wenn es
    /// für sich steht. Alles andere ist ein Gespräch mit jemand anderem.
    fn overhear(&mut self, text: &str, ended: bool) {
        if self.busy == Busy::No {
            return;
        }
        let alone = self.alone && (ended || self.segmenter.silent >= PAUSE);
        let running = matches!(self.busy, Busy::Agent | Busy::Asking);
        let event = match meaning(text) {
            _ if words::is_urgent(text) => Event::Interrupt(text.into()),
            _ if self.obeyed || !alone || self.busy == Busy::Speaking => return,
            Meaning::Pause if self.busy == Busy::Agent => Event::Pause,
            Meaning::Resume if self.busy == Busy::Paused && words::is_clear_resume(text) => Event::Resume,
            _ if self.busy == Busy::Asking && words::is_answer(text) && !words::is_stop(text) => Event::OnlyClicks,
            Meaning::Stop if running && (words::is_only_stop(text) || ended && words::is_odd(text)) => Event::Interrupt(text.into()),
            _ => return,
        };
        self.obeyed = true;
        if matches!(event, Event::Interrupt(_)) {
            self.sentence = Sentence::Other;
        }
        self.tell(event);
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
        let mut engine = Engine::new(events, Arc::default(), Arc::default());
        engine.speech = Some(Box::new(Script(script)));
        engine.ears = Some(Box::new(|frame: &[f32]| f32::from(frame[0] >= 1.0)));
        (engine.hands_free, engine.busy) = (true, busy);
        (engine, stream)
    }

    fn feed(engine: &mut Engine, stream: &mut UnboundedReceiver<Event>, word: usize, frames: usize) -> Vec<Event> {
        let mut seen = Vec::new();
        for _ in 0..frames {
            engine.take(Input::Audio(vec![word as f32; FRAME]));
            engine.glance();
            seen.extend(std::iter::from_fn(|| stream.try_recv().ok()));
        }
        seen
    }

    const LONG_SILENCE: usize = 70;

    /// Spricht nach einer Stille jedes Wort zehn Rahmen lang, mit so vielen stillen Rahmen vor jedem.
    fn say(busy: Busy, script: &'static [&'static str], gaps: &[usize]) -> Vec<Event> {
        let (mut e, mut s) = engine(busy, script);
        let mut seen = feed(&mut e, &mut s, 0, 40);
        for word in 1..=script.len() {
            seen.extend(feed(&mut e, &mut s, 0, gaps.get(word - 1).copied().unwrap_or(0)));
            seen.extend(feed(&mut e, &mut s, word, 10));
        }
        seen.extend(feed(&mut e, &mut s, 0, LONG_SILENCE));
        seen
    }

    fn interrupt(text: &str) -> Event {
        Event::Interrupt(text.into())
    }

    /// Ein Auftrag samt dem Aufleuchten davor und danach
    fn order(event: Event) -> [Event; 3] {
        [Event::Hearing(true), event, Event::Hearing(false)]
    }

    #[test]
    fn only_the_name_starts_something() {
        assert_eq!(say(Busy::No, &["Stoop", "öffne", "jetzt", "Firefox"], &[]), order(Event::Heard("öffne jetzt Firefox".into())));
        assert_eq!(say(Busy::No, &["Hey", "Stoop", "öffne", "Firefox"], &[]), order(Event::Heard("öffne Firefox".into())));
        for busy in [Busy::No, Busy::Agent, Busy::Asking, Busy::Paused, Busy::Speaking] {
            assert_eq!(say(busy, &["öffne", "jetzt", "Firefox"], &[]), [], "{busy:?}");
            assert_eq!(say(busy, &["ich", "habe", "heute", "Stoop", "benutzt"], &[0, 0, 12, 0, 12]), [], "{busy:?}");
        }
        // Nach einer Pause mitten im Gespräch
        let talk = say(Busy::No, &["Moment", "mal", "Stoop", "öffne", "Firefox"], &[0, 0, 12]);
        assert_eq!(talk, order(Event::Heard("öffne Firefox".into())));
    }

    #[test]
    fn a_new_command_replaces_the_run() {
        assert_eq!(say(Busy::Agent, &["Stoop", "öffne", "den", "Editor"], &[]), order(Event::Heard("öffne den Editor".into())));
    }

    #[test]
    fn after_the_name_alone_the_next_sentence_counts() {
        let seen = say(Busy::No, &["Stoop", "öffne", "Firefox"], &[0, 90]);
        assert_eq!(seen, order(Event::Heard("öffne Firefox".into())));
        let (mut e, mut s) = engine(Busy::No, &["Stoop", "ach", "egal"]);
        assert_eq!(feed(&mut e, &mut s, 1, 10), []);
        assert_eq!(feed(&mut e, &mut s, 0, 100), [Event::Hearing(true)]);
        assert_eq!(feed(&mut e, &mut s, 0, ATTENTIVE), [Event::Hearing(false)]);
        assert_eq!([feed(&mut e, &mut s, 2, 10), feed(&mut e, &mut s, 3, 10), feed(&mut e, &mut s, 0, 40)].concat(), []);
    }

    #[test]
    fn a_command_may_hang_in_the_middle() {
        let seen = say(Busy::No, &["Stoop", "öffne", "Firefox", "und", "schreib", "Hallo"], &[0, 0, 20, 0, 45]);
        assert_eq!(seen, order(Event::Heard("öffne Firefox und schreib Hallo".into())));
    }

    #[test]
    fn stop_interrupts_while_the_word_is_still_spoken() {
        let (mut e, mut s) = engine(Busy::Agent, &["Stopp", "sofort"]);
        assert_eq!(feed(&mut e, &mut s, 1, 8), [interrupt("Stopp")]);
        assert_eq!([feed(&mut e, &mut s, 2, 10), feed(&mut e, &mut s, 0, 40)].concat(), []);
        assert_eq!(say(Busy::Agent, &["Stoop", "stopp"], &[]), order(interrupt("stopp")));
        // Auch am Ende eines langen Satzes, in dem niemand mehr nach dem Namen sucht
        let long = &["ich", "habe", "gestern", "lange", "mit", "Anna", "geredet", "und", "dann", "gegessen.", "Stopp"];
        let seen = say(Busy::Agent, long, &[]);
        assert!(matches!(&seen[..], [Event::Interrupt(text)] if text.ends_with("gegessen. Stopp")), "{seen:?}");
    }

    #[test]
    fn what_follows_a_stop_starts_nothing() {
        for gap in [0, 12, 30] {
            let seen = say(Busy::Agent, &["Stopp", "öffne", "den", "Rechner"], &[0, gap]);
            assert_eq!(seen, [interrupt("Stopp")], "{gap}");
            let seen = say(Busy::Agent, &["Stoop", "stopp", "öffne", "Firefox"], &[0, 0, gap]);
            assert_eq!(seen, order(interrupt("stopp")), "{gap}");
        }
    }

    #[test]
    fn a_lone_misheard_word_stops_but_talk_does_not() {
        assert_eq!(say(Busy::Agent, &["Shop"], &[]), [interrupt("Shop")]);
        assert_eq!(say(Busy::Agent, &["nein"], &[]), [interrupt("nein")]);
        assert_eq!(say(Busy::Agent, &["Also", "Montag", "geht", "nicht"], &[0, 15, 0, 15]), []);
        assert_eq!(say(Busy::Agent, &["nein", "das", "passt"], &[]), []);
        assert_eq!(say(Busy::No, &["Shop"], &[]), []);
    }

    #[test]
    fn pause_and_go_on() {
        assert_eq!(say(Busy::Agent, &["Pause"], &[]), [Event::Pause]);
        assert_eq!(say(Busy::Agent, &["Stoop", "Pause"], &[]), order(Event::Pause));
        assert_eq!(say(Busy::No, &["Stoop", "Pause"], &[]), order(Event::Pause));
        assert_eq!(say(Busy::Agent, &["die", "Pause", "war", "kurz"], &[]), []);
        assert_eq!(say(Busy::Paused, &["weiter"], &[]), [Event::Resume]);
        assert_eq!(say(Busy::Paused, &["Stoop", "weiter"], &[]), order(Event::Resume));
        assert_eq!(say(Busy::Paused, &["Stoop"], &[]), order(Event::Resume));
        assert_eq!(say(Busy::Paused, &["Stoop", "öffne", "Firefox"], &[]), order(Event::Heard("öffne Firefox".into())));
        assert_eq!(say(Busy::Paused, &["Shop"], &[]), []);
        // Das kann auch ein verhörtes „Stopp“ sein.
        assert!(!say(Busy::Paused, &["Stup"], &[]).contains(&Event::Resume));
        for talk in [&["Go", "on."][..], &["Und", "weiter?"], &["Keep", "going!"]] {
            assert_eq!(say(Busy::Paused, talk, &[]), [], "{talk:?}");
        }
        assert_eq!(say(Busy::Paused, &["Stoop", "go", "on"], &[]), order(Event::Resume));
    }

    #[test]
    fn a_name_that_was_none_after_all_starts_nothing() {
        /// Versteht einen Anfang anders als den ganzen Satz.
        struct Grows(&'static str, &'static str);
        impl Transcriber for Grows {
            fn transcribe(&mut self, pcm: &[f32], _: Language) -> Result<String, String> {
                Ok(if pcm.len() < 25 * FRAME { self.0 } else { self.1 }.into())
            }
        }
        let hear = |busy, start, whole| {
            let (mut e, mut s) = engine(busy, &[]);
            e.speech = Some(Box::new(Grows(start, whole)));
            [feed(&mut e, &mut s, 1, 30), feed(&mut e, &mut s, 0, LONG_SILENCE)].concat()
        };
        let flicker = [Event::Hearing(true), Event::Hearing(false)];
        assert_eq!(hear(Busy::No, "Stup", "Stupide Idee von dir."), flicker);
        assert_eq!(hear(Busy::No, "Stub", "Stub öffne den Rechner."), order(Event::Heard("öffne den Rechner.".into())));
        // Ein deutlicher Name gilt, auch wenn er am Ende anders klingt.
        assert_eq!(hear(Busy::No, "Stoop", "Zu öffne den Rechner."), order(Event::Heard("Zu öffne den Rechner.".into())));
        // Nach einem „Stopp“ wird aus demselben Satz kein Auftrag mehr.
        assert_eq!(hear(Busy::Agent, "Stopp", "Stoop öffne den Rechner."), [interrupt("Stopp")]);
    }

    #[test]
    fn a_stop_counts_after_any_pause_and_never_starts_something() {
        for busy in [Busy::Agent, Busy::Asking] {
            for first in ["Moment", "Pause", "Stoop", "Stup", "Shop", "Ja", "falsch.", "Montag.", "Weiter", "Tube"] {
                for gap in 0..75 {
                    let seen = say(busy, vec![first, "Stopp"].leak(), &[0, gap]);
                    assert!(seen.iter().any(|event| matches!(event, Event::Interrupt(_))), "{busy:?} {first} {gap} {seen:?}");
                    assert!(!seen.iter().any(|event| matches!(event, Event::Heard(_) | Event::Resume)), "{busy:?} {first} {gap} {seen:?}");
                }
            }
        }
        assert_eq!(say(Busy::Agent, &["Pause", "stopp"], &[0, 8]), [Event::Pause, interrupt("Pause stopp")]);
    }

    #[test]
    fn a_named_stop_is_never_a_new_task() {
        for words in [&["Stoop,", "das", "ist", "falsch,", "hör", "auf!"][..], &["Stoop,", "klick", "da", "nicht", "hin", "stopp"]] {
            let seen = say(Busy::Agent, words, &[]);
            assert!(matches!(&seen[..], [Event::Hearing(true), Event::Interrupt(_), Event::Hearing(false)]), "{seen:?}");
        }
        assert!(!say(Busy::Paused, &["Stoop,", "nicht", "weitermachen!"], &[]).contains(&Event::Resume));
    }

    #[test]
    fn a_stop_counts_in_a_talk_that_began_before_the_agent() {
        let (mut e, mut s) = engine(Busy::No, &["bla", "blub.", "Stopp!"]);
        feed(&mut e, &mut s, 0, 40);
        assert_eq!(feed(&mut e, &mut s, 1, 90), []);
        e.take(Input::Busy(Busy::Agent));
        let seen =
            [feed(&mut e, &mut s, 2, 60), feed(&mut e, &mut s, 0, 8), feed(&mut e, &mut s, 3, 20), feed(&mut e, &mut s, 0, 40)].concat();
        assert!(matches!(&seen[..], [Event::Interrupt(_)]), "{seen:?}");
    }

    #[test]
    fn a_microphone_that_falls_silent_is_reported() {
        let (events, mut stream) = unbounded();
        let (mut engine, (inputs, receiver)) = (Engine::new(events, Arc::default(), Arc::default()), mpsc::channel());
        engine.ears = Some(Box::new(|_: &[f32]| 0.0));
        engine.hands_free = true;
        let thread = thread::spawn(move || engine.run(&receiver));
        inputs.send(Input::Audio(vec![0.0; FRAME])).unwrap();
        thread::sleep(DEAF + Duration::from_millis(300));
        assert!(matches!(stream.try_recv(), Ok(Event::Failed(_))) && stream.try_recv().is_err());
        drop(inputs);
        thread.join().unwrap();
    }

    #[test]
    fn a_slow_recognition_lets_the_agent_rest() {
        struct Slow;
        impl Transcriber for Slow {
            fn transcribe(&mut self, _: &[f32], _: Language) -> Result<String, String> {
                thread::sleep(LATE + Duration::from_millis(100));
                Ok("wir sehen uns morgen".into())
            }
        }
        let (mut e, mut s) = engine(Busy::Agent, &[]);
        e.speech = Some(Box::new(Slow));
        assert_eq!(feed(&mut e, &mut s, 1, 5), [Event::Late(true), Event::Late(false)]);
    }

    #[test]
    fn a_yes_does_not_answer_the_question() {
        assert_eq!(say(Busy::Asking, &["Ja"], &[]), [Event::OnlyClicks]);
        assert_eq!(say(Busy::Asking, &["Yeah", "eleven"], &[]), [Event::OnlyClicks]);
        assert_eq!(say(Busy::Asking, &["Stoop", "ja", "mach", "das"], &[]), order(Event::OnlyClicks));
        assert_eq!(say(Busy::Asking, &["Nein"], &[]), [interrupt("Nein")]);
        for (text, words) in [
            ("Okay, stopp!", &["Okay,", "stopp!"]),
            ("Yes, cancel.", &["Yes,", "cancel."]),
            ("Okay, aufhören!", &["Okay,", "aufhören!"]),
            ("Okay, nein.", &["Okay,", "nein."]),
            ("Mach Schluss!", &["Mach", "Schluss!"]),
        ] {
            assert_eq!(say(Busy::Asking, words, &[]), [interrupt(text)]);
            let (mut e, mut s) = engine(Busy::Asking, words);
            assert_eq!(talk(&mut e, &mut s, &[1, 2]), [Event::TalkOver(true), interrupt(text)]);
        }
    }

    #[test]
    fn own_voice_is_ignored_except_for_stop() {
        assert_eq!(say(Busy::Speaking, &["The", "calculator", "is", "open"], &[]), []);
        assert_eq!(say(Busy::Speaking, &["Okay"], &[]), []);
        assert_eq!(say(Busy::Speaking, &["Stop"], &[]), [interrupt("Stop")]);
    }

    fn talk(engine: &mut Engine, stream: &mut UnboundedReceiver<Event>, words: &[usize]) -> Vec<Event> {
        engine.take(Input::Talk(true));
        let mut seen: Vec<Event> = words.iter().flat_map(|&word| feed(engine, stream, word, 14)).collect();
        engine.take(Input::Talk(false));
        seen.extend(feed(engine, stream, 0, 7));
        seen
    }

    #[test]
    fn push_to_talk_keeps_the_last_syllable() {
        let (mut e, mut s) = engine(Busy::No, &["öffne", "Firefox", "Stoop", "Stopp"]);
        e.hands_free = false;
        assert_eq!(talk(&mut e, &mut s, &[1, 2]), [Event::TalkOver(true), Event::Heard("öffne Firefox".into())]);
        // Der Name schadet nicht, und nach „Stopp“ kommt nichts mehr.
        assert_eq!(talk(&mut e, &mut s, &[3, 1, 2]), [Event::TalkOver(true), Event::Heard("öffne Firefox".into())]);
        assert_eq!(talk(&mut e, &mut s, &[4]), [Event::TalkOver(true), interrupt("Stopp")]);
        // Nur kurz angetippt
        assert_eq!(talk(&mut e, &mut s, &[]), [Event::TalkOver(true), Event::NotUnderstood]);
    }

    /// Mit offenem Mikrofon zählt auch, was kurz vor dem Druck auf die Taste kam.
    #[test]
    fn push_to_talk_keeps_the_first_word() {
        let (mut e, mut s) = engine(Busy::No, &["Tell", "Gemini", "that", "it", "works"]);
        feed(&mut e, &mut s, 0, 20);
        feed(&mut e, &mut s, 1, 6);
        assert_eq!(talk(&mut e, &mut s, &[2, 3, 4, 5]).last(), Some(&Event::Heard("Tell Gemini that it works".into())));
    }

    #[test]
    fn what_is_forgotten_never_arrives() {
        let (mut e, mut s) = engine(Busy::No, &["öffne", "Firefox"]);
        // Mitten in der Aufnahme: Die Oberfläche hat „Abbrechen“ gemeldet, aber die Erkennung noch nichts davon gelesen.
        e.take(Input::Talk(true));
        [feed(&mut e, &mut s, 1, 14), feed(&mut e, &mut s, 2, 14)].concat();
        e.forgetting.fetch_add(1, Ordering::Relaxed);
        e.take(Input::Talk(false));
        assert_eq!(feed(&mut e, &mut s, 0, 7), [Event::TalkOver(false)]);
        e.take(Input::Forget);
        assert_eq!(s.try_recv().ok(), Some(Event::TalkOver(false)));
        // Der Text war schon unterwegs: Auch dann bleibt „Thinking“ nicht stehen.
        assert_eq!(talk(&mut e, &mut s, &[1, 2])[0], Event::TalkOver(true));
        e.forgetting.fetch_add(1, Ordering::Relaxed);
        e.take(Input::Forget);
        assert_eq!(s.try_recv().ok(), Some(Event::TalkOver(false)));
        assert_eq!(talk(&mut e, &mut s, &[1, 2]).last(), Some(&Event::Heard("öffne Firefox".into())));
        // Beim Sprechen vergessen: Das Loslassen danach wartet auf keinen Text mehr.
        e.take(Input::Talk(true));
        feed(&mut e, &mut s, 1, 14);
        e.forgetting.fetch_add(1, Ordering::Relaxed);
        e.take(Input::Forget);
        e.take(Input::Talk(false));
        assert_eq!([s.try_recv().unwrap(), s.try_recv().unwrap()], [Event::TalkOver(false), Event::TalkOver(false)]);
        assert!(s.try_recv().is_err());
    }

    /// Echte Aufnahmen durch das echte Modell: `STOOP_CLIPS="de-*.wav …"` und `STOOP_BUSY=agent` oder nichts.
    /// Schreibt zu jeder Datei (16 kHz, mono) auf, was die Oberfläche davon mitbekäme.
    #[cfg(feature = "local-stt")]
    #[test]
    #[ignore = "needs the speech models and recordings in STOOP_CLIPS"]
    fn real_recordings() {
        let busy = match std::env::var("STOOP_BUSY").as_deref() {
            Ok("agent") => Busy::Agent,
            Ok("paused") => Busy::Paused,
            _ => Busy::No,
        };
        let (events, mut stream) = unbounded();
        let mut engine = Engine::new(events, Arc::default(), Arc::default());
        (engine.backend, engine.hands_free) = (Backend::all().into_iter().next(), true);
        engine.prepare();
        let mut seed = 1u32;
        let mut noise = |count: usize| -> Vec<f32> {
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / 16_777_216.0 - 0.5
            };
            (0..count * FRAME).map(|_| next() * 0.002).collect()
        };
        for file in std::env::var("STOOP_CLIPS").unwrap().split_whitespace() {
            engine.take(Input::HandsFree(true));
            engine.take(Input::Busy(busy));
            let clip =
                std::fs::read(file).unwrap()[44..].as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes(*b)) / 32768.0).collect();
            let sound = [noise(30), clip, noise(75)].concat();
            for frame in sound.chunks(FRAME) {
                engine.take(Input::Audio(frame.into()));
                engine.glance();
            }
            let seen: Vec<Event> = std::iter::from_fn(|| stream.try_recv().ok())
                .filter(|event| !matches!(event, Event::Hearing(_) | Event::Loading(_)))
                .collect();
            println!("{}: {seen:?}", file.rsplit('/').next().unwrap());
        }
    }
}
