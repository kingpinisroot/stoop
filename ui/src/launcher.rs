//! Trägt stoop auf Wunsch in die App-Übersicht ein (`stoop-ui install`) und nimmt es wieder heraus.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

const ICON: &str = include_str!("../assets/stoop.svg");
pub const ID: &str = "io.github.kingpinisroot.stoop";

/// Die drei Dateien: Starter, Symbol und die versteckte Datei, an die GNOME seine Freigabe für stoopd bindet.
fn files() -> [PathBuf; 3] {
    let base = env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()).map(PathBuf::from);
    let base = base.unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    let applications = base.join("applications");
    [
        applications.join(format!("{ID}.desktop")),
        base.join(format!("icons/hicolor/scalable/apps/{ID}.svg")),
        applications.join(format!("{ID}d.desktop")),
    ]
}

pub fn install() -> io::Result<()> {
    let [launcher, icon, daemon] = files();
    let exe = env::current_exe()?;
    // Aus der App-Übersicht gestartet kennt das Programm den PATH aus dem Terminal nicht, darin liegen `node` und `stoop`.
    let path = format!("PATH={}", env::var("PATH").unwrap_or_default());
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=stoop\nComment=Computer-use agent with voice and a kill switch\nExec=env {} {}\nIcon={ID}\nCategories=Utility;\nKeywords=agent;voice;automation;\n",
        quoted(&path),
        quoted(&exe.display().to_string()),
    );
    write(&launcher, &text)?;
    write(&icon, ICON)?;
    // Eine vorhandene Datei gehört zu einer Freigabe, die schon funktioniert.
    if !daemon.exists() {
        let beside = exe.with_file_name("stoopd");
        let exec = if beside.exists() { quoted(&beside.display().to_string()) } else { "stoopd".into() };
        write(&daemon, &format!("[Desktop Entry]\nType=Application\nName=stoop\nExec={exec}\nNoDisplay=true\n"))?;
    }
    println!("stoop is in your app grid now. To remove it again, run: stoop-ui uninstall");
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    let [launcher, icon, _] = files();
    for file in [launcher, icon] {
        match fs::remove_file(&file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    println!("stoop is no longer in your app grid.");
    Ok(())
}

fn write(path: &Path, text: &str) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    fs::write(path, text)
}

/// Ein Argument für `Exec`. Der Schlüssel wird zweimal entschlüsselt: erst als Zeichenkette, dann als Befehlszeile.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '`' | '$' => out.extend(["\\\\", c.encode_utf8(&mut [0; 4])]),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_special_characters() {
        assert_eq!(quoted("/home/a b/50%"), r#""/home/a b/50%%""#);
        assert_eq!(quoted(r#"a"b$c\d"#), r#""a\\"b\\$c\\\\d""#);
    }
}
