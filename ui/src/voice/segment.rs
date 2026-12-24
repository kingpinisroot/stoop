//! Schneidet aus dem laufenden Ton einzelne Sätze heraus.

use std::collections::VecDeque;

/// Ein Rahmen der VAD, 32 ms.
pub const FRAME: usize = 512;
/// So viel Ton vor dem erkannten Anfang gehört noch dazu, sonst fehlt der erste Laut.
const BEFORE: usize = 12;
/// Drei Rahmen Sprache in Folge sind ein Anfang, 0,7 Sekunden Stille ein Ende.
const START: usize = 3;
const SILENCE: usize = 22;
/// Ein kurzes Wort hat etwa zehn Rahmen Sprache, ein Klopfen weniger als fünf.
const SHORTEST: usize = 5;
/// 30 Sekunden
const LONGEST: usize = 940;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Start,
    End,
    /// Es war nur ein Geräusch.
    Noise,
}

#[derive(Default)]
pub struct Segmenter {
    before: VecDeque<f32>,
    /// Der laufende Satz samt Vorlauf
    pub speech: Vec<f32>,
    pub active: bool,
    voiced: usize,
    /// Stille Rahmen in Folge
    pub silent: usize,
}

impl Segmenter {
    /// `probability` ist die Wahrscheinlichkeit für Sprache in diesem Rahmen.
    pub fn push(&mut self, frame: &[f32], probability: f32) -> Option<Edge> {
        if !self.active {
            self.before.extend(frame);
            let excess = self.before.len().saturating_sub(BEFORE * FRAME);
            self.before.drain(..excess);
            self.voiced = if probability >= 0.5 { self.voiced + 1 } else { 0 };
            if self.voiced < START {
                return None;
            }
            self.speech = self.before.drain(..).collect();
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
        if self.silent < SILENCE && self.speech.len() < LONGEST * FRAME {
            return None;
        }
        let voiced = std::mem::take(&mut self.voiced);
        self.active = false;
        Some(if voiced < SHORTEST { Edge::Noise } else { Edge::End })
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(segmenter: &mut Segmenter, count: usize, probability: f32) -> Vec<Edge> {
        (0..count).filter_map(|_| segmenter.push(&[probability; FRAME], probability)).collect()
    }

    #[test]
    fn cuts_out_a_sentence() {
        let mut s = Segmenter::default();
        assert_eq!(feed(&mut s, 50, 0.1), []);
        assert_eq!(feed(&mut s, 20, 0.9), [Edge::Start]);
        assert_eq!(feed(&mut s, 10, 0.1), [], "eine kurze Pause beendet den Satz nicht");
        assert_eq!(feed(&mut s, 5, 0.9), []);
        assert_eq!(feed(&mut s, SILENCE, 0.1), [Edge::End]);
        // Vorlauf, darin schon die ersten drei Rahmen Sprache, dann der Rest
        assert_eq!(s.speech.len(), (BEFORE + 17 + 10 + 5 + SILENCE) * FRAME);
        assert_eq!(feed(&mut s, 3, 0.9), [Edge::Start]);
    }

    #[test]
    fn ignores_noise_and_limits_length() {
        let mut s = Segmenter::default();
        assert_eq!(feed(&mut s, 2, 0.9), []);
        assert_eq!(feed(&mut s, 5, 0.1), []);
        assert_eq!(feed(&mut s, 4, 0.9), [Edge::Start]);
        assert_eq!(feed(&mut s, SILENCE, 0.1), [Edge::Noise]);
        assert_eq!(feed(&mut s, LONGEST, 0.9), [Edge::Start, Edge::End]);
    }
}
