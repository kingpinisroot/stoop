//! Gespeicherte Freigaben, damit GNOME nicht bei jeder Aufgabe fragt. Jedes Token gilt nur einmal;
//! nach jedem Start liefert das Portal ein neues.

use std::{env, fs, io, io::Write, os::unix::fs::OpenOptionsExt, path::PathBuf};

use crate::log;

fn path(name: &str) -> PathBuf {
    let state = env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let state = state.unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    state.join("stoopd").join(format!("token-{name}"))
}

pub fn load(name: &str) -> Option<String> {
    fs::read_to_string(path(name)).ok().filter(|token| !token.is_empty())
}

pub fn store(name: &str, token: Option<&str>) {
    let path = path(name);
    let result = match token {
        None => fs::remove_file(&path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
        Some(token) => (|| {
            fs::create_dir_all(path.parent().expect("the path has a folder"))?;
            let new = path.with_extension("neu");
            let _ = fs::remove_file(&new);
            fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?.write_all(token.as_bytes())?;
            fs::rename(&new, &path)
        })(),
    };
    if let Err(e) = result {
        log!("Permission not saved, GNOME will ask again next time: {e}");
    }
}
