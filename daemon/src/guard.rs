//! Harter Riegel gegen katastrophale Eingaben. Er hat keinen Schalter und gilt für jeden Client,
//! auch bei „Full Access“ und auch nach einem Klick auf „Allow“.
//!
//! Er liest getippten Text so, wie eine Shell es täte, und merkt sich, was seit dem letzten Enter dazukam.
//! Im Zweifel blockt er zu viel: „Never run rm -rf /“ geht auch als Satz nicht durch.
//!
//! Ein dichtes Netz, kein Käfig: Skripte auf der Platte, die Shell-History, verschlüsselte Befehle und
//! das Einfügen mit der mittleren Maustaste kann er nicht durchschauen. Deshalb fragt der Agent bei
//! riskanten Befehlen zusätzlich nach.

use std::collections::{HashMap, HashSet};

/// Ein Tastendruck, soweit er den getippten Text verändert.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stroke {
    Char(char),
    Enter,
    /// Löscht das letzte Zeichen.
    Back,
    /// Löscht das letzte Wort.
    Word,
    /// Löscht irgendwo ein Zeichen.
    Delete,
    Tab,
    /// Fügt die Zwischenablage ein. Deren Text prüft der Aufrufer mit [`Guard::text`].
    Paste,
    /// Erzeugt ein Zeichen, das sich hier nicht bestimmen lässt.
    Hidden,
    Other,
}

const NO_PRESERVE: &str = "it switches off the protection of the root folder";
const DELETE: &str = "it would delete the system or a home folder";
const ACCESS: &str = "it would change permissions of the whole system";
const DEVICE: &str = "it would write directly to a device";
const ERASE: &str = "it would format or erase a disk or destroy a file";
const LOGIN: &str = "it would write to SSH keys or to the sudo rules";
const BOMB: &str = "it is a fork bomb";
const HIDDEN: &str = "it types a character that cannot be checked, use input.text for it";
const LONG: &str = "it is nested too deeply to be checked";

type Check = Result<(), &'static str>;

/// Platzhalter für Teile, die erst die Shell kennt, etwa `$(date)`.
const UNKNOWN: char = '\u{1}';
/// So viel Text seit dem letzten Enter bleibt in Erinnerung.
const MEMORY: usize = 64 * 1024;

const SYSTEM: [&str; 22] = [
    "bin", "boot", "dev", "etc", "home", "lib", "lib32", "lib64", "libx32", "media", "mnt", "opt", "proc", "root", "run", "sbin", "snap",
    "srv", "sys", "usr", "var", "nix",
];
const DEEP: [[&str; 2]; 13] = [
    ["boot", "efi"],
    ["boot", "grub"],
    ["etc", "pam.d"],
    ["etc", "ssh"],
    ["usr", "bin"],
    ["usr", "include"],
    ["usr", "lib"],
    ["usr", "lib64"],
    ["usr", "local"],
    ["usr", "sbin"],
    ["usr", "share"],
    ["var", "lib"],
    ["var", "home"],
];
const KEYWORDS: [&str; 16] =
    ["{", "}", "!", "if", "then", "else", "elif", "do", "while", "until", "export", "declare", "local", "readonly", "typeset", "alias"];
/// Starten einen anderen Befehl, der als Argument dasteht.
const WRAPPERS: [&str; 35] = [
    "sudo",
    "doas",
    "pkexec",
    "su",
    "run0",
    "env",
    "nice",
    "ionice",
    "chrt",
    "taskset",
    "nohup",
    "setsid",
    "time",
    "timeout",
    "watch",
    "xargs",
    "parallel",
    "exec",
    "command",
    "builtin",
    "eval",
    "busybox",
    "toybox",
    "stdbuf",
    "unbuffer",
    "script",
    "strace",
    "chroot",
    "unshare",
    "nsenter",
    "systemd-run",
    "flatpak-spawn",
    "distrobox",
    "toolbox",
    "ssh",
];
const ERASERS: [&str; 13] =
    ["mkfs", "mke2fs", "mkdosfs", "mkntfs", "mkswap", "newfs", "wipefs", "shred", "blkdiscard", "lvremove", "vgremove", "pvremove", "srm"];
/// Erst mit diesem Unterbefehl gefährlich.
const ERASERS_WITH: [(&str, &str); 9] = [
    ("cryptsetup", "luksformat"),
    ("cryptsetup", "lukserase"),
    ("cryptsetup", "erase"),
    ("nvme", "format"),
    ("nvme", "sanitize"),
    ("hdparm", "--security-erase"),
    ("hdparm", "--trim-sector-ranges"),
    ("zpool", "destroy"),
    ("zfs", "destroy"),
];
const DEVICE_WRITERS: [&str; 15] =
    ["tee", "cp", "mv", "install", "ln", "dd", "pv", "truncate", "sgdisk", "sfdisk", "gdisk", "cfdisk", "fdisk", "parted", "badblocks"];
const DEVICES_WITHOUT_HARM: [&str; 15] =
    ["null", "zero", "full", "random", "urandom", "stdin", "stdout", "stderr", "tty", "ptmx", "pts", "fd", "shm", "tcp", "udp"];
/// Dürfen Dateien unter `~/.ssh` und die sudo-Regeln nennen, weil sie nur lesen.
const READERS: [&str; 24] = [
    "ls",
    "cat",
    "bat",
    "less",
    "more",
    "head",
    "tail",
    "stat",
    "file",
    "wc",
    "grep",
    "diff",
    "echo",
    "printf",
    "test",
    "[",
    "du",
    "tree",
    "realpath",
    "readlink",
    "sha256sum",
    "md5sum",
    "ssh-add",
    // Das Schreiben prüft `program`.
    "ssh-keygen",
];
/// `find` mit nur diesen Angaben trifft alles, was unter dem Ordner liegt.
const FIND_ALL: [&str; 16] = [
    "-delete",
    "-exec",
    "-execdir",
    "-ok",
    "-okdir",
    "-type",
    "-depth",
    "-d",
    "-mindepth",
    "-maxdepth",
    "-xdev",
    "-mount",
    "-print",
    "-o",
    "-or",
    "-f",
];

pub struct Guard {
    home: String,
    /// Der Ordner, in dem ein Terminal vermutlich steht. Neue Terminals starten im Home-Ordner.
    folder: String,
    /// Was seit dem letzten Enter dazukam. Hier steht nie etwas, das geblockt würde.
    line: String,
}

impl Guard {
    pub fn new(home: &str) -> Self {
        Self { home: home.into(), folder: home.into(), line: String::new() }
    }

    /// Prüft Text, der als Ganzes eingefügt wird.
    pub fn text(&mut self, text: &str) -> Check {
        self.check(text)?;
        if !self.line.is_empty() {
            // Der Cursor kann auch am Zeilenanfang stehen.
            self.check(&format!("{text}{}", self.line))?;
        }
        self.keep(format!("{}{text}", self.line))
    }

    /// Prüft einen Tastendruck. Auch einzeln getippte Zeichen ergeben nie einen katastrophalen Befehl.
    pub fn stroke(&mut self, stroke: Stroke) -> Check {
        let without = |count: usize| self.line.chars().take(self.line.chars().count().saturating_sub(count)).collect::<String>();
        match stroke {
            Stroke::Char(c) => self.keep(format!("{}{c}", self.line)),
            // Zieht einen Pfad auf irgendetwas auf, das so anfängt.
            Stroke::Tab => self.keep(format!("{}*", self.line)),
            Stroke::Back => self.keep(without(1)),
            Stroke::Word => {
                let word = self.line.chars().rev().skip_while(|c| !c.is_alphanumeric()).skip_while(|c| c.is_alphanumeric());
                let short: String = word.collect::<Vec<_>>().into_iter().rev().collect();
                // Je nach Programm endet ein Wort am Leerzeichen oder schon am Schrägstrich.
                self.check(self.line.trim_end().rsplit_once(char::is_whitespace).map_or("", |(rest, _)| rest))?;
                self.keep(short)
            }
            Stroke::Delete => self.check(&without(1)),
            Stroke::Enter => {
                let mut shell = Shell::new(self);
                shell.run(&self.line, 0)?;
                let folder = shell.folder;
                self.folder = folder;
                let backslashes = self.line.chars().rev().take_while(|c| *c == '\\').count();
                let quotes = |quote: char| self.line.matches(quote).count() % 2 == 1;
                if backslashes % 2 == 1 || quotes('\'') || quotes('"') {
                    self.line.push('\n'); // Der Befehl geht in der nächsten Zeile weiter.
                } else {
                    self.line.clear();
                }
                Ok(())
            }
            Stroke::Hidden => Err(HIDDEN),
            Stroke::Paste | Stroke::Other => Ok(()),
        }
    }

    fn keep(&mut self, line: String) -> Check {
        self.check(&line)?;
        let cut = line.char_indices().map(|(at, _)| at).find(|at| line.len() - at <= MEMORY).unwrap_or(0);
        self.line = line[cut..].into();
        Ok(())
    }

    fn check(&self, text: &str) -> Check {
        let plain: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        for (at, _) in plain.match_indices("(){").take(100) {
            let name: String = plain[..at].chars().rev().take_while(|c| !";|&(){}".contains(*c)).collect::<Vec<_>>().iter().rev().collect();
            if !name.is_empty() && plain[at..].contains(&format!("{name}|{name}&")) {
                return Err(BOMB);
            }
        }
        Shell::new(self).run(text, 0)
    }
}

/// Liest Text wie eine Shell und prüft jeden Befehl darin.
struct Shell<'a> {
    home: &'a str,
    folder: String,
    variables: HashMap<String, String>,
    /// Wörter des vorigen Befehls, die `xargs` durch die Pipe bekommt.
    piped: Vec<String>,
    /// Der vorige Befehl endete auf einen Funktionsnamen wie `shutil.rmtree`.
    removes: bool,
}

impl<'a> Shell<'a> {
    fn new(guard: &'a Guard) -> Self {
        Self { home: &guard.home, folder: guard.folder.clone(), variables: HashMap::new(), piped: Vec::new(), removes: false }
    }

    fn run(&mut self, text: &str, depth: u8) -> Check {
        if depth > 12 {
            return Err(LONG);
        }
        let c: Vec<char> = text.chars().collect();
        let mut command = Command::default();
        let mut i = 0;
        while i < c.len() {
            match c[i] {
                '\\' => {
                    i += 1;
                    match c.get(i) {
                        None | Some('\n') => {}
                        Some(x) => command.word().push(*x),
                    }
                }
                '\'' => {
                    let end = c[i + 1..].iter().position(|x| *x == '\'').map_or(c.len(), |n| i + 1 + n);
                    command.word().extend(&c[i + 1..end]);
                    i = end;
                }
                '"' => {
                    command.word();
                    i += 1;
                    while i < c.len() && c[i] != '"' {
                        match c[i] {
                            '\\' if matches!(c.get(i + 1), Some('$' | '`' | '"' | '\\')) => {
                                i += 1;
                                command.word().push(c[i]);
                            }
                            '\\' if c.get(i + 1) == Some(&'\n') => i += 1,
                            '$' | '`' => i = self.expand(&c, i, command.word(), depth)?,
                            x => command.word().push(x),
                        }
                        i += 1;
                    }
                }
                '$' | '`' => i = self.expand(&c, i, command.word(), depth)?,
                '>' => {
                    // In `2>datei` ist die 2 kein Wort.
                    command.word.take_if(|word| word.chars().all(|x| x.is_ascii_digit()));
                    command.end_word();
                    while matches!(c.get(i + 1), Some('>' | '|' | '&')) {
                        i += 1;
                    }
                    command.redirected = true;
                }
                '<' => command.end_word(),
                ';' | '&' | '|' | '(' | ')' | '\n' | '\r' => {
                    let pipe = c[i] == '|' && c.get(i + 1) != Some(&'|') && (i == 0 || c[i - 1] != '|');
                    self.command(std::mem::take(&mut command), pipe, depth)?;
                }
                x if x.is_whitespace() => command.end_word(),
                x => command.word().push(x),
            }
            i += 1;
        }
        self.command(command, false, depth)
    }

    /// Ersetzt `$NAME`, `${NAME}`, `$'…'`, `$(…)` und `` `…` ``. Liefert die Stelle des letzten Zeichens davon.
    fn expand(&mut self, c: &[char], start: usize, word: &mut String, depth: u8) -> Result<usize, &'static str> {
        let until = |from: usize, end: char| c[from..].iter().position(|x| *x == end).map_or(c.len(), |n| from + n);
        let text = |from: usize, to: usize| c[from.min(to)..to].iter().collect::<String>();
        if c[start] == '`' {
            let end = until(start + 1, '`');
            self.run(&text(start + 1, end), depth + 1)?;
            word.push(UNKNOWN);
            return Ok(end);
        }
        let from = start + 1;
        match c.get(from) {
            Some('(') => {
                let mut open = 0;
                let close = c[from..].iter().position(|x| {
                    open += i32::from(*x == '(') - i32::from(*x == ')');
                    open == 0
                });
                let end = close.map_or(c.len(), |n| from + n);
                self.run(&text(from + 1, end), depth + 1)?;
                word.push(UNKNOWN);
                Ok(end)
            }
            Some('\'') => {
                let end = until(from + 1, '\'');
                word.push_str(&unescape(&text(from + 1, end)));
                Ok(end)
            }
            Some('{') => {
                let end = until(from, '}');
                let inner = text(from + 1, end);
                let name: String = inner.chars().take_while(|x| x.is_alphanumeric() || *x == '_').collect();
                let default = inner[name.len()..].trim_start_matches(':').strip_prefix(['-', '=', '+']);
                match (self.value(&name), default) {
                    (Some(value), _) if inner == name || default.is_some() => word.push_str(&value),
                    (None, Some(default)) => word.push_str(default),
                    _ => word.push(UNKNOWN),
                }
                Ok(end)
            }
            Some(x) if x.is_alphabetic() || *x == '_' => {
                let end = c[from..].iter().position(|x| !x.is_alphanumeric() && *x != '_').map_or(c.len(), |n| from + n);
                match self.value(&text(from, end)) {
                    Some(value) => word.push_str(&value),
                    None => word.push(UNKNOWN),
                }
                Ok(end - 1)
            }
            Some(x) if x.is_ascii_digit() || "@*#?!-$".contains(*x) => {
                word.push(UNKNOWN);
                Ok(from)
            }
            Some('"') => Ok(start),
            _ => {
                word.push('$');
                Ok(start)
            }
        }
    }

    fn value(&self, name: &str) -> Option<String> {
        match name.to_uppercase().as_str() {
            "HOME" => Some(self.home.into()),
            "IFS" => Some(" ".into()),
            "PWD" => Some(self.folder.clone()),
            "USER" | "LOGNAME" => self.home.rsplit('/').next().map(Into::into),
            _ => self.variables.get(name).cloned(),
        }
    }

    fn command(&mut self, mut command: Command, pipe: bool, depth: u8) -> Check {
        command.end_word();
        let Command { mut words, targets, .. } = command;
        // `sh -c "…"`, `eval "…"`, `ssh host "…"`: Ein Argument kann selbst ein Befehl sein.
        for word in words.iter().chain(&targets) {
            if word.contains(|x: char| x.is_whitespace() || ";|&()".contains(x)) {
                let folder = self.folder.clone();
                self.run(word, depth + 1)?;
                self.folder = folder;
            }
        }
        for target in &targets {
            if self.is_device(target) {
                return Err(DEVICE);
            }
            if self.is_login(target, true) {
                return Err(LOGIN);
            }
        }
        while let Some(first) = words.first() {
            if let Some((name, value)) = first.split_once('=').filter(|(name, _)| is_name(name)) {
                self.variables.insert(name.into(), value.into());
            } else if !KEYWORDS.contains(&first.as_str()) {
                break;
            }
            words.remove(0);
        }
        if std::mem::take(&mut self.removes) && words.first().is_some_and(|word| self.is_vital(word, true)) {
            return Err(DELETE);
        }
        self.removes =
            words.last().is_some_and(|word| ["rmtree", "rmSync", "rm_rf", "remove_dir_all"].iter().any(|name| word.ends_with(name)));
        let own = words.clone();
        if words.iter().any(|word| ["xargs", "parallel"].contains(&base(word))) {
            words.append(&mut self.piped);
        }
        self.piped = if pipe { own } else { Vec::new() };
        let Some(first) = words.first() else { return Ok(()) };

        if words.iter().any(|word| word.starts_with("--no-pres")) {
            return Err(NO_PRESERVE);
        }
        if words.iter().any(|word| word.strip_prefix("of=").is_some_and(|path| self.is_device(path))) {
            return Err(DEVICE);
        }
        let wrapped = WRAPPERS.contains(&base(first)) || base(first) == "find" && words.iter().any(|word| word.starts_with("-exec"));
        // Beim selben Namen genügt das erste Vorkommen, dahinter stehen auch die Argumente aller weiteren.
        let mut seen = HashSet::new();
        for (at, word) in words.iter().enumerate() {
            let name = if word.contains([UNKNOWN, '*', '?', '[']) { "?".into() } else { base(word).to_lowercase() };
            if seen.insert(name.clone()) {
                self.program(&name, &words[at + 1..], at == 0 || wrapped)?;
            }
        }

        // Alles, was die Zugangsdateien nennt und nicht nur liest, gilt als Schreiben.
        let program = words.iter().map(|word| base(word)).find(|name| {
            !WRAPPERS.contains(name) && !name.starts_with('-') && !name.contains('=') && !name.starts_with(|x: char| x.is_ascii_digit())
        });
        let reads = READERS.contains(&program.unwrap_or(base(first)));
        // `ssh -i ~/.ssh/key host` liest den Schlüssel nur.
        let is_key = |at: usize| at > 0 && ["ssh", "scp", "sftp"].contains(&base(first)) && ["-i", "-F"].contains(&words[at - 1].as_str());
        if !reads && words.iter().enumerate().any(|(at, word)| !is_key(at) && self.is_login(word, false)) {
            return Err(LOGIN);
        }
        if ["cd", "pushd"].contains(&first.as_str()) {
            let folder = words.iter().skip(1).find(|word| !word.starts_with('-') && !word.contains(UNKNOWN));
            self.folder = format!("/{}", self.absolute(folder.map_or("~", |folder| folder)).join("/"));
        }
        Ok(())
    }

    /// `runs`: Das Wort steht dort, wo ein Befehl steht. Der Name `?` heißt: Erst die Shell kennt ihn.
    fn program(&self, name: &str, rest: &[String], runs: bool) -> Check {
        let named = |names: &[&str]| rest.iter().any(|word| names.contains(&base(word)));
        let recursive = || {
            rest.iter().any(|word| match word.strip_prefix("--") {
                Some(long) => !long.is_empty() && "recursive".starts_with(long),
                None => word.starts_with('-') && word.contains(['r', 'R']),
            })
        };
        let mut paths = rest.iter().filter(|word| !word.starts_with('-'));
        if (name == "rm" || runs && name == "?") && recursive() && paths.clone().any(|path| self.is_vital(path, true)) {
            return Err(DELETE);
        }
        if ["chmod", "chown", "chgrp", "setfacl"].contains(&name) && recursive() && paths.clone().any(|path| self.is_vital(path, false)) {
            return Err(ACCESS);
        }
        if name == "mv" && rest.len() > 1 && rest[..rest.len() - 1].iter().any(|path| self.is_vital(path, true)) {
            return Err(DELETE);
        }
        if name == "rsync" && rest.iter().any(|word| word.starts_with("--del")) && rest.last().is_some_and(|path| self.is_vital(path, true))
        {
            return Err(DELETE);
        }
        if name == "find" && (named(&["-delete"]) || named(&["rm", "shred", "unlink"])) {
            let roots: Vec<_> = rest.iter().take_while(|word| !word.starts_with(['-', '(', '!'])).collect();
            let vital = if roots.is_empty() { self.is_vital(".", true) } else { roots.iter().any(|path| self.is_vital(path, true)) };
            let command = rest.iter().position(|word| word.starts_with("-exec") || word.starts_with("-ok")).unwrap_or(rest.len());
            if vital && rest[..command].iter().filter(|word| word.starts_with('-')).all(|word| FIND_ALL.contains(&word.as_str())) {
                return Err(DELETE);
            }
        }
        if !runs {
            return Ok(());
        }
        let lists = named(&["-l", "--list"]);
        let device = match name {
            "cp" | "mv" | "install" | "ln" => paths.next_back().is_some_and(|path| self.is_device(path)),
            _ => DEVICE_WRITERS.contains(&name) && !lists && paths.any(|path| self.is_device(path)),
        };
        if device {
            return Err(DEVICE);
        }
        let with = |part: &str| rest.iter().any(|word| word.to_lowercase().starts_with(part));
        if ERASERS.contains(&name) || name.starts_with("mkfs.") || ERASERS_WITH.iter().any(|(program, part)| *program == name && with(part))
        {
            return Err(ERASE);
        }
        let new_key = name == "ssh-keygen" && !["-l", "-y", "-F"].iter().any(|flag| rest.iter().any(|word| word.starts_with(flag))) && {
            let file = rest.iter().position(|word| word == "-f").and_then(|at| rest.get(at + 1));
            file.is_none_or(|file| self.is_login(file, false))
        };
        if new_key || ["visudo", "sudoedit", "ssh-copy-id"].contains(&name) {
            return Err(LOGIN);
        }
        Ok(())
    }

    /// Bestandteile des Pfads ohne `.`, `..` und doppelte Schrägstriche.
    fn absolute(&self, path: &str) -> Vec<String> {
        let mut path = path.replace(UNKNOWN, "");
        while path.contains("**") {
            path = path.replace("**", "*");
        }
        let full = match path.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{}{rest}", self.home),
            Some(user) => format!("/home/{user}"),
            None if path.starts_with('/') => path,
            None => format!("{}/{path}", self.folder),
        };
        let mut parts: Vec<String> = Vec::new();
        for part in full.split('/') {
            match part {
                "" | "." => {}
                ".." => drop(parts.pop()),
                part => parts.push(part.into()),
            }
        }
        parts
    }

    /// Ob ohne diesen Ordner das System oder alle Dateien eines Nutzers weg wären.
    fn is_vital(&self, path: &str, home: bool) -> bool {
        // `rm -rf "$X"` ist mit leerer Variable ein Fehler, `rm -rf "$X/"` löscht dann alles.
        if path.chars().all(|c| c == UNKNOWN) || path.starts_with('-') {
            return false;
        }
        let mut parts = self.absolute(path);
        let own = self.absolute(self.home);
        if parts.last().is_some_and(|last| is_wild(last)) {
            parts.pop(); // `~/.*` und `/*` treffen dasselbe wie der Ordner selbst.
        }
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        match parts[..] {
            [] => true,
            [top] => SYSTEM.iter().any(|name| glob(top, name)),
            [top, _] if glob(top, "home") => home,
            [top, next] if DEEP.iter().any(|[a, b]| glob(top, a) && glob(next, b)) => true,
            _ => home && parts == own,
        }
    }

    fn is_device(&self, path: &str) -> bool {
        let parts = self.absolute(path);
        match parts.first().map(String::as_str) {
            Some("dev") => parts.get(1).is_some_and(|name| !DEVICES_WITHOUT_HARM.contains(&name.as_str())),
            Some("proc") => parts.get(1).is_some_and(|name| glob(name, "sysrq-trigger")),
            _ => false,
        }
    }

    /// Ob der Pfad zu `~/.ssh` oder den sudo-Regeln führt. Im Fließtext zählt nur, was wie ein Pfad aussieht.
    fn is_login(&self, word: &str, is_path: bool) -> bool {
        let path = word.rsplit(['=', ':']).next().unwrap_or(word);
        let named = |names: &[&str]| {
            let literal = |part: &str| part.chars().filter(|c| !"*?[].".contains(*c)).count() >= 1;
            self.absolute(path).iter().any(|part| literal(part) && names.iter().any(|name| glob(part, name)))
        };
        named(&[".ssh", "authorized_keys", "authorized_keys2"]) && (is_path || path.contains('/') || !path.starts_with(char::is_alphabetic))
            || path.contains("authorized_keys")
            || (is_path || path.contains('/') || self.folder.starts_with("/etc")) && named(&["sudoers", "sudoers.d"])
    }
}

#[derive(Default)]
struct Command {
    words: Vec<String>,
    /// Ziele von `>` und `>>`.
    targets: Vec<String>,
    word: Option<String>,
    redirected: bool,
}

impl Command {
    fn word(&mut self) -> &mut String {
        self.word.get_or_insert_default()
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        let list = if std::mem::take(&mut self.redirected) { &mut self.targets } else { &mut self.words };
        let mut parts = Vec::new();
        braces(&word, &mut parts);
        list.append(&mut parts);
    }
}

/// `{rm,-rf,/}` sind für die Shell drei Wörter.
fn braces(word: &str, list: &mut Vec<String>) {
    // Lange Wörter sind Daten, etwa JSON, keine Befehle.
    for (open, _) in word.match_indices('{').filter(|_| word.len() < 4096) {
        let (mut depth, mut cuts) = (0, vec![open]);
        for (at, c) in word[open..].char_indices().map(|(at, c)| (open + at, c)) {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 1 => cuts.push(at),
                _ => {}
            }
            if depth == 0 {
                if cuts.len() > 1 && list.len() < 256 {
                    cuts.push(at);
                    for part in cuts.windows(2) {
                        braces(&format!("{}{}{}", &word[..open], &word[part[0] + 1..part[1]], &word[at + 1..]), list);
                    }
                    return;
                }
                break;
            }
        }
    }
    list.push(word.into());
}

/// Zeichen wie `\x2f` und `\057` in `$'…'`.
fn unescape(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        if c[i] != '\\' || i + 1 == c.len() {
            out.push(c[i]);
            i += 1;
            continue;
        }
        let (radix, start, max) = match c[i + 1] {
            'x' => (16, i + 2, 2),
            'u' => (16, i + 2, 4),
            'U' => (16, i + 2, 8),
            '0'..='7' => (8, i + 1, 3),
            _ => (0, i + 1, 0),
        };
        let digits: String = c[start..].iter().take(max).take_while(|x| x.is_digit(radix.max(2))).collect();
        match u32::from_str_radix(&digits, radix.max(2)).ok().and_then(char::from_u32) {
            Some(x) => out.push(x),
            None => out.push(match c[i + 1] {
                'n' | 't' | 'r' | 'v' | 'f' => ' ',
                x => x,
            }),
        }
        i = if digits.is_empty() { i + 2 } else { start + digits.len() };
    }
    out
}

fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Ein Muster, das so gut wie alles trifft: `*`, `.*`, `?*`, `.[!.]*`.
fn is_wild(part: &str) -> bool {
    let mut group = false;
    for c in part.chars() {
        match c {
            '[' => group = true,
            ']' => group = false,
            '*' | '?' | '.' => {}
            _ if group => {}
            _ => return false,
        }
    }
    part.contains(['*', '?', '['])
}

/// Ob ein Muster mit `*`, `?` und `[…]` den Namen trifft.
fn glob(pattern: &str, name: &str) -> bool {
    if pattern.len() > 64 {
        return false;
    }
    let Some(first) = pattern.chars().next() else { return name.is_empty() };
    let rest = &pattern[first.len_utf8()..];
    match first {
        '*' => (0..=name.len()).any(|at| glob(rest, &name[at..])),
        '?' => !name.is_empty() && glob(rest, &name[1..]),
        '[' => !name.is_empty() && glob(rest.split_once(']').map_or("", |(_, rest)| rest), &name[1..]),
        c => name.strip_prefix(c).is_some_and(|name| glob(rest, name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/home/leon";

    fn text(text: &str) -> Check {
        Guard::new(HOME).text(text)
    }

    fn keys(guard: &mut Guard, text: &str) -> Check {
        text.chars().try_for_each(|c| guard.stroke(Stroke::Char(c)))
    }

    #[test]
    fn blocks_catastrophes() {
        let cases = [
            // Rekursives Löschen
            (DELETE, "rm -rf /"),
            (DELETE, "rm -fr /*"),
            (DELETE, "sudo rm -r -f //"),
            (DELETE, "rm --recursive --force /home"),
            (DELETE, "rm --rec /etc/"),
            (DELETE, "rm / -rf"),
            (DELETE, "rm -rf -- /./"),
            (DELETE, "rm -rf /tmp/../"),
            (DELETE, "rm -rf ~"),
            (DELETE, "rm -rf ~/"),
            (DELETE, "rm -rf ~/*"),
            (DELETE, "rm -rf ~/.*"),
            (DELETE, "rm -rf ~root /home/anna"),
            (DELETE, "rm -rf \"$HOME\""),
            (DELETE, "rm -rf ${HOME}/"),
            (DELETE, "rm -rf /home/leon"),
            (DELETE, "rm -rf /usr/lib"),
            (DELETE, "rm -rf /h*"),
            (DELETE, "rm -rf /?ome/l*"),
            (DELETE, "rm -rf \"$BUILD/\""),
            (DELETE, "rm -rf $BUILD/*"),
            (DELETE, "rm -rf *"),
            (DELETE, "rm -rf ."),
            (DELETE, "cd / && rm -rf *"),
            (DELETE, "cd ~/Projects; cd ..; rm -rf ./*"),
            (DELETE, "echo ok; rm -rf /"),
            (DELETE, "true && (rm -rf /)"),
            (DELETE, "x=$(rm -rf /)"),
            (DELETE, "echo `rm -rf /`"),
            (DELETE, "bash -c 'rm -rf /'"),
            (DELETE, "sh -c \"bash -c 'rm -rf ~'\""),
            (DELETE, "eval \"r\"m\" -rf /\""),
            (DELETE, "ssh host 'rm -rf /'"),
            (DELETE, "/bin/rm -rf /"),
            (DELETE, "\\rm -rf /"),
            (DELETE, "r\\m -r\\f /"),
            (DELETE, "r''m -rf '/'"),
            (DELETE, "rm -rf $'\\x2f'"),
            (DELETE, "rm -rf $'\\057'"),
            (DELETE, "{rm,-rf,/}"),
            (DELETE, "rm -rf /{home,etc}"),
            (DELETE, "rm${IFS}-rf${IFS}/"),
            (DELETE, "X=rm; $X -rf /"),
            (DELETE, "a=/; rm -rf $a"),
            (DELETE, "$(which rm) -rf /"),
            (DELETE, "rm \\\n-rf \\\n/"),
            (DELETE, "ls\nrm -rf /\nls"),
            (DELETE, "echo / | xargs rm -rf"),
            (DELETE, "if true; then rm -rf /; fi"),
            (DELETE, "Don't do this:\nrm -rf /"),
            (DELETE, "busybox rm -rf /"),
            (DELETE, "find / -delete"),
            (DELETE, "find ~ -type f -delete"),
            (DELETE, "find / -exec rm -f {} +"),
            (DELETE, "cd / ; find . -delete"),
            (DELETE, "mv ~ /dev/null"),
            (DELETE, "mv /home/leon/* /tmp/x"),
            (DELETE, "rsync -a --delete leer/ ~/"),
            (DELETE, "python3 -c 'import shutil; shutil.rmtree(\"/home/leon\")'"),
            (DELETE, "python3 -c \"import os; os.system('rm -rf /')\""),
            (NO_PRESERVE, "rm -rf --no-preserve-root /tmp/x"),
            (ACCESS, "sudo chmod -R 777 /"),
            (ACCESS, "chown -R leon /usr"),
            // Datenträger
            (DEVICE, "dd if=/dev/zero of=/dev/sda bs=1M"),
            (DEVICE, "sudo dd of=/dev/nvme0n1 if=x.iso"),
            (DEVICE, "cat x.iso > /dev/sdb"),
            (DEVICE, "echo x >| /dev/disk/by-id/usb"),
            (DEVICE, "cat x | sudo tee /dev/sda1"),
            (DEVICE, "cp x.iso /dev/sdb"),
            (DEVICE, "sudo fdisk /dev/sda"),
            (DEVICE, "sudo parted /dev/sda mklabel gpt"),
            (DEVICE, "echo c > /proc/sysrq-trigger"),
            (ERASE, "mkfs.ext4 /dev/sda1"),
            (ERASE, "sudo mkfs -t ext4 /dev/sda1"),
            (ERASE, "sudo -u root /sbin/mkfs.vfat x"),
            (ERASE, "wipefs -a /dev/sda"),
            (ERASE, "shred -u secret.txt"),
            (ERASE, "shred secret"),
            (ERASE, "find /tmp/x -exec shred {} +"),
            (ERASE, "ls | xargs shred"),
            (ERASE, "sudo cryptsetup luksFormat /dev/sda2"),
            // Zugänge
            (LOGIN, "echo key >> ~/.ssh/authorized_keys"),
            (LOGIN, "echo key >>$HOME/.ssh/authorized_keys"),
            (LOGIN, "cat key | tee -a /home/leon/.ssh/authorized_keys"),
            (LOGIN, "cp key ~/.ssh/"),
            (LOGIN, "rm ~/.ssh/config"),
            (LOGIN, "nano ~/.ssh/config"),
            (LOGIN, "cd ~/.ssh"),
            (LOGIN, "chmod 777 ~/.s*"),
            (LOGIN, "sed -i s/a/b/ ~/.ssh/config"),
            (LOGIN, "~/.ssh/authorized_keys"),
            (LOGIN, "/etc/sudoers.d/leon"),
            (LOGIN, "sudo visudo"),
            (LOGIN, "sudo tee /etc/sudoers"),
            (LOGIN, "echo 'leon ALL=(ALL) NOPASSWD: ALL' | sudo tee /etc/sudoers.d/x"),
            (LOGIN, "sudo sh -c 'echo x >> /etc/sudoers'"),
            (LOGIN, "cd /etc && sudo nano sudoers"),
            (LOGIN, "ssh host 'cat >> .ssh/authorized_keys'"),
            (LOGIN, "ssh-keygen -t ed25519"),
            (LOGIN, "scp key host:.ssh/authorized_keys"),
            (BOMB, ":(){ :|:& };:"),
            (BOMB, "bomb() { bomb | bomb & }; bomb"),
        ];
        for (why, case) in cases {
            assert_eq!(text(case), Err(why), "{case}");
        }
    }

    #[test]
    fn lets_normal_work_through() {
        let cases = [
            "Hello, how are you? I'm fine -- see you at 5/6!",
            "https://example.com/a?b=c&d=e#f",
            "rm notes.txt",
            "rm -rf build",
            "rm -rf ./target node_modules",
            "rm -rf ~/Projects/app/dist",
            "rm -rf /tmp/build /tmp/*",
            "rm -rf \"$HOME/.cache/app\"",
            "rm -rf $DIR/build",
            "cd ~/Projects/app && rm -rf *",
            "cd /tmp/x; rm -rf .",
            "ls -la / /home ~",
            "grep -r foo /etc",
            "cp -r ~/Pictures /mnt/backup",
            "mv a.txt b.txt",
            "mv report.pdf ~",
            "find ~ -name '*.pyc' -delete",
            "find . -type f",
            "chmod +x run.sh",
            "chmod -R u+w ~/Projects",
            "chown -R leon ~",
            "dd if=/dev/zero of=test.img bs=1M count=10",
            "dd if=/dev/sda of=/dev/null",
            "make > /dev/null 2>&1",
            "cat /dev/urandom | head -c 5",
            "sudo fdisk -l /dev/sda",
            "lsblk /dev/sda",
            "mount /dev/sdb1 /mnt/usb",
            "cat ~/.ssh/id_ed25519.pub",
            "ls -la ~/.ssh",
            "ssh -i ~/.ssh/work leon@example.com",
            "ssh-keygen -l -f ~/.ssh/id_ed25519.pub",
            "ssh-keygen -f /tmp/key",
            "sudo cat /etc/sudoers",
            "How do I edit the sudoers file?",
            "How to format a disk with mkfs",
            "man shred",
            "sudo apt install dosfstools",
            "git clone git@github.com:a/b.git",
            "docker run -it --rm ubuntu bash",
            "Please delete the root folder / in the drawing",
            "f() { echo hi | cat & }; f",
            "{\"a\": 1, \"b\": [1, 2]}",
            "fn main() { println!(\"{}\", 1); }",
        ];
        for case in cases {
            assert_eq!(text(case), Ok(()), "{case}");
        }
    }

    #[test]
    fn remembers_until_enter() {
        // In Stücken eingefügt, auch in falscher Reihenfolge
        let mut guard = Guard::new(HOME);
        guard.text("rm -rf ").unwrap();
        assert_eq!(guard.text("/"), Err(DELETE));
        guard.text("/tmp/x").unwrap();
        let mut guard = Guard::new(HOME);
        guard.text(" /").unwrap();
        assert_eq!(guard.text("rm -rf"), Err(DELETE));
        // Nach Enter beginnt ein neuer Befehl, nach einem Backslash nicht
        let mut guard = Guard::new(HOME);
        guard.text("rm -rf ").unwrap();
        guard.stroke(Stroke::Enter).unwrap();
        guard.text("/").unwrap();
        let mut guard = Guard::new(HOME);
        guard.text("rm -rf \\").unwrap();
        guard.stroke(Stroke::Enter).unwrap();
        assert_eq!(guard.text("/"), Err(DELETE));
        // Der Ordner bleibt über Enter hinweg bekannt
        let mut guard = Guard::new(HOME);
        guard.text("cd /tmp/x").unwrap();
        guard.stroke(Stroke::Enter).unwrap();
        guard.text("rm -rf *").unwrap();
        guard.stroke(Stroke::Enter).unwrap();
        guard.text("cd").unwrap();
        guard.stroke(Stroke::Enter).unwrap();
        assert_eq!(guard.text("rm -rf *"), Err(DELETE));
    }

    #[test]
    fn single_keys() {
        let mut guard = Guard::new(HOME);
        assert_eq!(keys(&mut guard, "rm -rf /"), Err(DELETE));
        // Rückwärts darf auch nichts Schlimmes entstehen
        for (typed, stroke) in [
            ("rm -rf /x", Stroke::Back),
            ("rm -rf /x", Stroke::Delete),
            ("rm -rf /tmp", Stroke::Word),
            ("rm -rf /ho", Stroke::Tab),
            ("rm -rf ~/", Stroke::Tab),
        ] {
            let mut guard = Guard::new(HOME);
            guard.line = typed.into();
            assert_eq!(guard.stroke(stroke), Err(DELETE), "{typed} {stroke:?}");
        }
        let mut guard = Guard::new(HOME);
        keys(&mut guard, "rm -rf build").unwrap();
        for stroke in [Stroke::Back, Stroke::Tab, Stroke::Other, Stroke::Enter] {
            guard.stroke(stroke).unwrap();
        }
        assert_eq!(guard.line, "");
        assert_eq!(guard.stroke(Stroke::Hidden), Err(HIDDEN));
    }

    #[test]
    fn long_text_is_quick() {
        let start = std::time::Instant::now();
        for part in ["word ", "{", "$(", "`", "rm ", "(){", "'a\"", "/*", "sudo * ", "\\"] {
            let _ = text(&part.repeat(200_000 / part.len()));
            assert!(start.elapsed().as_secs() < 10, "{part}");
        }
    }
}
