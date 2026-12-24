//! Liest Ergebnisse über die Sprachausgabe des Systems vor (`spd-say`), lokal und ohne eigenes Modell.

use std::{process::Stdio, time::Duration};

use tokio::{process::Command, time::timeout};

use crate::settings::Language;

use super::words::is_german;

/// Längere Texte liest niemand gern zu Ende mit.
const LONGEST: usize = 400;

pub fn is_available() -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|folder| folder.join("spd-say").exists()))
}

/// Kehrt zurück, wenn der Text gesprochen oder mit [`hush`] abgebrochen ist.
pub async fn say(text: String, language: Language) {
    let code = language.code().unwrap_or(if is_german(&text) { "de" } else { "en" });
    let short: String = text.chars().take(LONGEST).collect();
    // Ohne Tonausgabe wartet `spd-say` für immer, und so lange hörte Hands-free nur auf „Stopp“.
    let limit = Duration::from_millis(5000 + 100 * short.chars().count() as u64);
    let said = Command::new("spd-say").args(["--wait", "--language", code, "--", &short]).stdin(Stdio::null()).kill_on_drop(true).status();
    match timeout(limit, said).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => eprintln!("spd-say: {e}"),
        Err(_) => hush(),
    }
}

pub fn hush() {
    let _ = std::process::Command::new("spd-say")
        .arg("--cancel")
        .stdin(Stdio::null())
        .spawn()
        .map(|mut child| std::thread::spawn(move || child.wait()));
}
