//! Was ein gesprochener Satz für einen laufenden Agenten bedeutet.
//!
//! Die Regel dahinter: Ein Verhörer darf nie dazu führen, dass der Agent weitermacht. Kurze Wörter versteht jede
//! Spracherkennung manchmal falsch („Stopp“ als „Shop“). Deshalb hält jede Sprache den Agenten an.

/// Halten allein oder mit Füllwörtern an.
const STOP: [&str; 42] = [
    "stop",
    "stopp",
    "stoppe",
    "stoppen",
    "stoppt",
    "halt",
    "anhalten",
    "abbrechen",
    "abbruch",
    "aufhören",
    "auf",
    "cancel",
    "abort",
    "quit",
    "pause",
    "wait",
    "warte",
    "warten",
    "enough",
    "genug",
    "schluss",
    "ende",
    "nein",
    "no",
    "nicht",
    "stops",
    "stopping",
    "aus",
    "brich",
    "ab",
    "hör",
    "hold",
    "höre",
    // So versteht Parakeet ein kurzes „Stopp“ öfter.
    "shop",
    "schopp",
    "stob",
    "top",
    "topp",
    "chop",
    "hop",
    "hopp",
    "stock",
];
const FILLER: [&str; 40] = [
    "bitte",
    "please",
    "jetzt",
    "now",
    "sofort",
    "immediately",
    "it",
    "that",
    "this",
    "the",
    "das",
    "den",
    "die",
    "alles",
    "everything",
    "all",
    "agent",
    "stoop",
    "hey",
    "okay",
    "ok",
    "mal",
    "doch",
    "damit",
    "right",
    "away",
    "oh",
    "äh",
    "uh",
    "und",
    "and",
    "on",
    "a",
    "just",
    "einfach",
    "sofortiger",
    "task",
    "run",
    "job",
    "aufgabe",
];
const APPROVAL: [&str; 14] =
    ["ja", "yes", "yeah", "yep", "jo", "allow", "erlauben", "erlaube", "ok", "okay", "mach", "genau", "sure", "do"];

/// Am Satzende halten nur diese an, „Mach Bluetooth aus“ ist ein Auftrag.
const LAST: [&str; 7] = ["stop", "stopp", "halt", "abbrechen", "abbruch", "cancel", "abort"];
/// Was nach dem „Stopp“ noch kommen darf.
const AFTERWARDS: [&str; 12] = ["it", "that", "now", "please", "everything", "bitte", "jetzt", "sofort", "das", "alles", "mal", "doch"];
/// Damit beginnen Wörter, nach denen „Stopp“ die Beschriftung eines Knopfs oder ein Text ist.
const QUOTING: [&str; 13] =
    ["klick", "click", "drück", "press", "tipp", "tap", "type", "wähl", "select", "choose", "schreib", "write", "button"];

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

/// Ob der Text anhalten will: Sein letzter Satz besteht nur daraus, oder er endet damit. Wer „Öffne den Rechner …
/// stopp!“ in einem Atemzug sagt, will keinen neuen Lauf. „Klick auf Abbrechen“ bleibt ein Auftrag.
pub fn is_stop(text: &str) -> bool {
    let sentence = text.split(['.', '!', '?', '…']).map(words).rfind(|sentence| !sentence.is_empty()).unwrap_or_default();
    let only = all(&sentence, [&STOP, &FILLER]) && !all(&sentence, [&FILLER, &[]]);
    let words = words(text);
    let last = words.iter().rfind(|word| !AFTERWARDS.contains(&word.as_str()));
    let quoted = || words.iter().any(|word| QUOTING.iter().any(|start| word.starts_with(start)));
    only || last.is_some_and(|word| LAST.contains(&word.as_str())) && !quoted()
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
        "der",
        "die",
        "das",
        "und",
        "ist",
        "ich",
        "nicht",
        "ein",
        "eine",
        "wurde",
        "habe",
        "hat",
        "mit",
        "auf",
        "für",
        "zu",
        "den",
        "dem",
        "im",
        "sind",
        "geöffnet",
        "fertig",
        "zeigt",
        "jetzt",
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
            "Stopp!",
            "Stop.",
            "stopp, stopp!",
            "Halt!",
            "Abbrechen!",
            "Nein, abbrechen!",
            "Hör auf!",
            "Hör jetzt bitte auf damit.",
            "Cancel that.",
            "Stop it now!",
            "Abort!",
            "Okay stop.",
            "Brich das ab!",
            "Stop everything.",
            // Ohne Pause nach einem anderen Satz, oder mit einem Geräusch davor
            "Open the calculator and compute twelve times. Stop it!",
            "Open the calculator and stop.",
            "Chop stop.",
            "Öffne den Rechner, nein, stopp bitte!",
            "Press the button. Stop!",
            // Verhörtes „Stop it“ und „Stopp“ am Ende
            "Top it.",
            "Open the calculator and compute 12 times 12. Top it.",
            "Öffne den Rechner. Shop.",
        ] {
            assert_eq!(meaning(text), Meaning::Stop, "{text}");
        }
        // So hat Parakeet „Stopp“, „Halt“ und „Cancel“ mit einer schlechten Stimme verstanden.
        for text in ["Shop.", "sep", "Heißt", "Oppression.", "Chopstop", "Council.", "Top."] {
            assert_eq!(meaning(text), Meaning::Stop, "{text}");
        }
        for text in [
            "Öffne den Taschenrechner.",
            "Stopp, öffne stattdessen Firefox.",
            "Scroll weiter nach unten.",
            "Stop the music player",
            "Open settings",
            "Schreib nicht zu viel.",
            "Klick auf Abbrechen.",
            "Press stop now",
            "Mach Bluetooth aus.",
            "Open the shop",
            "Scroll to the top",
            "Öffne Firefox. Und dann den Rechner.",
            "Open example.com",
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
