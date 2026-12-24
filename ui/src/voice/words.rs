//! Was ein gesprochener Satz bedeutet und ob er stoop gilt.
//!
//! Die Regel dahinter: Ein Verhörer darf nie dazu führen, dass der Agent weitermacht. Kurze Wörter versteht jede
//! Spracherkennung manchmal falsch („Stopp“ als „Shop“). Deshalb hält ein einzelnes unverstandenes Wort ihn an.

/// Halten allein oder mit Füllwörtern an.
const STOP: [&str; 37] = [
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
const FILLER: [&str; 41] = [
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
    "kurz",
];
/// Eines aus der ersten Liste muss vorkommen, daneben nur die zweite und [`FILLER`].
const PAUSE: [&[&str]; 2] = [
    &["pause", "paused", "ause", "phase", "faze", "pausiere", "pausieren", "pausier", "warte", "warten", "wait", "moment", "hold"],
    &["mach", "mache", "machen", "eine", "einen", "for", "one", "second", "sec", "minute", "sekunde"],
];
const RESUME: [&[&str]; 2] = [
    &["weiter", "weitermachen", "fortsetzen", "fortfahren", "fort", "continue", "resume", "unpause", "go on", "carry on", "keep going"],
    &[
        "mach", "mache", "machen", "setz", "setze", "fahr", "fahre", "geht", "geht's", "go", "carry", "keep", "going", "kannst", "du",
        "you", "can",
    ],
];
const APPROVAL: [&str; 14] =
    ["ja", "yes", "yeah", "yep", "jo", "allow", "erlauben", "erlaube", "ok", "okay", "mach", "genau", "sure", "do"];

/// Am Satzende halten nur diese an, „Mach Bluetooth aus“ ist ein Auftrag.
const LAST: [&str; 7] = ["stop", "stopp", "halt", "abbrechen", "abbruch", "cancel", "abort"];
/// Was nach dem „Stopp“ noch kommen darf.
const AFTERWARDS: [&str; 12] = ["it", "that", "now", "please", "everything", "bitte", "jetzt", "sofort", "das", "alles", "mal", "doch"];
/// Steht oft ohne Komma vor einem „Stopp“.
const LEAD: [&str; 5] = ["nein", "nee", "no", "falsch", "wrong"];
/// Nach diesen Wörtern ist „stop“ kein Befehl.
const NO_STOP: [&str; 8] = ["bus", "tram", "train", "next", "nearest", "don't", "dont", "non"];
/// Damit beginnen Wörter, nach denen „Stopp“ die Beschriftung eines Knopfs oder ein Text ist.
const QUOTING: [&str; 13] =
    ["klick", "click", "drück", "press", "tipp", "tap", "type", "wähl", "select", "choose", "schreib", "write", "button"];

/// Damit beginnt ein Satz, der stoop gilt. Hinter dem Namen steht, wie Parakeet ihn bei sechs Stimmen noch verstand.
/// „So“, „Zu“ und „Stop“ fehlen, denn damit beginnen auch andere Sätze.
const NAME: [&str; 10] = ["stoop", "stoops", "stoup", "stoob", "zoop", "zoup", "shoop", "stup", "stupe", "stub"];
/// Die ersten davon sind sonst kein Wort. Die übrigen könnten auch der Anfang eines anderen sein.
const CLEAR: usize = 7;
/// Auch so versteht Parakeet den Namen bei manchen Stimmen. Diese Wörter gibt es aber wirklich, deshalb zählen sie nur
/// direkt vor einem Befehl: „Tube scroll down“, nicht „Tube strikes are back“.
const LIKELY: [&str; 7] = ["stu", "stew", "soup", "tube", "tub", "tup", "dupe"];
const ORDER: &str = "öffne schreib schreibe scroll scrolle klick klicke such suche starte schließ schließe tipp tippe zeig zeige \
    geh gehe spiel spiele lösch lösche kopier kopiere füg füge drück drücke wechsel wechsle lies lade stell \
    stelle schalte mach mache wähl wähle markier markiere open tell type write click search start close show go \
    play delete copy paste press switch read set turn find select launch run send download save create make look";
/// So klebt der Name am nächsten Wort („Stubscroll weiter“), außer in [`NOT_NAME`].
const GLUED: [&str; 3] = ["stoop", "stup", "stub"];
const NOT_NAME: [&str; 6] = ["stupid", "stubb", "stube", "stupor", "stupen", "stups"];
/// Darf vor dem Namen stehen.
const CALL: [&str; 9] = ["hey", "hi", "hallo", "hello", "okay", "ok", "ja", "yes", "so"];

/// Danach kommt noch etwas.
const OPEN: [&str; 66] = [
    "und", "oder", "aber", "dass", "weil", "wenn", "ob", "also", "dann", "sondern", "denn", "als", "wie", "wo", "der", "die", "das", "den",
    "dem", "des", "ein", "eine", "einen", "einem", "einer", "mein", "meine", "meinen", "im", "in", "auf", "an", "am", "mit", "für", "von",
    "vom", "zu", "zum", "zur", "bei", "beim", "nach", "ähm", "äh", "and", "or", "but", "that", "because", "if", "then", "the", "a", "an",
    "my", "to", "of", "with", "for", "from", "at", "into", "um", "uh", "so",
];
/// Sagt man auch mal allein zu anderen oder vor sich hin. Ein verhörtes „Stopp“ klingt anders.
const TALK: [&str; 34] = [
    "also", "hm", "hmm", "mhm", "aha", "ach", "na", "naja", "tja", "äh", "ähm", "uh", "um", "oh", "wow", "danke", "thanks", "was", "what",
    "wie", "hä", "tschüss", "bye", "stimmt", "gut", "good", "super", "cool", "nice", "klar", "krass", "scheiße", "shit", "fertig",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    /// Nichts verstanden
    Nothing,
    /// Nur anhalten
    Stop,
    /// Ruhen lassen, bis [`Meaning::Resume`] kommt
    Pause,
    Resume,
    /// Ein Ja. Ob es eine Rückfrage beantworten soll, entscheidet der Aufrufer.
    Approval,
    /// Anhalten und danach diesen Auftrag ausführen
    Command,
}

pub fn words(text: &str) -> Vec<String> {
    let clean: String =
        text.to_lowercase().replace('’', "'").chars().map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' }).collect();
    clean.split_whitespace().map(str::to_owned).collect()
}

/// Ob mindestens ein Wort aus `needed` vorkommt und sonst nur Wörter aus `allowed` und [`FILLER`].
fn only(words: &[String], needed: &[&str], allowed: &[&[&str]]) -> bool {
    let is_needed = |word: &String| needed.contains(&word.as_str());
    let pairs = words.windows(2).map(|pair| pair.join(" "));
    (words.iter().any(is_needed) || pairs.into_iter().any(|pair| needed.contains(&pair.as_str())))
        && words
            .iter()
            .all(|word| is_needed(word) || FILLER.contains(&word.as_str()) || allowed.iter().any(|list| list.contains(&word.as_str())))
}

/// „Hey Stoop“ wird manchmal ein Wort, bei deutschen Stimmen auch „Heißtube“.
fn is_called(word: &str) -> bool {
    let name = ["heiß", "high", "hey"].iter().find_map(|call| word.strip_prefix(call)).unwrap_or_default();
    word.ends_with("stoop") || ["toop", "tub", "tube", "tup", "stub", "stube", "stup"].contains(&name)
}

/// Ob das ein Befehl ist und nicht irgendein Satz.
fn orders(text: &str) -> bool {
    let words = words(text);
    words.first().is_some_and(|first| ORDER.split(' ').any(|order| order == first))
        || halts(&words)
        || matches!(meaning(text), Meaning::Pause | Meaning::Resume)
}

/// Was hinter dem Namen kommt. Ohne den Namen am Anfang gilt der Satz jemand anderem.
pub fn after_name(text: &str) -> Option<&str> {
    let mut rest = text;
    for _ in 0..3 {
        rest = rest.trim_start_matches(|c: char| !c.is_alphanumeric());
        let end = rest.find(|c: char| !c.is_alphanumeric()).unwrap_or(rest.len());
        let word = rest[..end].to_lowercase();
        let is_glued =
            |start: &&&str| word.len() > start.len() + 2 && word.starts_with(**start) && !NOT_NAME.iter().any(|not| word.starts_with(not));
        let cut = if NAME.contains(&word.as_str()) || is_called(&word) || LIKELY.contains(&word.as_str()) && orders(&rest[end..]) {
            end
        } else if let Some(start) = GLUED.iter().find(is_glued) {
            start.len()
        } else if CALL.contains(&word.as_str()) {
            rest = &rest[end..];
            continue;
        } else {
            return None;
        };
        return Some(rest[cut..].trim_start_matches(|c: char| !c.is_alphanumeric()));
    }
    None
}

/// Ob der Name so deutlich fiel, dass ihn auch ein späteres Verhören nicht mehr infrage stellt. Aus einem „Stup“ mitten
/// im Wort wird sonst am Ende „Stupide Idee“.
pub fn is_clear_name(text: &str) -> bool {
    words(text).iter().take(3).any(|word| NAME[..CLEAR].contains(&word.as_str()) || word.starts_with("stoop") || is_called(word))
}

fn sentences(text: &str) -> impl DoubleEndedIterator<Item = Vec<String>> {
    text.split(['.', '!', '?', '…']).map(words).filter(|sentence| !sentence.is_empty())
}

fn halts(sentence: &[String]) -> bool {
    let has = |list: &[&str]| sentence.iter().any(|word| list.contains(&word.as_str()));
    // „Mach das auf“ und „Mach den Shop auf“ sind Aufträge, „Mach Schluss“ nicht.
    only(sentence, &STOP, &PAUSE) && (!has(&["mach", "mache", "machen"]) || has(&LAST) || has(&["schluss", "ende", "aufhören", "genug"]))
}

/// „Nicht weitermachen“
fn forbids(clause: &[String]) -> bool {
    const NOT: [&str; 5] = ["nicht", "not", "don't", "never", "nie"];
    clause.iter().any(|word| NOT.contains(&word.as_str())) && only(clause, RESUME[0], &[RESUME[1], &NOT, &["do", "mehr"]])
}

/// Ein Teilsatz, der nichts als ein klares „Stopp“ ist, auch „hör auf“ oder „brich ab“.
fn is_firm(clause: &[String]) -> bool {
    const FIRM: [&str; 6] = ["stoppe", "stoppen", "aufhören", "anhalten", "quit", "schluss"];
    let count = |list: &[&str]| clause.iter().filter(|word| list.contains(&word.as_str())).count();
    halts(clause) && (count(&LAST) + count(&FIRM) > 0 || count(&STOP) > 1) || forbids(clause)
}

fn clauses(text: &str) -> impl DoubleEndedIterator<Item = Vec<String>> {
    text.split([',', '.', '!', '?', '…', ';', '–', '—']).map(words).filter(|clause| !clause.is_empty())
}

/// Ob nichts als Anhalten gemeint ist, auch mit schwachen Wörtern wie „nein“ oder „genug“.
pub fn is_only_stop(text: &str) -> bool {
    halts(&words(text))
}

/// Ob der Satz mittendrin hängt, zum Beispiel nach „und“ oder „dass“. Parakeet setzt dann auch keinen Punkt. Ein Wort
/// allein ist noch kein Auftrag.
pub fn is_unfinished(text: &str) -> bool {
    let text = text.trim_end();
    words(text).len() == 1
        || text.ends_with([',', ':', '-', '…'])
        || !text.ends_with(['.', '!', '?']) && words(text).last().is_some_and(|word| OPEN.contains(&word.as_str()))
}

/// Ob der Text mit einem klaren „Stopp“ für sich beginnt. Was danach kommt, gilt nicht mehr.
fn opens_with_stop(text: &str) -> bool {
    clauses(text).next().is_some_and(|clause| is_firm(&clause))
}

/// Ob der letzte Teilsatz ein klares „Stopp“ für sich ist: „Das ist falsch, stopp!“
fn ends_with_stop(text: &str) -> bool {
    clauses(text).next_back().is_some_and(|clause| is_firm(&clause))
}

/// Ein klares „Stopp“, solange ein Agent läuft, auch ohne Namen davor. Dann zählt es an jeder Stelle, an der es für sich
/// steht, denn einmal zu oft anzuhalten schadet nicht. Einzelne Wörter wie „nein“ sagt man auch zu anderen.
pub fn is_urgent(text: &str) -> bool {
    let words = words(text);
    let is_word = |at: Option<usize>| at.is_some_and(|at| ["stop", "stopp"].contains(&words[at].as_str()));
    // Satzzeichen fehlen oft: „Nein stopp das ist falsch“, „Das ist falsch stopp“
    let first = words.iter().position(|word| ![&LEAD[..], &CALL[..], &TALK[..]].iter().any(|list| list.contains(&word.as_str())));
    let last = words.iter().rposition(|word| !AFTERWARDS.contains(&word.as_str()));
    let is_told = |at: usize| at > 0 && (words[at - 1] == "not" || NO_STOP.contains(&words[at - 1].as_str()));
    clauses(text).any(|clause| is_firm(&clause))
        || text.split(':').map(self::words).any(|part| is_firm(&part))
        || sentences(text).next_back().is_some_and(|last| is_firm(&last))
        || is_word(first)
        || is_word(last) && !last.is_some_and(is_told)
}

/// Ob der Text anhalten will: Sein erster oder letzter Satz besteht nur daraus, oder er endet damit. Wer „Öffne den
/// Rechner … stopp!“ in einem Atemzug sagt, will keinen neuen Lauf, und nach „Stopp!“ gilt auch der Rest nicht mehr.
/// „Klick auf Abbrechen“ bleibt ein Auftrag.
pub fn is_stop(text: &str) -> bool {
    let words = words(text);
    let last = words.iter().rposition(|word| !AFTERWARDS.contains(&word.as_str()));
    let quoted = || words.iter().any(|word| QUOTING.iter().any(|start| word.starts_with(start)));
    // „Show me the nearest bus stop“
    let is_place = |at: usize| at > 0 && NO_STOP.contains(&words[at - 1].as_str());
    opens_with_stop(text)
        || ends_with_stop(text)
        // Ein „Nein.“ am Ende von „Schreib Anna: Hast du Zeit? Nein.“ gehört zum Text.
        || sentences(text).next_back().is_some_and(|last| halts(&last)) && !quoted()
        || last.is_some_and(|at| LAST.contains(&words[at].as_str()) && !is_place(at)) && !quoted()
}

/// Ein „Weiter“, das auch ohne den Namen zählt. „Und weiter?“ oder „Go on“ sagt man auch zu anderen.
pub fn is_clear_resume(text: &str) -> bool {
    let words = words(text);
    let clear = ["weiter", "weitermachen", "fortsetzen", "fortfahren", "continue", "resume", "unpause"];
    meaning(text) == Meaning::Resume
        && !text.contains('?')
        && words.iter().any(|word| clear.contains(&word.as_str()))
        // „Mach du mal weiter“ gilt meist jemandem im Raum.
        && !words.iter().any(|word| ["und", "and", "du", "you"].contains(&word.as_str()))
}

pub fn meaning(text: &str) -> Meaning {
    let words = words(text);
    match words.len() {
        0 => Meaning::Nothing,
        _ if only(&words, PAUSE[0], &PAUSE) => Meaning::Pause,
        _ if only(&words, RESUME[0], &RESUME) => Meaning::Resume,
        1..=4
            if words.iter().all(|word| {
                APPROVAL.contains(&word.as_str()) || ["bitte", "please", "das", "it", "go", "ahead"].contains(&word.as_str())
            }) =>
        {
            Meaning::Approval
        }
        // Ein einzelnes Wort ist kein brauchbarer Auftrag, aber oft ein verhörtes „Stopp“.
        1 => Meaning::Stop,
        _ if is_stop(text) => Meaning::Stop,
        _ => Meaning::Command,
    }
}

/// Ein Wort für sich, das weder Zustimmung noch Füllwort ist. In einer Pause gesprochen ist es oft ein verhörtes „Stopp“.
pub fn is_odd(text: &str) -> bool {
    let words = words(text);
    words.len() == 1
        && ![&APPROVAL[..], &FILLER[..], &CALL[..], &NAME[..], &LIKELY[..], &TALK[..]].iter().any(|list| list.contains(&words[0].as_str()))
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
            // Was danach noch kommt, ist kein neuer Auftrag.
            "Stopp, öffne stattdessen Firefox.",
            "Stopp! Ich meinte den anderen Chat.",
            "Nein, warte, stopp!",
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
            "Mach Schluss!",
            "Mach das aus, stopp!",
            "Schreib Anna: Hast du Zeit? Stopp!",
        ] {
            assert_eq!(meaning(text), Meaning::Stop, "{text}");
        }
        // So hat Parakeet „Stopp“, „Halt“ und „Cancel“ mit einer schlechten Stimme verstanden.
        for text in ["Shop.", "sep", "Heißt", "Oppression.", "Chopstop", "Council.", "Top."] {
            assert_eq!(meaning(text), Meaning::Stop, "{text}");
        }
        for text in [
            "Öffne den Taschenrechner.",
            "Nein, öffne stattdessen Firefox.",
            "Pause the music",
            "Wait for the download and open it",
            "Geh auf die nächste Seite",
            "Go away from this page",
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
            "Mach das auf.",
            "Mach das aus!",
            "Mach den Shop auf.",
            "Show me the nearest bus stop.",
            "Play Don't Stop.",
            "Play Don’t Stop.",
            "Schreib Anna: Hast du Zeit? Nein.",
        ] {
            assert_eq!(meaning(text), Meaning::Command, "{text}");
        }
        for text in ["Ja.", "Yes please", "Okay.", "Ja, mach das."] {
            assert_eq!(meaning(text), Meaning::Approval, "{text}");
        }
        for text in ["Pause!", "Mach mal kurz Pause.", "Warte bitte.", "Wait a second.", "Hold on.", "Moment mal"] {
            assert_eq!(meaning(text), Meaning::Pause, "{text}");
        }
        for text in
            ["Weiter.", "Mach weiter!", "Okay, weiter geht's.", "Continue please.", "Go on.", "Keep going!", "Du kannst weitermachen."]
        {
            assert_eq!(meaning(text), Meaning::Resume, "{text}");
        }
        assert_eq!(meaning(" … "), Meaning::Nothing);
        assert!(is_answer("Yeah, eleven.") && is_answer("Ja, mach das bitte."));
        assert!(!is_answer("Nein") && !is_answer("Öffne Firefox") && !is_answer("Okay, öffne stattdessen Firefox") && !is_answer(""));
    }

    #[test]
    fn only_a_clear_stop_needs_no_name() {
        for text in [
            "Stopp!",
            "Stop.",
            "Halt!",
            "Abbrechen",
            "Hör auf!",
            "Nein, nein.",
            "Ich glaube, das ist falsch. Stopp!",
            "Stopp, warte!",
            "Stop, that is wrong.",
            "Shit, stop!",
            "Ja, stopp!",
            "Das ist falsch, stopp!",
            "Falsches Fenster, abbrechen!",
            "Falsches Fenster, brich ab!",
            "Das ist falsch stopp",
            "Das ist falsch – stopp!",
            "Ich sagte stopp!",
            "Das ist falsch, hör auf!",
            "Das ist falsch. Aufhören!",
            "That's wrong, quit!",
            "Stop don't do that",
            "Stopp das ist falsch",
            "Oh nein stopp das ist das falsche Fenster",
            "Nein, stopp, das ist das falsche Fenster!",
            "Schreib Anna: hör auf!",
            "Nicht weitermachen!",
            "Mach das nicht weiter.",
            "Don't go on.",
            "Ja Stopp",
            "Klick da nicht hin stopp",
            // Schon beim ersten Wort hätte ein Blick während des Sprechens angehalten.
            "Stopp mal den Film",
        ] {
            assert!(is_urgent(text), "{text}");
        }
        for text in [
            "Nein",
            "Warte",
            "auf",
            "Das ist halt",
            "Stell dir vor",
            "The bus did not stop",
            "Er hat nicht gehalten.",
            "Ich komme später, nein",
            "The bus just did not stop",
            "Where is the next stop?",
            "I am not done with it",
            "Mach nicht so weiter wie gestern",
            "",
        ] {
            assert!(!is_urgent(text), "{text}");
        }
        assert!(is_odd("Shop.") && is_odd("Oppression") && !is_odd("Okay.") && !is_odd("Stoop") && !is_odd("so was") && !is_odd("äh"));
    }

    #[test]
    fn a_sentence_can_hang_in_the_middle() {
        for text in ["Kannst du im Composer hinzufügen, dass", "Open the calculator and", "Schreib Anna,", "Öffne den", "Öffne"] {
            assert!(is_unfinished(text), "{text}");
        }
        for text in ["Öffne den Rechner.", "Schalte Bluetooth an.", "Open the settings", ""] {
            assert!(!is_unfinished(text), "{text}");
        }
    }

    #[test]
    fn the_name_is_cut_off() {
        for (text, rest) in [
            ("Stoop, öffne den Rechner.", "öffne den Rechner."),
            ("Hey Stoop! Open the browser.", "Open the browser."),
            ("Okay, hey, stoop open it", "open it"),
            ("Stoop.", ""),
            ("Soup tell Gemini that this is working.", "tell Gemini that this is working."),
            ("Tube scroll down a bit.", "scroll down a bit."),
            ("Dupe open the calculator.", "open the calculator."),
            ("Tup, schreib Anna, dass ich später komme.", "schreib Anna, dass ich später komme."),
            ("Stu Pause.", "Pause."),
            ("Dupe stop.", "stop."),
            ("Zoup, öffne den Browser", "öffne den Browser"),
            ("Heißtoop macht den Browser auf.", "macht den Browser auf."),
            ("HeysTube macht den Browser auf.", "macht den Browser auf."),
            ("Stub, schreib Anna", "schreib Anna"),
            ("Stubscroll weiter nach unten.", "scroll weiter nach unten."),
            ("HeStoop macht den Browser auf.", "macht den Browser auf."),
        ] {
            assert_eq!(after_name(text), Some(rest), "{text}");
        }
        for text in [
            "",
            "Hey",
            "Das Programm heißt Stoop.",
            "Öffne den Rechner",
            "Stupid idea",
            "Stubborn cat",
            "Stopp, das ist falsch",
            "Super, danke",
            "So machen wir das",
            "Soup is ready, come downstairs.",
            "Okay, soup or salad?",
            "Stu, can you call me later?",
            "Tube strikes are back tomorrow.",
            "Studenten haben heute frei.",
            "Soup.",
            "Stu!",
            "The tube is closed.",
            "Hast du den Browser auf?",
            "Heute geht das nicht.",
            "Zoopark ist heute geschlossen.",
            "Stupsnasen sind süß.",
            "Heimatstube Müller hat offen.",
        ] {
            assert_eq!(after_name(text), None, "{text}");
        }
    }

    #[test]
    fn a_half_heard_name_is_not_a_clear_one() {
        assert!(is_clear_name("Stoop") && is_clear_name("Hey Stoop, open") && is_clear_name("HeStoop macht") && is_clear_name("Zoop"));
        assert!(!is_clear_name("Stup") && !is_clear_name("Stub") && !is_clear_name("Soup") && !is_clear_name(""));
        assert!(!is_clear_name("Zoopark") && !is_clear_name("Stubschreib Anna") && is_clear_name("Stoopöffne den Browser"));
    }

    #[test]
    fn only_a_clear_resume_needs_no_name() {
        for text in ["Weiter.", "Mach weiter!", "Okay, weiter geht's.", "Continue please.", "Bitte weitermachen."] {
            assert!(is_clear_resume(text), "{text}");
        }
        for text in [
            "Und weiter?",
            "Weiter?",
            "Go on.",
            "Keep going!",
            "Carry on",
            "Okay und weiter",
            "Mach du mal weiter.",
            "Kannst du weitermachen",
            "Nicht weitermachen.",
            "",
        ] {
            assert!(!is_clear_resume(text), "{text}");
        }
    }

    #[test]
    fn picks_the_voice() {
        assert!(is_german("Der Taschenrechner zeigt 69.104."));
        assert!(is_german("Erledigt, Bluetooth ist aus."));
        assert!(!is_german("The calculator shows 69,104."));
        assert!(!is_german("Done."));
    }
}
