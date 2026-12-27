//! Settings and environment variables. Full Access and hands-free are deliberately not here:
//! Both start turned off after every launch.

use std::{env, fs, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::voice::{
    piper::{VOICES, Voice},
    words::is_german,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Auto,
    De,
    En,
}

impl Language {
    pub const ALL: [Self; 3] = [Self::Auto, Self::De, Self::En];

    pub fn name(self) -> &'static str {
        ["Auto", "DE", "EN"][self as usize]
    }

    /// Code for speech recognition. Without a code, it detects the language itself.
    pub fn code(self) -> Option<&'static str> {
        [None, Some("de"), Some("en")][self as usize]
    }
}

/// Who reads results aloud. Without Piper or its voice, the system does it anyway.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Piper,
    System,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    /// Identifier from [`crate::voice::stt::Backend`].
    pub speech_model: String,
    pub speak_results: bool,
    pub speech_engine: Engine,
    /// Automatic follows `language` and the text. Otherwise everything is read in this one.
    pub speech_language: Language,
    /// Identifiers from [`VOICES`]. An unknown one stands for the first voice of its language.
    pub german_voice: String,
    pub english_voice: String,
    /// As long as nothing is set here, `STOOP_PROFILE` applies.
    pub turbo: Option<bool>,
    pub orb_hidden: bool,
    /// Where you put the floating orb
    pub orb_at: Option<(i32, i32)>,
    /// Do not show where the agent clicks.
    pub marker_hidden: bool,
    /// You did not want the shortcut, so GNOME does not ask at every start.
    pub no_shortcut: bool,
}

/// The agent profile with the fastest model.
const TURBO: &str = "turbo";

impl Settings {
    pub fn is_turbo(&self) -> bool {
        self.turbo.unwrap_or_else(|| secret("STOOP_PROFILE").is_some_and(|profile| profile == TURBO))
    }

    /// German or English, whichever this text is read in
    pub fn spoken(&self, text: &str) -> Language {
        match (self.speech_language, self.language) {
            (Language::Auto, Language::Auto) if is_german(text) => Language::De,
            (Language::Auto, Language::Auto) => Language::En,
            (Language::Auto, fixed) | (fixed, _) => fixed,
        }
    }

    /// The chosen voice of this language
    pub fn voice(&self, language: Language) -> &'static Voice {
        let id = if language == Language::De { &self.german_voice } else { &self.english_voice };
        let mut voices = VOICES.iter().filter(|voice| voice.language == language);
        voices.clone().find(|voice| voice.id == id).or_else(|| voices.next()).unwrap_or(&VOICES[0])
    }

    pub fn choose(&mut self, voice: &Voice) {
        let id = if voice.language == Language::De { &mut self.german_voice } else { &mut self.english_voice };
        *id = voice.id.into();
    }

    pub fn load() -> Self {
        if cfg!(test) {
            return Self::default();
        }
        fs::read(path()).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        if cfg!(test) {
            return; // Tests must not overwrite the settings of whoever runs them.
        }
        let path = path();
        let _ = fs::create_dir_all(path.parent().unwrap_or(&path));
        if let Err(e) = fs::write(&path, serde_json::to_vec_pretty(self).unwrap_or_default()) {
            eprintln!("Settings not saved: {e}");
        }
    }
}

fn path() -> PathBuf {
    folder("XDG_CONFIG_HOME", ".config").join("control-center.json")
}

/// The stoop folder under one of the XDG directories.
pub fn folder(variable: &str, default: &str) -> PathBuf {
    let base = env::var_os(variable).filter(|value| !value.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(default)).join("stoop")
}

/// The file with the keys. Tests get a path that can neither be read nor written, they must never see the real one.
pub fn env_file() -> PathBuf {
    if cfg!(test) { "/dev/null/stoop/.env".into() } else { folder("XDG_CONFIG_HOME", ".config").join(".env") }
}

/// Value from the environment or from `~/.config/stoop/.env`, as with the agent.
pub fn secret(name: &str) -> Option<String> {
    let value = env::var(name).ok().or_else(|| crate::env::value(&crate::env::read(&env_file()).ok()?, name));
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_before_the_voices_still_count() {
        let old = r#"{ "language": "de", "speech_model": "whisper-small", "speak_results": true, "turbo": true, "orb_hidden": true,
                       "orb_at": [5, 6], "marker_hidden": true, "no_shortcut": true }"#;
        let mut settings: Settings = serde_json::from_str(old).unwrap();
        let expected = Settings {
            language: Language::De,
            speech_model: "whisper-small".into(),
            speak_results: true,
            turbo: Some(true),
            orb_hidden: true,
            orb_at: Some((5, 6)),
            marker_hidden: true,
            no_shortcut: true,
            ..Settings::default()
        };
        assert_eq!(settings, expected);
        assert_eq!((settings.speech_engine, settings.speech_language), (Engine::Piper, Language::Auto));
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap(), Settings::default());
        // And what is chosen now is there again after the next start.
        settings.choose(&VOICES[1]);
        (settings.speech_engine, settings.speech_language) = (Engine::System, Language::En);
        assert_eq!(serde_json::from_slice::<Settings>(&serde_json::to_vec_pretty(&settings).unwrap()).unwrap(), settings);
    }

    #[test]
    fn the_language_of_the_text_picks_the_voice_unless_you_do() {
        let (german, english) = ("Der Taschenrechner zeigt 69.104.", "The calculator shows 69,104.");
        let mut settings = Settings::default();
        let spoken = |settings: &Settings| [german, english].map(|text| settings.spoken(text));
        assert_eq!(spoken(&settings), [Language::De, Language::En]);
        // Automatic also respects the language you speak in.
        settings.language = Language::De;
        assert_eq!(spoken(&settings), [Language::De; 2]);
        // By hand wins over everything.
        settings.speech_language = Language::En;
        assert_eq!(spoken(&settings), [Language::En; 2]);
        (settings.language, settings.speech_language) = (Language::Auto, Language::De);
        assert_eq!(spoken(&settings), [Language::De; 2]);
    }

    #[test]
    fn every_language_has_its_own_voice() {
        let mut settings = Settings::default();
        for language in [Language::De, Language::En] {
            assert_eq!(settings.voice(language).language, language);
        }
        for voice in &VOICES {
            let other = if voice.language == Language::De { Language::En } else { Language::De };
            let before = settings.voice(other);
            settings.choose(voice);
            assert_eq!((settings.voice(voice.language), settings.voice(other)), (voice, before));
        }
        // A voice that is gone from the list, or one of the other language
        for id in ["de_DE-nobody-low", "en_US-amy-medium"] {
            settings.german_voice = id.into();
            assert_eq!(settings.voice(Language::De), &VOICES[0]);
        }
    }
}
