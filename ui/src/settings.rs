//! Settings and environment variables. Full Access and hands-free are deliberately not here:
//! Both start turned off after every launch.

use std::{env, fs, path::PathBuf};

use serde::{Deserialize, Serialize};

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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    /// Identifier from [`crate::voice::stt::Backend`].
    pub speech_model: String,
    pub speak_results: bool,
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

    pub fn load() -> Self {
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
