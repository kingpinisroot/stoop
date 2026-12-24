//! Einstellungen und Umgebungsvariablen. Full Access und Hands-free stehen hier bewusst nicht:
//! Beide beginnen nach jedem Start ausgeschaltet.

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

    /// Kürzel für die Spracherkennung. Ohne Angabe erkennt sie die Sprache selbst.
    pub fn code(self) -> Option<&'static str> {
        [None, Some("de"), Some("en")][self as usize]
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    /// Kennung aus [`crate::voice::stt::Backend`].
    pub speech_model: String,
    pub speak_results: bool,
    /// Solange hier nichts steht, gilt `STOOP_PROFILE`.
    pub turbo: Option<bool>,
}

/// Das Profil des Agenten mit dem schnellsten Modell.
pub const TURBO: &str = "turbo";

impl Settings {
    pub fn is_turbo(&self) -> bool {
        self.turbo.unwrap_or_else(|| secret("STOOP_PROFILE").is_some_and(|profile| profile == TURBO))
    }

    pub fn load() -> Self {
        fs::read(path()).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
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

/// Der Ordner von stoop unter einem der XDG-Verzeichnisse.
pub fn folder(variable: &str, default: &str) -> PathBuf {
    let base = env::var_os(variable).filter(|value| !value.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(default)).join("stoop")
}

/// Wert aus der Umgebung oder aus `~/.config/stoop/.env`, wie beim Agenten.
pub fn secret(name: &str) -> Option<String> {
    let value = env::var(name).ok().or_else(|| {
        let file = fs::read_to_string(folder("XDG_CONFIG_HOME", ".config").join(".env")).ok()?;
        let line = file.lines().find_map(|line| line.trim().strip_prefix(name)?.trim_start().strip_prefix('='))?;
        Some(line.trim().trim_matches(['"', '\'']).to_owned())
    });
    value.filter(|value| !value.is_empty())
}
