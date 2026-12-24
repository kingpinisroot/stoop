//! Adds stoop to the app grid on request (`stoop-ui install`) and removes it again.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

/// The falcon in the sizes GNOME shows most. Scaled down from one big picture it would look jagged.
const ICONS: [(u32, &[u8]); 5] = [
    (48, include_bytes!("../assets/icon-48.png")),
    (64, include_bytes!("../assets/icon-64.png")),
    (96, include_bytes!("../assets/icon-96.png")),
    (128, include_bytes!("../assets/icon-128.png")),
    (512, include_bytes!("../assets/icon-512.png")),
];
pub const ID: &str = "io.github.kingpinisroot.stoop";

/// Where GNOME looks for launchers and icons.
fn base() -> PathBuf {
    let base = env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/share"))
}

fn launcher() -> PathBuf {
    base().join(format!("applications/{ID}.desktop"))
}

fn icon(size: u32) -> PathBuf {
    base().join(format!("icons/hicolor/{size}x{size}/apps/{ID}.png"))
}

/// The icon up to version 0.3.0. GNOME would keep showing it next to the new ones.
fn old_icon() -> PathBuf {
    base().join(format!("icons/hicolor/scalable/apps/{ID}.svg"))
}

pub fn install() -> io::Result<()> {
    let exe = env::current_exe()?;
    // When started from the app grid, the program does not know the PATH from the terminal, which contains
    // `node` and `stoop`.
    let path = format!("PATH={}", env::var("PATH").unwrap_or_default());
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=stoop\nComment=Computer-use agent with voice and a kill switch\nExec=env {} {}\nIcon={ID}\nCategories=Utility;\nKeywords=agent;voice;automation;\n",
        quoted(&path),
        quoted(&exe.display().to_string()),
    );
    write(&launcher(), text.as_bytes())?;
    for (size, picture) in ICONS {
        write(&icon(size), picture)?;
    }
    remove(&old_icon())?;
    // The hidden file that GNOME ties its permission for stoopd to.
    let daemon = base().join(format!("applications/{ID}d.desktop"));
    // An existing file belongs to a permission that already works.
    if !daemon.exists() {
        let beside = exe.with_file_name("stoopd");
        let exec = if beside.exists() { quoted(&beside.display().to_string()) } else { "stoopd".into() };
        let text = format!("[Desktop Entry]\nType=Application\nName=stoop\nExec={exec}\nNoDisplay=true\n");
        write(&daemon, text.as_bytes())?;
    }
    println!("stoop is in your app grid now. To remove it again, run: stoop-ui uninstall");
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    remove(&launcher())?;
    remove(&old_icon())?;
    for (size, _) in ICONS {
        remove(&icon(size))?;
    }
    println!("stoop is no longer in your app grid.");
    Ok(())
}

fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    fs::write(path, content)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// One argument for `Exec`. GNOME decodes the line twice: first as a string, then as a command line.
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
