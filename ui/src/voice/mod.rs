//! Voice control: microphone, speech detection and speech recognition in their own threads.
//!
//! In hands-free mode, only what starts with the name "Stoop" counts. A running agent never waits for the end of a
//! sentence: while someone is still speaking, speech recognition looks at what has been said so far several times per
//! second and reports a "stop" immediately, even without the name before it.

pub mod mic;
pub mod piper;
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

/// After releasing the speak button, this much audio still belongs to it, otherwise the last syllable is missing.
const TAIL: usize = RATE as usize / 5;
/// Shorter than this, nobody said anything.
const SHORTEST: usize = RATE as usize * 2 / 5;
/// The speak button is held for at most this long.
const LONGEST: usize = RATE as usize * 60;
/// If the audio starts in the middle of a sound, speech recognition swallows the first word. With this much silence
/// before it, that is rarer.
const LEAD: usize = RATE as usize * 3 / 10;
/// The name is at the start. Nobody looks for it further than 2.5 seconds in.
const WINDOW: usize = 78 * FRAME;
/// Speech recognition looks less often when nothing is running or someone has been talking about something else
/// for this many values (1.5 seconds). Otherwise the graphics card would keep computing alongside every conversation.
const CALM: Duration = Duration::from_millis(400);
const CHATTER: usize = RATE as usize * 3 / 2;
/// A sentence meant for someone else is over after 0.3 seconds of silence. The next one could start with the name.
const APART: usize = 10;
/// A command may have short pauses. After 0.6 seconds it is clear whether it is stuck in the middle of a sentence.
const CHECK: usize = 18;
const PATIENT: usize = 28;
const UNFINISHED: usize = 60;
/// After the name alone, there is this much time for the command (8 seconds).
const ATTENTIVE: usize = 250;
/// A single word without the name only counts if it stands alone: this many silent frames before it …
const ALONE: usize = 22;
/// … and this many after it.
const PAUSE: usize = 6;
/// What lasts at most this long (0.7 seconds) can be a misheard "stop".
const BRIEF: usize = 22;
/// A glance at the sentence may compute for this long. After that, the agent pauses without waiting for speech
/// recognition.
const LATE: Duration = Duration::from_secs(1);
/// An open microphone also delivers silence. If nothing at all arrives for this long, it is gone.
const DEAF: Duration = Duration::from_secs(3);
/// After that, an unused model frees its memory.
const UNLOAD: Duration = Duration::from_secs(300);

/// What is happening right now. This determines which words count without the name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Busy {
    #[default]
    No,
    Agent,
    /// The agent is waiting for the click on an approval prompt.
    Asking,
    /// Everything rests until someone says "continue".
    Paused,
    /// The microphone picks up its own speech output.
    Speaking,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The microphone delivers sound.
    Live,
    /// Volume from 0 to 1, only while someone is talking to stoop
    Level(f32),
    /// Hands-free: the name was said, or the sentence after it has ended.
    Hearing(bool),
    /// Speech recognition cannot keep up. The agent should rest until it is clear whether that was a "stop".
    Late(bool),
    Loading(bool),
    /// Stop immediately. What is said afterwards no longer belongs to it.
    Interrupt(String),
    Pause,
    Resume,
    /// A finished command, without the name
    Heard(String),
    /// The recording with the speak button is done. Whether an answer from speech recognition still follows is
    /// included.
    TalkOver(bool),
    NotUnderstood,
    /// Someone answered an approval prompt with "yes". That does not count.
    OnlyClicks,
    Failed(String),
}

enum Input {
    Audio(Vec<f32>),
    Failed(String),
    /// The microphone was just opened.
    Opened,
    Talk(bool),
    HandsFree(bool),
    Reload,
    Prepare,
    /// Forget everything that was said up to here.
    Forget,
    Busy(Busy),
    Use(Option<Backend>, Language),
}

/// The handle for the UI. The microphone hangs directly on it so that it opens immediately, even if speech
/// recognition is still computing or loading its model.
pub struct Voice {
    inputs: Sender<Input>,
    events: UnboundedSender<Event>,
    mic: Option<Mic>,
    /// Whether the volume is of interest right now.
    meter: Arc<AtomicBool>,
    /// This many [`Input::Forget`] are still in flight. Until then, nothing understood counts.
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

    /// The files changed even if the selected backend stayed the same.
    pub fn reload(&self) {
        self.send(Input::Reload);
    }

    #[cfg(test)]
    pub fn track_reloads(&mut self) -> impl Fn() -> usize + use<> {
        let (inputs, receiver) = mpsc::channel();
        self.inputs = inputs;
        move || receiver.try_iter().filter(|input| matches!(input, Input::Reload)).count()
    }

    /// Loads the model before the first sentence. The first time, the graphics card needs a few seconds for that.
    pub fn prepare(&self) {
        self.send(Input::Prepare);
    }

    pub fn busy(&self, busy: Busy) {
        self.send(Input::Busy(busy));
    }

    /// Discards what is being said right now or is still in speech recognition. The microphone stays as it is.
    pub fn forget(&self) {
        self.forgetting.fetch_add(1, Ordering::Relaxed);
        self.send(Input::Forget);
    }

    /// Speak button. On release, the microphone stays open until [`Event::TalkOver`]. If it was already open before,
    /// pressing returns `true`. Otherwise [`Event::Live`] follows as soon as actual sound arrives.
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

    /// After [`Event::TalkOver`]. The button may already be pressed again.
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

    /// Closes the microphone and forgets everything not yet processed.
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

/// From -50 dB to -10 dB, as the ear hears it.
fn loudness(power: f32) -> f32 {
    ((10.0 * power.max(1e-9).log10() + 50.0) / 40.0).clamp(0.0, 1.0)
}

struct Talk {
    pcm: Vec<f32>,
    /// This much of it is lead-in.
    lead: usize,
    /// After release: it ends at this many values.
    end: usize,
}

/// Who the current sentence is meant for.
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
    /// Sound that does not fill a whole frame yet
    rest: Vec<f32>,
    sentence: Sentence,
    /// Whether the name was said so clearly that it counts even without the finished text.
    sure: bool,
    /// The current sentence has already caused something. After that, only a clear "stop" counts in it.
    obeyed: bool,
    /// The current sentence began after a pause.
    alone: bool,
    /// Silent frames since the last sentence
    quiet: usize,
    /// For this many silent frames, the next sentence counts even without the name.
    attentive: usize,
    /// Whether [`Event::Hearing`] is on right now
    hearing: bool,
    /// The text of your own sentence up to its last pause
    draft: Option<String>,
    /// Length of the sentence at the last glance at it
    glanced: usize,
    /// The last glance already fell into the silence after it. Until the next sound, the result would always be the
    /// same.
    settled: bool,
    opened: Option<Instant>,
    /// With `STOOP_TRACE=1`, every recognition is printed in the terminal.
    trace: bool,
}

/// Speech detection: whether anyone is talking. Tests replace it with a simple function.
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
            // `recv_timeout` does not accept an infinite duration.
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
            // Catch up first, then compute.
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
                // With an open microphone, the start is already there, even if the finger comes later than the word.
                let mut pcm = if self.hands_free { self.segmenter.recent() } else { Vec::new() };
                pcm.append(&mut self.rest);
                self.talk = Some(Talk { lead: pcm.len(), end: LONGEST + pcm.len(), pcm });
                self.forget_sentence();
                self.prepare();
            }
            Input::Talk(false) => match &mut self.talk {
                Some(talk) => talk.end = talk.end.min(talk.pcm.len() + TAIL),
                // The recording was already full or has been forgotten.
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
            Input::Reload => {
                (self.speech, self.ears) = (None, None);
                if self.hands_free || self.talk.is_some() {
                    self.prepare();
                }
            }
            Input::Prepare => self.prepare(),
            Input::Forget => {
                self.forgetting.fetch_sub(1, Ordering::Relaxed);
                self.forget_sentence();
                self.talk = None;
                // Maybe the UI has already read that another text follows.
                self.tell(Event::TalkOver(false));
            }
            Input::Busy(busy) => {
                // If an agent starts in the middle of a conversation, a "stop" in it must still count.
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

    /// What follows until the sentence ends only counts if it itself starts with the name.
    fn forget_sentence(&mut self) {
        self.segmenter.reset();
        self.rest.clear();
        (self.sentence, self.draft, self.attentive, self.quiet) = (Sentence::Unknown, None, 0, 0);
        self.attention(false);
    }

    /// Loads the models while nobody is waiting for them yet.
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
        // A device that is just waking up delivers zeros first. A muted one delivers nothing else.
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

    /// A silent frame between two sentences
    fn wait_for_more(&mut self) {
        self.quiet += 1;
        if self.attentive > 0 {
            self.attentive -= 1;
            if self.attentive == 0 {
                self.attention(false);
            }
        }
    }

    /// After this many silent frames, the current sentence has ended.
    fn patience(&self) -> usize {
        let draft = self.draft.as_deref().map(|text| after_name(text).unwrap_or(text));
        match (self.sentence, draft) {
            // Stop, pause and resume need no thinking time.
            (Sentence::Mine, Some(text)) if words::is_stop(text) || matches!(meaning(text), Meaning::Pause | Meaning::Resume) => CHECK,
            (Sentence::Mine, Some(text)) if words::is_unfinished(text) => UNFINISHED,
            (Sentence::Mine, _) => PATIENT,
            // "Also … ich glaube" is not a misheard "stop".
            (Sentence::Unknown, _) if self.alone && self.busy != Busy::No && self.segmenter.spoken() < BRIEF => ALONE,
            _ => APART,
        }
    }

    /// Whether stoop is meant right now.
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
            // The reason has already been reported.
            None => self.tell(Event::TalkOver(false)),
            Some(text) if self.obey(after_name(&text).unwrap_or(&text)) => {}
            Some(_) => self.tell(Event::NotUnderstood),
        }
    }

    /// Looks into a sentence that is still running: whether it starts with the name and whether it should stop
    /// something.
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
            // "Stoop, stopp" does not wait for the end of the sentence, and what comes after it no longer belongs
            // to it.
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

    /// Lets an agent pause after [`LATE`] if speech recognition is still computing then. The second value reports
    /// that.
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
            // "Stup…" was the start of "Stupide Idee" after all.
            self.attention(false);
            return self.overhear(&text, true);
        }
        if self.obey(named.unwrap_or(&text)) {
            self.attentive = 0;
        } else if self.busy == Busy::Paused && words::is_clear_name(&text) {
            // A misheard "stop" should not wake anyone. A clear "Stoop" alone means "continue".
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

    /// Does what someone said to stoop. Returns `false` if there was nothing to do.
    fn obey(&mut self, text: &str) -> bool {
        let event = match meaning(text) {
            Meaning::Nothing => return false,
            // While something is running, "Das ist falsch, hör auf!" does not start a new task.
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

    /// Listens in on sentences that do not start with the name. A clear "stop" counts immediately, a single word only
    /// if it stands alone. Everything else is a conversation with someone else.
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

    /// Instead of sound: the first value of each frame is the number of the word, 0 is silence.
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

    #[test]
    fn reloading_discards_both_cached_models_even_when_the_backend_is_unchanged() {
        let (mut engine, _stream) = engine(Busy::No, &[]);
        engine.take(Input::HandsFree(false));
        assert!(engine.speech.is_some() && engine.ears.is_some());
        engine.take(Input::Reload);
        assert!(engine.speech.is_none() && engine.ears.is_none());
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

    /// Speaks each word for ten frames after a silence, with this many silent frames before each.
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

    /// A command together with the glow before and after it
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
        // After a pause in the middle of a conversation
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
        // Also at the end of a long sentence in which nobody is looking for the name anymore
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
        // That can also be a misheard "stop".
        assert!(!say(Busy::Paused, &["Stup"], &[]).contains(&Event::Resume));
        for talk in [&["Go", "on."][..], &["Und", "weiter?"], &["Keep", "going!"]] {
            assert_eq!(say(Busy::Paused, talk, &[]), [], "{talk:?}");
        }
        assert_eq!(say(Busy::Paused, &["Stoop", "go", "on"], &[]), order(Event::Resume));
    }

    #[test]
    fn a_name_that_was_none_after_all_starts_nothing() {
        /// Understands a start differently from the whole sentence.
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
        // A clear name counts, even if it sounds different at the end.
        assert_eq!(hear(Busy::No, "Stoop", "Zu öffne den Rechner."), order(Event::Heard("Zu öffne den Rechner.".into())));
        // After a "stop", the same sentence no longer becomes a task.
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
        // The name does not hurt, and after "stop" nothing more comes.
        assert_eq!(talk(&mut e, &mut s, &[3, 1, 2]), [Event::TalkOver(true), Event::Heard("öffne Firefox".into())]);
        assert_eq!(talk(&mut e, &mut s, &[4]), [Event::TalkOver(true), interrupt("Stopp")]);
        // Only briefly tapped
        assert_eq!(talk(&mut e, &mut s, &[]), [Event::TalkOver(true), Event::NotUnderstood]);
    }

    /// With an open microphone, what arrived shortly before the button press also counts.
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
        // In the middle of recording: the UI reported "cancel", but speech recognition has not read anything
        // about it yet.
        e.take(Input::Talk(true));
        [feed(&mut e, &mut s, 1, 14), feed(&mut e, &mut s, 2, 14)].concat();
        e.forgetting.fetch_add(1, Ordering::Relaxed);
        e.take(Input::Talk(false));
        assert_eq!(feed(&mut e, &mut s, 0, 7), [Event::TalkOver(false)]);
        e.take(Input::Forget);
        assert_eq!(s.try_recv().ok(), Some(Event::TalkOver(false)));
        // The text was already on its way: even then, "Thinking" does not stay stuck.
        assert_eq!(talk(&mut e, &mut s, &[1, 2])[0], Event::TalkOver(true));
        e.forgetting.fetch_add(1, Ordering::Relaxed);
        e.take(Input::Forget);
        assert_eq!(s.try_recv().ok(), Some(Event::TalkOver(false)));
        assert_eq!(talk(&mut e, &mut s, &[1, 2]).last(), Some(&Event::Heard("öffne Firefox".into())));
        // Forgotten while speaking: releasing afterwards no longer waits for any text.
        e.take(Input::Talk(true));
        feed(&mut e, &mut s, 1, 14);
        e.forgetting.fetch_add(1, Ordering::Relaxed);
        e.take(Input::Forget);
        e.take(Input::Talk(false));
        assert_eq!([s.try_recv().unwrap(), s.try_recv().unwrap()], [Event::TalkOver(false), Event::TalkOver(false)]);
        assert!(s.try_recv().is_err());
    }

    /// Real recordings through the real model: `STOOP_CLIPS="de-*.wav …"` and `STOOP_BUSY=agent` or nothing.
    /// For each file (16 kHz, mono), prints what the UI would get from it.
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
