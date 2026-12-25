//! Reads and changes `~/.config/stoop/.env`, which the agent and the control center share.
//!
//! The file belongs to you: a change only touches the values it is about, every other line stays as it is. It reads
//! like `util.parseEnv` of Node, so both sides always see the same. Values never appear in an error message.

use std::{
    borrow::Cow,
    fs,
    io::{self, Write},
    ops::Range,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

/// One assignment, as positions in the text
struct Entry {
    name: Range<usize>,
    /// With its quotes, but without a comment behind it
    raw: Range<usize>,
    /// Whole lines, with the line break at the end
    lines: Range<usize>,
}

/// All assignments in their order. A quoted value may span several lines, what is in it is not an assignment.
fn entries(text: &str) -> Vec<Entry> {
    let trimmed = |range: Range<usize>| {
        let part = &text[range.clone()];
        let start = range.start + part.len() - part.trim_start().len();
        start..start.max(range.start + part.trim_end().len())
    };
    let line_end = |from: usize| text[from..].find('\n').map_or(text.len(), |at| from + at);
    let (mut entries, mut start) = (Vec::new(), 0);
    while start < text.len() {
        let mut end = line_end(start);
        let line = &text[start..end];
        if let Some(equal) = line.find('=').filter(|_| !line.trim_start().starts_with('#')) {
            let equal = start + equal;
            let mut name = trimmed(start..equal);
            if let Some(rest) = text[name.clone()].strip_prefix("export ") {
                name = trimmed(name.end - rest.len()..name.end);
            }
            let value = trimmed(equal + 1..end);
            let quote = text[value.clone()].chars().next().filter(|first| matches!(first, '"' | '\'' | '`'));
            let close = quote.and_then(|quote| text[value.start + 1..].find(quote)).map(|at| value.start + 1 + at);
            let raw = match close {
                Some(close) => {
                    end = line_end(close);
                    value.start..close + 1
                }
                // An open quote without an end belongs to the value, up to the end of the line.
                None if quote.is_some() => value,
                None => trimmed(value.start..text[value.clone()].find('#').map_or(value.end, |at| value.start + at)),
            };
            if !name.is_empty() {
                entries.push(Entry { name, raw, lines: start..(end + 1).min(text.len()) });
            }
        }
        start = end + 1;
    }
    entries
}

/// The value of a variable. If it is there more than once, the last one counts.
pub fn value(text: &str, name: &str) -> Option<String> {
    let entry = entries(text).into_iter().rfind(|entry| &text[entry.name.clone()] == name)?;
    let raw = &text[entry.raw];
    let is_quoted = raw.len() > 1 && raw.starts_with(['"', '\'', '`']) && raw.ends_with(&raw[..1]);
    Some(match is_quoted {
        true if raw.starts_with('"') => raw[1..raw.len() - 1].replace("\\n", "\n"),
        true => raw[1..raw.len() - 1].to_owned(),
        false => raw.to_owned(),
    })
}

/// The text with these variables set, or removed with `None`. Everything else stays where it is.
fn change(text: &str, changes: &[(&str, Option<&str>)]) -> Result<String, String> {
    let mut text = text.to_owned();
    for &(name, new) in changes {
        let new = new.map(|new| quoted(name, new.trim())).transpose()?;
        let mut same: Vec<_> = entries(&text).into_iter().filter(|entry| &text[entry.name.clone()] == name).collect();
        // The last one counts, so that is the one that stays.
        let kept = new.as_ref().and_then(|_| same.pop());
        match (kept, &new) {
            (Some(kept), Some(new)) => text.replace_range(kept.raw, new),
            (None, Some(new)) => {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&format!("{name}={new}\n"));
            }
            _ => {}
        }
        same.into_iter().rev().for_each(|entry| text.replace_range(entry.lines, ""));
    }
    // A quote that someone left open further up can swallow what comes after it.
    match changes.iter().find(|(name, new)| value(&text, name).as_deref() != new.map(str::trim)) {
        Some((name, _)) => Err(format!("{name} was not saved: a quote in the file is never closed.")),
        None => Ok(text),
    }
}

/// A line break in a value would be a line of its own, and with it another variable.
fn quoted<'a>(name: &str, value: &'a str) -> Result<Cow<'a, str>, String> {
    if value.chars().any(char::is_control) {
        return Err(format!("{name} must not contain line breaks or control characters."));
    }
    if value.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:@+=,~%?&".contains(c)) {
        return Ok(value.into());
    }
    // Double quotes come last, because Node turns \n into a line break there.
    let quote = ['\'', '`', '"'].into_iter().find(|&quote| !value.contains(quote) && (quote != '"' || !value.contains("\\n")));
    let quote = quote.ok_or_else(|| format!("{name} contains too many kinds of quotes."))?;
    Ok(format!("{quote}{value}{quote}").into())
}

/// The whole file. If there is none, it is empty.
pub fn read(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        read => read,
    }
}

/// Sets or removes variables. Only you can read the file afterwards, and at no moment is there half a file.
pub fn update(path: &Path, changes: &[(&str, Option<&str>)]) -> Result<(), String> {
    let failed = |e: io::Error| format!("{} was not saved: {e}", path.display());
    // Without its old content, nothing may be written over it.
    let text = change(&read(path).map_err(failed)?, changes)?;
    // If it is a link, for example into a folder with dotfiles, it stays one.
    let path = &fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let folder = path.parent().unwrap_or(Path::new("."));
    fs::DirBuilder::new().recursive(true).mode(0o700).create(folder).map_err(failed)?;
    let draft = folder.join(format!(".env.{}.new", std::process::id()));
    let write = || {
        let _ = fs::remove_file(&draft);
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&draft)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&draft, path)
    };
    write().map_err(|e| {
        let _ = fs::remove_file(&draft);
        failed(e)
    })
}

#[cfg(test)]
pub mod tests {
    use std::{
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        process::Command,
        sync::atomic::{AtomicU32, Ordering},
    };

    use super::*;

    /// A folder of its own that goes away with it. No test gets near the real file.
    pub struct Folder(pub PathBuf);

    impl Folder {
        pub fn create() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let name = format!("stoop-env-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
            let folder = std::env::temp_dir().join(name);
            fs::create_dir(&folder).unwrap();
            Self(folder)
        }

        pub fn file(&self) -> PathBuf {
            self.0.join("stoop/.env")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    const MINE: &str = "# My keys\n\nGROQ_API_KEY=gsk_1 # voice\n  STOOP_RPM = 30\nexport DEEPSEEK_API_KEY=\"old\" # work\n\
                        # GEMINI_API_KEY=example\nSTOOP_STT_NAME='My server'\nNOTE=\"first\nSTOOP_PROVIDER=inside\n\"\nno assignment\nSTOOP_PICTURES=2";

    #[test]
    fn changes_only_what_it_is_about() {
        let text =
            change(MINE, &[("DEEPSEEK_API_KEY", Some("new")), ("GEMINI_API_KEY", None), ("STOOP_PROVIDER", Some("gemini"))]).unwrap();
        assert_eq!(text, MINE.replace("\"old\"", "new") + "\nSTOOP_PROVIDER=gemini\n");
        assert_eq!(value(&text, "STOOP_PROVIDER").as_deref(), Some("gemini"));
        // Back again: the new line is gone, the rest is as before.
        let back = change(&text, &[("DEEPSEEK_API_KEY", Some("a b")), ("STOOP_PROVIDER", None)]).unwrap();
        assert_eq!(back, MINE.replace("\"old\"", "'a b'") + "\n");
        assert_eq!(change(MINE, &[("DEEPSEEK_API_KEY", None)]).unwrap(), MINE.replace("export DEEPSEEK_API_KEY=\"old\" # work\n", ""));
        // Windows line breaks and duplicates
        let twice = "A=1\r\nX=1\r\nB=2\r\nX=2\r\nC=3\r\n";
        assert_eq!(change(twice, &[("X", Some("3"))]).unwrap(), "A=1\r\nB=2\r\nX=3\r\nC=3\r\n");
        assert_eq!(change(twice, &[("X", None)]).unwrap(), "A=1\r\nB=2\r\nC=3\r\n");
        assert_eq!(change("X=\nY=1", &[("X", Some("1"))]).unwrap(), "X=1\nY=1");
        assert_eq!(change("X= # none", &[("X", Some("1"))]).unwrap(), "X= 1# none");
    }

    #[test]
    fn a_value_cannot_smuggle_in_another_variable() {
        for bad in ["a\nSTOOP_PROVIDER=custom", "a\rb", "a\0b", "a\tb"] {
            let why = change(MINE, &[("GEMINI_API_KEY", Some(bad))]).unwrap_err();
            assert!(why.contains("GEMINI_API_KEY") && !why.contains(bad), "{why}");
        }
        assert!(change("", &[("X", Some("'`\""))]).is_err() && change("", &[("X", Some("'`\\n"))]).is_err());
        // The line break that comes along when you copy a key is no attack.
        assert_eq!(change("", &[("X", Some(" key \n"))]).unwrap(), "X=key\n");
    }

    /// The same file, read by us and by Node
    #[test]
    fn node_reads_the_same() {
        let folder = Folder::create();
        let hard = [
            "sk-abc_DEF.123",
            "a b",
            "a#b",
            "#a",
            "it's",
            "\"a\"",
            "`a`",
            "'a'",
            "a\"b'c",
            "a\\nb",
            "$HOME",
            "a=b==",
            "\\",
            "ä€😀",
            "a'",
            "\"",
            "'\\n\"",
            "http://localhost:11434/v1",
        ];
        let mut changes: Vec<(String, &str)> = Vec::new();
        changes.extend(hard.iter().enumerate().map(|(i, value)| (format!("KEY_{i}"), *value)));
        let list: Vec<_> = changes.iter().map(|(name, value)| (name.as_str(), Some(*value))).collect();
        let odd = "O1=a # b\nO2='a # b' # c\nO3=\"a\\nb\"\nO5=\n  export  O6 = x  \r\nO7=`q`\nO8='two\nlines'\nO9=''\nO10=1\nO10=2\n";
        let text = change(&format!("{MINE}\n{odd}"), &list).unwrap();
        for (name, expected) in &list {
            assert_eq!(value(&text, name).as_deref(), *expected, "{name}");
        }
        // An open quote takes everything up to the next one, or else only its line.
        let path = folder.0.join(".env");
        for text in [text.as_str(), "A=\"open\nB=1\n", "A='open\nB=1\nC='x'\nD=2"] {
            fs::write(&path, text).unwrap();
            assert_eq!(node(&path), all(text));
        }
        assert!(change("A=\"open\n", &[("X", Some("it's `\""))]).is_err() && change("A='open\n", &[("X", Some("a b"))]).is_err());
        assert_eq!(change("A='open\n", &[("X", Some("ab"))]).unwrap(), "A='open\nX=ab\n");
    }

    type Values = std::collections::BTreeMap<String, String>;

    fn all(text: &str) -> Values {
        let names = entries(text).into_iter().map(|entry| text[entry.name].to_owned());
        names.map(|name| (name.clone(), value(text, &name).unwrap())).collect()
    }

    fn node(path: &Path) -> Values {
        let script = "console.log(JSON.stringify(require('node:util').parseEnv(require('node:fs').readFileSync(process.argv[1], 'utf8'))))";
        let node = Command::new("node").args(["-e", script]).arg(path).output().expect("needs Node");
        serde_json::from_slice(&node.stdout).unwrap()
    }

    #[test]
    fn only_the_owner_can_read_the_file() {
        let folder = Folder::create();
        let path = folder.file();
        assert_eq!(read(&path).unwrap(), "");
        update(&path, &[("X", Some("1"))]).unwrap();
        assert_eq!((mode(path.parent().unwrap()), mode(&path)), (0o700, 0o600));
        // Also if it was open to others before
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        update(&path, &[("Y", Some("2"))]).unwrap();
        assert_eq!((mode(&path), read(&path).unwrap().as_str()), (0o600, "X=1\nY=2\n"));
        update(&path, &[("X", None), ("Y", None)]).unwrap();
        assert_eq!(read(&path).unwrap(), "");
        // Nothing else is left in the folder.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn a_link_stays_a_link_and_an_unreadable_file_stays_whole() {
        let folder = Folder::create();
        let (path, target) = (folder.0.join(".env"), folder.0.join("dotfile"));
        fs::write(&target, "X=1\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        update(&path, &[("X", Some("2"))]).unwrap();
        assert!(path.is_symlink() && fs::read_to_string(&target).unwrap() == "X=2\n");
        fs::write(&target, b"X=\xff\n").unwrap();
        assert!(update(&path, &[("X", Some("3"))]).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"X=\xff\n");
    }
}
