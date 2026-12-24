//! Cuts individual sentences out of the running audio.

use std::collections::VecDeque;

/// One VAD frame, 32 ms.
pub const FRAME: usize = 512;
/// This much audio before the detected start still belongs to it, otherwise the first sound is missing (half a second).
pub const BEFORE: usize = 16;
/// Three speech frames in a row are a start.
const START: usize = 3;
/// A short word has about ten speech frames, a knock fewer than five.
const SHORTEST: usize = 5;
/// 60 seconds, as with the speak button
const LONGEST: usize = 1875;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Start,
    End,
    /// It was only noise.
    Noise,
}

#[derive(Default)]
pub struct Segmenter {
    /// The last audio while nobody is speaking
    before: VecDeque<f32>,
    /// The current sentence including lead-in
    pub speech: Vec<f32>,
    pub active: bool,
    voiced: usize,
    /// Frames in `speech` before the first sound. Shortly after opening the microphone, that is fewer than usual.
    lead: usize,
    /// Silent frames in a row
    pub silent: usize,
}

impl Segmenter {
    /// `probability` is the probability of speech in this frame. After `patience` silent frames, the sentence has
    /// ended.
    pub fn push(&mut self, frame: &[f32], probability: f32, patience: usize) -> Option<Edge> {
        if !self.active {
            self.before.extend(frame);
            let excess = self.before.len().saturating_sub(BEFORE * FRAME);
            self.before.drain(..excess);
            self.voiced = if probability >= 0.5 { self.voiced + 1 } else { 0 };
            if self.voiced < START {
                return None;
            }
            self.speech = self.before.drain(..).collect();
            self.lead = self.speech.len() / FRAME - START;
            (self.active, self.silent) = (true, 0);
            return Some(Edge::Start);
        }
        self.speech.extend(frame);
        if probability >= 0.35 {
            self.voiced += 1;
            self.silent = 0;
        } else {
            self.silent += 1;
        }
        if self.silent < patience && self.speech.len() < LONGEST * FRAME {
            return None;
        }
        let voiced = std::mem::take(&mut self.voiced);
        self.active = false;
        // The silence at the end is already the lead-in for the next sentence. Otherwise someone who keeps speaking
        // would lose the start.
        let quiet = self.silent.min(BEFORE) * FRAME;
        self.before = self.speech[self.speech.len() - quiet..].iter().copied().collect();
        Some(if voiced < SHORTEST { Edge::Noise } else { Edge::End })
    }

    /// Whether the current sentence is more than a knock.
    pub fn is_word(&self) -> bool {
        self.active && self.voiced >= SHORTEST
    }

    /// Frames from the first to the last sound, even after the end of the sentence
    pub fn spoken(&self) -> usize {
        (self.speech.len() / FRAME).saturating_sub(self.silent + self.lead)
    }

    /// The audio up to now, at most half a second.
    pub fn recent(&self) -> Vec<f32> {
        let end = &self.speech[self.speech.len().saturating_sub(BEFORE * FRAME)..];
        if self.active { end.into() } else { self.before.iter().copied().collect() }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SILENCE: usize = 22;

    fn feed(segmenter: &mut Segmenter, count: usize, probability: f32) -> Vec<Edge> {
        (0..count).filter_map(|_| segmenter.push(&[probability; FRAME], probability, SILENCE)).collect()
    }

    #[test]
    fn cuts_out_a_sentence() {
        let mut s = Segmenter::default();
        assert_eq!(feed(&mut s, 50, 0.1), []);
        assert_eq!(feed(&mut s, 20, 0.9), [Edge::Start]);
        assert_eq!(feed(&mut s, 10, 0.1), [], "eine kurze Pause beendet den Satz nicht");
        assert_eq!(feed(&mut s, 5, 0.9), []);
        assert_eq!(feed(&mut s, SILENCE, 0.1), [Edge::End]);
        // Lead-in, already containing the first three speech frames, then the rest
        assert_eq!(s.speech.len(), (BEFORE + 17 + 10 + 5 + SILENCE) * FRAME);
        assert_eq!(s.spoken(), 20 + 10 + 5);
        assert_eq!(feed(&mut s, 3, 0.9), [Edge::Start]);
        assert_eq!((s.spoken(), s.is_word()), (3, false));
    }

    #[test]
    fn a_sentence_right_after_another_keeps_its_beginning() {
        let mut s = Segmenter::default();
        feed(&mut s, 30, 0.9);
        assert_eq!(feed(&mut s, SILENCE, 0.1), [Edge::End]);
        assert_eq!((s.recent().len(), s.recent()[0]), (BEFORE * FRAME, 0.1));
        assert_eq!(feed(&mut s, START, 0.9), [Edge::Start]);
        // No sound from the previous sentence, but all the silence before it
        assert_eq!(s.speech.len(), BEFORE * FRAME);
        assert_eq!((s.speech[0], s.spoken()), (0.1, 3));
    }

    #[test]
    fn ignores_noise_and_limits_length() {
        let mut s = Segmenter::default();
        assert_eq!(feed(&mut s, 2, 0.9), []);
        assert_eq!(feed(&mut s, 5, 0.1), []);
        assert_eq!(feed(&mut s, 4, 0.9), [Edge::Start]);
        assert_eq!(feed(&mut s, SILENCE, 0.1), [Edge::Noise]);
        assert_eq!(feed(&mut s, LONGEST - BEFORE + START, 0.9), [Edge::Start, Edge::End]);
    }
}
