//! Was ein gesprochener Satz für einen laufenden Agenten bedeutet.
//!
//! Die Regel dahinter: Ein Verhörer darf nie dazu führen, dass der Agent weitermacht. Kurze Wörter versteht jede
//! Spracherkennung manchmal falsch („Stopp“ als „Shop“). Deshalb hält jede Sprache den Agenten an.

/// Halten allein oder mit Füllwörtern an.
const STOP: [&str; 36] = [
    "stop", "stopp", "stoppe", "stoppen", "stoppt", "halt", "anhalten", "abbrechen", "abbruch", "aufhören", "auf", "cancel", "abort", "quit",
    "pause", "wait", "warte", "warten", "enough", "genug", "schluss", "ende", "nein", "no", "nicht", "stops", "stopping", "aus", "brich", "ab",
    "hör", "hold", "höre",
    // So versteht Parakeet ein kurzes „Stopp“ öfter.
    "shop", "schopp", "stob",
];
const FILLER: [&str; 40] = [
    "bitte", "please", "jetzt", "now", "sofort", "immediately", "it", "that", "this", "the", "das", "den", "die", "alles", "everything", "all",
    "agent", "stoop", "hey", "okay", "ok", "mal", "doch", "damit", "right", "away", "oh", "äh", "uh", "und", "and", "on", "a", "just", "einfach",
    "sofortiger", "task", "run", "job", "aufgabe",
];
const APPROVAL: [&str; 14] =
    ["ja", "yes", "yeah", "yep", "jo", "allow", "erlauben", "erlaube", "ok", "okay", "mach", "genau", "sure", "do"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    /// Nichts verstanden
    Nothing,
    /// Nur anhalten
    Stop,
    /// Ein Ja. Ob es eine Rückfrage beantworten soll, entscheidet der Aufrufer.
    Approval,
    /// Anhalten und danach diesen Auftrag ausführen
    Command,
}

pub fn words(text: &str) -> Vec<String> {
    let clean: String = text.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' }).collect();
    clean.split_whitespace().map(str::to_owned).collect()
}

fn all(words: &[String], lists: [&[&str]; 2]) -> bool {
    !words.is_empty() && words.iter().all(|word| lists.iter().any(|list| list.contains(&word.as_str())))
}

/// Ob der Satz eindeutig nur anhalten will.
pub fn is_stop(text: &str) -> bool {
    let words = words(text);
    all(&words, [&STOP, &FILLER]) && !all(&words, [&FILLER, &[]])
}

pub fn meaning(text: &str) -> Meaning {
    let words = words(text);
    match words.len() {
        0 => Meaning::Nothing,
        1..=4 if all(&words, [&APPROVAL, &["bitte", "please", "das", "it", "go", "ahead"]]) => Meaning::Approval,
        // Ein einzelnes Wort ist kein brauchbarer Auftrag, aber oft ein verhörtes „Stopp“.
        1 => Meaning::Stop,
        _ if is_stop(text) => Meaning::Stop,
        _ => Meaning::Command,
    }
}

/// Ob das nach der Antwort auf eine Rückfrage klingt, auch halb verhört („Ja, erlauben“ als „Yeah, eleven“).
pub fn is_answer(text: &str) -> bool {
    let words = words(text);
    meaning(text) == Meaning::Approval || words.len() <= 3 && words.first().is_some_and(|word| APPROVAL.contains(&word.as_str()))
}

/// Ob ein Ergebnis deutsch vorgelesen werden soll.
pub fn is_german(text: &str) -> bool {
    const GERMAN: [&str; 24] = [
        "der", "die", "das", "und", "ist", "ich", "nicht", "ein", "eine", "wurde", "habe", "hat", "mit", "auf", "für", "zu", "den", "dem", "im",
        "sind", "geöffnet", "fertig", "zeigt", "jetzt",
    ];
    let words = words(text);
    let hits = words.iter().filter(|word| GERMAN.contains(&word.as_str())).count();
    text.contains(['ä', 'ö', 'ü', 'ß', 'Ä', 'Ö', 'Ü']) || hits * 6 > words.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_words_and_commands() {
        for text in [
            "Stopp!", "Stop.", "stopp, stopp!", "Halt!", "Abbrechen!", "Nein, abbrechen!", "Hör auf!", "Hör jetzt bitte auf damit.", "Cancel that.",
            "Stop it now!", "Abort!", "Okay stop.", "Brich das ab!", "Stop everything.",
        ] {
            assert_eq!(meaning(text), Meaning::Stop, "{text}");
        }
        // So hat Parakeet „Stopp“, „Halt“ und „Cancel“ mit einer schlechten Stimme verstanden.
        for text in ["Shop.", "sep", "Heißt", "Oppression.", "Chopstop", "Council.", "Top."] {
            assert_eq!(meaning(text), Meaning::Stop, "{text}");
        }
        for text in [
            "Öffne den Taschenrechner.", "Stopp, öffne stattdessen Firefox.", "Scroll weiter nach unten.", "Stop the music player", "Open settings",
            "Schreib nicht zu viel.",
        ] {
            assert_eq!(meaning(text), Meaning::Command, "{text}");
        }
        for text in ["Ja.", "Yes please", "Okay.", "Ja, mach das."] {
            assert_eq!(meaning(text), Meaning::Approval, "{text}");
        }
        assert_eq!(meaning(" … "), Meaning::Nothing);
        assert!(is_answer("Yeah, eleven.") && is_answer("Ja, mach das bitte."));
        assert!(!is_answer("Nein") && !is_answer("Öffne Firefox") && !is_answer("Okay, öffne stattdessen Firefox") && !is_answer(""));
    }

    #[test]
    fn picks_the_voice() {
        assert!(is_german("Der Taschenrechner zeigt 69.104."));
        assert!(is_german("Erledigt, Bluetooth ist aus."));
        assert!(!is_german("The calculator shows 69,104."));
        assert!(!is_german("Done."));
    }
}
