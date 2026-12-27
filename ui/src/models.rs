//! Speech models: what exists, where it is stored and how it gets here after your approval.

use std::{
    env,
    ffi::OsStr,
    fs::{self, File, OpenOptions, TryLockError},
    hash::{BuildHasher, Hasher, RandomState},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};

use rustix::{
    fs::{CWD, OFlags, RenameFlags, renameat_with},
    io::Errno,
};
use sha2::{Digest, Sha256};

use crate::settings::folder;

/// How often a download that waits for something looks whether it should stop.
const LOOK: Duration = Duration::from_millis(50);
const CHUNK: usize = 64 * 1024;
/// A server that sends nothing for this long is gone.
const SILENCE: Duration = Duration::from_secs(30);
/// This file is in a folder that came from here. Only such a folder may be replaced.
const MARKER: &str = ".stoop-piper";
/// The list of what is in an archive has to be shorter than this.
const LIST: u64 = 1 << 20;

#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    file: &'static str,
    repository: &'static str,
    revision: &'static str,
    pub bytes: u64,
    sha256: &'static str,
}

/// The first model is the default.
pub const MODELS: [Model; 3] = [
    Model {
        id: "parakeet",
        name: "Parakeet",
        file: "parakeet-ultra-Q8_0.gguf",
        repository: "parakeet-ultra-gguf",
        revision: "a1539be1b849ea7463b88343e5277b373d0c4ea9",
        bytes: 740_363_168,
        sha256: "007a59761e9258779f189df396b50d12b83bb5b79e66df4b955c230d2f2a0a59",
    },
    Model {
        id: "whisper-turbo",
        name: "Whisper Turbo",
        file: "whisper-large-v3-turbo-Q5_K_M.gguf",
        repository: "whisper-large-v3-turbo-gguf",
        revision: "18ada752005f5fddef499256f9a458d0b37a203a",
        bytes: 619_628_096,
        sha256: "06fc9923c09fb3ae878ea12c34d1be3ed18fad039ab14b4b045c7b6c40af56b2",
    },
    Model {
        id: "whisper-small",
        name: "Whisper Small",
        file: "whisper-small-Q8_0.gguf",
        repository: "whisper-small-gguf",
        revision: "4afdc7942ecf1997f359deae48a63506b062eac4",
        bytes: 269_751_136,
        sha256: "9b9c8811bbcc82a7766f0fb0925614bdacb0923b2cc630daeac17108b655b860",
    },
];

/// Only detects whether someone is speaking.
pub const VAD: Model = Model {
    id: "vad",
    name: "Silero VAD",
    file: "silero-vad-v6.2-F32.gguf",
    repository: "silero-vad-v6.2-gguf",
    revision: "a9b2d61c20ae4ddf3644edb34969e8185a485448",
    bytes: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};

pub fn directory() -> PathBuf {
    if let Some(path) = env::var_os("STOOP_MODELS") {
        return PathBuf::from(path);
    }
    if cfg!(test) {
        return env::temp_dir().join(format!("stoop-ui-{}", std::process::id())).join("models");
    }
    folder("XDG_DATA_HOME", ".local/share").join("models")
}

impl Model {
    pub fn path(&self) -> PathBuf {
        directory().join(self.file)
    }

    pub fn exists(&self) -> bool {
        self.path().is_file()
    }

    pub fn part(&self) -> Part {
        Part {
            name: self.name,
            url: format!("https://huggingface.co/handy-computer/{}/resolve/{}/{}", self.repository, self.revision, self.file),
            path: self.path(),
            bytes: self.bytes,
            sha256: self.sha256.into(),
            allow_link: true,
            is_archive: false,
        }
    }
}

/// One file to download. Its content is known before, so it does not matter who delivers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub name: &'static str,
    pub url: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    /// External speech models may be read through a link, never written through one.
    pub allow_link: bool,
    /// A `.tar.gz` with one folder in it, which gets the name `path`
    pub is_archive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    Partial,
    Installed,
    Verified,
    Corrupted,
}

/// Invalidate an earlier verification when the file is replaced or modified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    device: u64,
    inode: u64,
    links: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<fs::Metadata> for Stamp {
    fn from(meta: fs::Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            links: meta.nlink(),
            size: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// A cached verification belongs to the link, its target and the file it resolved to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub linked: bool,
    link: Option<(Stamp, PathBuf)>,
    file: Option<Stamp>,
}

impl Part {
    fn installed_path(&self) -> PathBuf {
        if self.is_archive { self.path.join("piper") } else { self.path.clone() }
    }

    /// Cheap metadata for the list. Never open a file or walk through an unowned runtime directory.
    pub fn inspect(&self) -> (State, Snapshot) {
        let mut snapshot = Snapshot::default();
        let meta = match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let state = match fs::symlink_metadata(self.path.with_extension("part")) {
                    Ok(meta) if meta.is_file() && meta.nlink() == 1 => State::Partial,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => State::NotInstalled,
                    _ => State::Corrupted,
                };
                return (state, snapshot);
            }
            Err(_) => return (State::Corrupted, snapshot),
            Ok(_) if self.is_archive && !is_own(&self.path) => return (State::Corrupted, snapshot),
            Ok(meta) => meta,
        };
        let installed = if self.is_archive {
            fs::symlink_metadata(self.installed_path())
        } else if self.allow_link && meta.is_symlink() {
            snapshot.linked = true;
            let Ok(target) = fs::read_link(&self.path) else { return (State::Corrupted, snapshot) };
            snapshot.link = Some((meta.into(), target));
            fs::metadata(&self.path)
        } else {
            if self.allow_link && meta.is_file() && meta.nlink() > 1 {
                snapshot.linked = true;
            }
            Ok(meta)
        };
        let Ok(meta) = installed else { return (State::Corrupted, snapshot) };
        let (bytes, _) = self.installed_manifest();
        if !meta.is_file() || !snapshot.linked && meta.nlink() != 1 || meta.len() != bytes || self.is_archive && meta.mode() & 0o111 == 0 {
            return (State::Corrupted, snapshot);
        }
        snapshot.file = Some(meta.into());
        (State::Installed, snapshot)
    }

    fn installed_manifest(&self) -> (u64, &str) {
        if self.is_archive { crate::voice::piper::EXECUTABLE } else { (self.bytes, &self.sha256) }
    }

    /// Verify the installed file locally, including the executable rather than the compressed archive.
    pub fn verify(&self, go_on: &AtomicBool) -> io::Result<State> {
        check(go_on)?;
        let (state, snapshot) = self.inspect();
        if state != State::Installed {
            return Ok(state);
        }
        let path = self.installed_path();
        let flags = if snapshot.link.is_some() { OFlags::NONBLOCK } else { OFlags::NOFOLLOW | OFlags::NONBLOCK };
        let mut file = OpenOptions::new().read(true).custom_flags(flags.bits().cast_signed()).open(&path)?;
        if Some(Stamp::from(file.metadata()?)) != snapshot.file || !snapshot.linked && !is_at(&file, &path) {
            return Ok(State::Corrupted);
        }
        let valid = sha256(&mut file, go_on)? == self.installed_manifest().1 && self.inspect().1 == snapshot;
        Ok(if valid { State::Verified } else { State::Corrupted })
    }

    pub fn remove(&self, go_on: &AtomicBool) -> io::Result<()> {
        check(go_on)?;
        let unfinished = self.path.with_extension("part");
        if fs::symlink_metadata(&unfinished).is_ok() {
            let file = claim(&unfinished, go_on)?;
            check(go_on)?;
            if is_at(&file, &unfinished) {
                fs::remove_file(unfinished)?;
            }
        }
        check(go_on)?;
        match fs::symlink_metadata(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
            Ok(meta) if !self.is_archive && meta.is_file() && meta.nlink() == 1 => fs::remove_file(&self.path),
            Ok(_) if self.is_archive && is_own(&self.path) => fs::remove_dir_all(&self.path),
            Ok(_) => Err(foreign(&self.path)),
        }
    }

    /// Downloads the file and reports the number of bytes along the way. An interrupted download resumes where it
    /// stopped. Only after the checksum passes does it get its name. As soon as `go_on` is off, the download stops,
    /// whatever it is waiting for, and changes nothing anymore.
    pub fn download(&self, go_on: &AtomicBool, progress: impl FnMut(u64)) -> Result<(), String> {
        self.attempt(go_on, progress, false).map_err(|e| match go_on.load(Ordering::Relaxed) {
            true => format!("{} could not be downloaded: {e}", self.name),
            false => "The download is paused".into(),
        })
    }

    /// Discard the old prefix under the download lock. Keep the final name until atomic replacement succeeds.
    pub fn repair(&self, go_on: &AtomicBool, progress: impl FnMut(u64)) -> Result<(), String> {
        self.attempt(go_on, progress, true).map_err(|e| format!("{} could not be repaired: {e}", self.name))
    }

    fn attempt(&self, go_on: &AtomicBool, progress: impl FnMut(u64), restart: bool) -> io::Result<()> {
        check(go_on)?;
        let unfinished = self.path.with_extension("part");
        fs::create_dir_all(self.path.parent().unwrap_or(&self.path))?;
        self.may_replace()?;
        let mut file = claim(&unfinished, go_on)?;
        check(go_on)?;
        if restart {
            file.set_len(0)?;
        }
        let digest = self.fill(&mut file, go_on, progress)?;
        check(go_on)?;
        if digest.as_deref() != Some(&self.sha256) || file.metadata()?.len() != self.bytes {
            if is_at(&file, &unfinished) {
                let _ = fs::remove_file(&unfinished);
            }
            return Err(io::Error::other("the file is damaged, please try again"));
        }
        if self.is_archive {
            if !is_at(&file, &unfinished) {
                return Err(io::Error::other("something else took the place of the file"));
            }
            unpack(&file, &self.path, go_on, || self.may_replace())?;
            // The lock is still there, so this is no file of the next attempt.
            return if is_at(&file, &unfinished) { fs::remove_file(&unfinished) } else { Ok(()) };
        }
        self.may_replace()?;
        if !is_at(&file, &unfinished) {
            return Err(io::Error::other("something else took the place of the file"));
        }
        check(go_on)?;
        fs::rename(&unfinished, &self.path)
    }

    /// Whether the result may go to its place. What stoop did not put there stays, links included.
    fn may_replace(&self) -> io::Result<()> {
        let is_free = match fs::symlink_metadata(&self.path) {
            Err(e) => e.kind() == io::ErrorKind::NotFound,
            Ok(there) if self.is_archive => there.is_dir() && (is_own(&self.path) || fs::read_dir(&self.path)?.next().is_none()),
            Ok(there) => there.is_file() && there.nlink() == 1,
        };
        if is_free { Ok(()) } else { Err(foreign(&self.path)) }
    }

    /// Hash only the prefix the server accepted and each incoming chunk. None means an invalid length.
    fn fill(&self, file: &mut File, go_on: &AtomicBool, mut progress: impl FnMut(u64)) -> io::Result<Option<String>> {
        let mut hash = Sha256::new();
        // Advisory locks alone cannot detect another writer changing bytes already hashed.
        let mut stamp = Stamp::from(file.metadata()?);
        let mut done = file.seek(SeekFrom::End(0))?;
        let answers = request(self.url.clone(), done)?;
        loop {
            check(go_on)?;
            match answers.recv_timeout(LOOK) {
                Ok(Answer::Status(status @ (206 | 416))) => {
                    if done > self.bytes {
                        return Ok(None);
                    }
                    hash_prefix(file, &mut hash, done, go_on)?;
                    if status == 416 {
                        break;
                    }
                }
                Ok(Answer::Status(200)) => {
                    done = 0;
                    file.set_len(0)?;
                    stamp = file.metadata()?.into();
                    file.rewind()?;
                }
                Ok(Answer::Status(status)) => return Err(io::Error::other(format!("HTTP {status}"))),
                Ok(Answer::Data(data)) if data.is_empty() => break,
                Ok(Answer::Data(data)) => {
                    if data.len() as u64 > self.bytes - done {
                        return Ok(None);
                    }
                    progress(done);
                    check(go_on)?;
                    if !unchanged(file, &stamp)? {
                        return Ok(None);
                    }
                    file.write_all(&data)?;
                    stamp = file.metadata()?.into();
                    hash.update(&data);
                    done += data.len() as u64;
                }
                Ok(Answer::Failed(why)) => return Err(io::Error::other(why)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("the transfer broke off")),
            }
        }
        Ok((done == self.bytes && unchanged(file, &stamp)?).then(|| format!("{:x}", hash.finalize())))
    }
}

/// What the server says, in this order
enum Answer {
    Status(u16),
    /// Nothing in it means that this was all.
    Data(Vec<u8>),
    Failed(String),
}

/// Asks for a file, from this byte on. A thread of its own waits for the network and touches no file, so whoever stops a
/// download does not have to wait with it. It ends by itself, at the latest after [`SILENCE`].
fn request(url: String, from: u64) -> io::Result<Receiver<Answer>> {
    let (sender, receiver) = sync_channel(4);
    thread::Builder::new().name("download".into()).spawn(move || {
        if let Err(e) = transfer(&url, from, &sender) {
            let _ = sender.send(Answer::Failed(e.to_string()));
        }
    })?;
    Ok(receiver)
}

fn transfer(url: &str, from: u64, to: &SyncSender<Answer>) -> Result<(), ureq::Error> {
    let config = ureq::Agent::config_builder()
        .user_agent("stoop-ui")
        .timeout_resolve(Some(SILENCE))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(SILENCE))
        .timeout_per_read(Some(SILENCE))
        .timeout_per_write(Some(SILENCE))
        .http_status_as_error(false);
    let mut request = ureq::Agent::from(config.build()).get(url);
    if from > 0 {
        request = request.header("Range", format!("bytes={from}-"));
    }
    let mut response = request.call()?;
    let mut goes_on = to.send(Answer::Status(response.status().as_u16())).is_ok();
    let mut source = response.body_mut().with_config().limit(u64::MAX).reader();
    let mut buffer = vec![0; CHUNK];
    while goes_on {
        let count = source.read(&mut buffer)?;
        goes_on = to.send(Answer::Data(buffer[..count].to_vec())).is_ok() && count > 0;
    }
    Ok(())
}

fn check(go_on: &AtomicBool) -> io::Result<()> {
    if go_on.load(Ordering::Relaxed) { Ok(()) } else { Err(io::Error::other("stopped")) }
}

fn foreign(path: &Path) -> io::Error {
    io::Error::other(format!("{} is in the way. stoop did not create it, so it stays as it is", path.display()))
}

/// Opens the unfinished file for one attempt at a time. A link with this name is not followed, not even to look at it.
fn claim(path: &Path, go_on: &AtomicBool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false).custom_flags(OFlags::NOFOLLOW.bits().cast_signed());
    claim_with(path, go_on, || options.open(path))
}

fn claim_with(path: &Path, go_on: &AtomicBool, mut open: impl FnMut() -> io::Result<File>) -> io::Result<File> {
    // More often than this, nobody ends an attempt in between.
    for _ in 0..10 {
        let file = open().map_err(|e| if e.raw_os_error() == Some(Errno::LOOP.raw_os_error()) { foreign(path) } else { e })?;
        let about = file.metadata()?;
        // With a second name it is also the file of someone else.
        if !about.is_file() || about.nlink() > 1 {
            return Err(foreign(path));
        }
        // An earlier attempt may still be about to end.
        loop {
            check(go_on)?;
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => thread::sleep(LOOK),
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
        // It may also have published or deleted the file in the meantime.
        if is_at(&file, path) {
            return Ok(file);
        }
    }
    Err(io::Error::other("something else keeps taking the place of the file"))
}

/// Whether the path names this open file itself, and not a link to it.
fn is_at(file: &File, path: &Path) -> bool {
    let (Ok(open), Ok(named)) = (file.metadata(), fs::symlink_metadata(path)) else { return false };
    open.nlink() == 1 && (open.dev(), open.ino()) == (named.dev(), named.ino())
}

fn unchanged(file: &File, stamp: &Stamp) -> io::Result<bool> {
    let meta = file.metadata()?;
    if meta.nlink() != 1 {
        return Err(io::Error::other("something else took the place of the file"));
    }
    Ok(Stamp::from(meta) == *stamp)
}

fn hash_prefix(file: &mut File, hash: &mut Sha256, mut remaining: u64, go_on: &AtomicBool) -> io::Result<()> {
    file.rewind()?;
    let mut buffer = vec![0; CHUNK];
    while remaining > 0 {
        check(go_on)?;
        let chunk = &mut buffer[..remaining.min(CHUNK as u64) as usize];
        file.read_exact(chunk)?;
        hash.update(&*chunk);
        remaining -= chunk.len() as u64;
    }
    check(go_on)
}

fn sha256(file: &mut File, go_on: &AtomicBool) -> io::Result<String> {
    let mut hash = Sha256::new();
    hash_prefix(file, &mut hash, file.metadata()?.len(), go_on)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Whether this folder came from here.
fn is_own(folder: &Path) -> bool {
    fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir())
        && fs::symlink_metadata(folder.join(MARKER)).is_ok_and(|meta| meta.is_file() && meta.nlink() == 1)
}

/// A folder of one attempt alone, into which nobody else can look. It goes away with everything in it.
struct Staging(PathBuf);

impl Staging {
    fn beside(path: &Path) -> io::Result<Self> {
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".new-{}-{:016x}", std::process::id(), RandomState::new().build_hasher().finish()));
        let staging = path.with_file_name(name);
        // Fails if there is already something with this name.
        fs::DirBuilder::new().mode(0o700).create(&staging)?;
        Ok(Self(staging))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            eprintln!("{} could not be removed: {e}", self.0.display());
        }
    }
}

/// The folder appears as a whole or not at all, so a program in it never misses one of its libraries.
fn unpack(archive: &File, to: &Path, go_on: &AtomicBool, may_replace: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let name = to.file_name().unwrap_or_default();
    let tar = |arguments: &[&str]| {
        // It reads the file that was checked, not whatever has its name by now.
        let mut archive = archive;
        archive.rewind()?;
        let mut tar = Command::new("tar");
        tar.args(arguments).stdin(archive.try_clone()?).env("LC_ALL", "C").env_remove("TAR_OPTIONS");
        io::Result::Ok(tar)
    };
    let list = run(&mut tar(&["-P", "--numeric-owner", "--quoting-style=c", "-tvzf", "-"])?, go_on)?;
    if let Some(line) = String::from_utf8_lossy(&list).lines().find(|line| !is_harmless(line, name)) {
        return Err(io::Error::other(format!("the archive wants to write outside of its folder: {line}")));
    }
    let staging = Staging::beside(to)?;
    run(tar(&["-xzf", "-", "-C"])?.arg(&staging.0), go_on)?;
    let new = staging.0.join(name);
    if !fs::symlink_metadata(&new)?.is_dir() {
        return Err(io::Error::other("there is no folder in the archive"));
    }
    OpenOptions::new().write(true).create_new(true).open(new.join(MARKER))?;
    may_replace()?;
    check(go_on)?;
    if !is_own(to) {
        // Also replaces an empty folder, and fails if it is no longer empty.
        return fs::rename(&new, to);
    }
    // What was there before goes away with the staging folder.
    match renameat_with(CWD, &new, CWD, to, RenameFlags::EXCHANGE) {
        Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => replace_in_two_steps(&new, to),
        result => result.map_err(Into::into),
    }
}

/// For file systems that cannot swap two folders. If the second step fails, the old folder comes back.
fn replace_in_two_steps(new: &Path, to: &Path) -> io::Result<()> {
    let old = new.with_file_name("old");
    fs::rename(to, &old)?;
    fs::rename(new, to).inspect_err(|_| drop(fs::rename(&old, to)))
}

/// Whether this line from the list of an archive stays inside of its folder. A link may only point further down: without
/// any `..`, no detour over other links leads out either.
fn is_harmless(line: &str, folder: &OsStr) -> bool {
    let goes_down = |path: &str| {
        let mut parts = Path::new(path).components().peekable();
        parts.peek().is_some() && parts.all(|part| matches!(part, Component::Normal(_)))
    };
    let is_inside = |path: &str| goes_down(path) && Path::new(path).starts_with(folder);
    let Some((name, rest)) = quoted(line) else { return false };
    let target = quoted(rest).filter(|(_, rest)| rest.is_empty()).map(|(target, _)| target);
    is_inside(name)
        && match line.as_bytes()[0] {
            b'd' => rest.is_empty(),
            b'-' => rest.is_empty() && Path::new(name) != folder,
            b'l' => target.is_some_and(goes_down) && Path::new(name) != folder,
            b'h' => target.is_some_and(is_inside) && Path::new(name) != folder,
            // Neither devices nor pipes
            _ => false,
        }
}

/// The first text in quotes, and what is behind it. Inside, a quote has a backslash in front of it.
fn quoted(line: &str) -> Option<(&str, &str)> {
    let (_, text) = line.split_once('"')?;
    let mut is_escaped = false;
    let end = text.bytes().position(|byte| {
        let is_end = byte == b'"' && !is_escaped;
        is_escaped = byte == b'\\' && !is_escaped;
        is_end
    })?;
    Some((&text[..end], &text[end + 1..]))
}

/// Runs a program to its end, or until the download stops, and returns what it wrote.
fn run(command: &mut Command, go_on: &AtomicBool) -> io::Result<Vec<u8>> {
    // Whoever writes more than this finds its pipe closed.
    fn collect(pipe: Option<impl Read + Send + 'static>, most: u64) -> thread::JoinHandle<Vec<u8>> {
        thread::spawn(move || {
            let mut text = Vec::new();
            let _ = pipe.map(|pipe| pipe.take(most).read_to_end(&mut text));
            text
        })
    }
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (text, log) = (collect(child.stdout.take(), LIST), collect(child.stderr.take(), 1 << 13));
    let status = loop {
        if let Err(stopped) = check(go_on) {
            let _ = child.kill();
            child.wait()?;
            return Err(stopped);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(5));
    };
    let (text, log) = (text.join().unwrap_or_default(), log.join().unwrap_or_default());
    // A list without its end says nothing about the rest. Whoever wrote it may have failed only because of that.
    if text.len() as u64 == LIST {
        return Err(io::Error::other("there is too much in the archive"));
    }
    if status.success() {
        return Ok(text);
    }
    let log = String::from_utf8_lossy(&log);
    Err(io::Error::other(if log.trim().is_empty() { status.to_string() } else { log.trim().to_owned() }))
}

#[cfg(test)]
pub mod tests {
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{Arc, Mutex},
        time::Instant,
    };

    use super::*;
    use crate::env::tests::Folder;

    pub fn sha256(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    impl Part {
        /// Goes on for as long as the answer to every progress is yes.
        pub fn download_while(&self, mut progress: impl FnMut(u64) -> bool) -> Result<(), String> {
            let go_on = AtomicBool::new(true);
            self.download(&go_on, |done| go_on.store(progress(done), Ordering::Relaxed))
        }
    }

    /// Stands for huggingface.co and github.com, on this computer.
    pub struct Server {
        url: String,
        /// The path of every request, and where its range starts
        asked: Arc<Mutex<Vec<(String, u64)>>>,
        /// While this is on, only the first half of a file arrives.
        pub is_slow: Arc<AtomicBool>,
    }

    impl Server {
        pub fn start(files: Vec<(&'static str, Vec<u8>)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (asked, is_slow) = (Arc::<Mutex<Vec<_>>>::default(), Arc::new(AtomicBool::new(false)));
            let (log, slow, files) = (asked.clone(), is_slow.clone(), Arc::new(files));
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let (log, slow, files) = (log.clone(), slow.clone(), files.clone());
                    thread::spawn(move || {
                        let mut stream = stream.unwrap();
                        let head: Vec<String> = BufReader::new(stream.try_clone().unwrap())
                            .lines()
                            .map_while(Result::ok)
                            .take_while(|line| !line.is_empty())
                            .map(|line| line.to_lowercase())
                            .collect();
                        let path = head[0].split(' ').nth(1).unwrap().trim_start_matches('/').to_owned();
                        let from = head.iter().find_map(|line| line.strip_prefix("range: bytes=")?.trim_end_matches('-').parse().ok());
                        log.lock().unwrap().push((path.clone(), from.unwrap_or(0)));
                        let Some((_, body)) = files.iter().find(|(name, _)| *name == path) else {
                            return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").unwrap();
                        };
                        let start = from.unwrap_or(0) as usize;
                        if start >= body.len() {
                            return stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n").unwrap();
                        }
                        let (status, body) = (if from.is_some() { "206 Partial Content" } else { "200 OK" }, &body[start..]);
                        write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                        // Whoever cancels closes the connection.
                        let _ = stream.write_all(&body[..body.len() / 2]);
                        while slow.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(5));
                        }
                        let _ = stream.write_all(&body[body.len() / 2..]);
                    });
                }
            });
            Self { url, asked, is_slow }
        }

        /// The same part, but from here and with this content
        pub fn serve(&self, part: Part, file: &str, content: &[u8]) -> Part {
            Part { url: format!("{}/{file}", self.url), bytes: content.len() as u64, sha256: sha256(content), ..part }
        }

        pub fn asked(&self) -> Vec<(String, u64)> {
            std::mem::take(&mut self.asked.lock().unwrap())
        }
    }

    /// Like the archive of Piper: one folder with a program, a library and a link to it
    pub fn archive(script: &str) -> Vec<u8> {
        let folder = Folder::create();
        let home = folder.0.join("piper");
        fs::create_dir(&home).unwrap();
        crate::voice::speak::tests::mock(&home, "piper", script);
        fs::write(home.join("libpiper.so.1"), "library").unwrap();
        std::os::unix::fs::symlink("libpiper.so.1", home.join("libpiper.so")).unwrap();
        Command::new("tar").args(["-czf", "-", "-C"]).arg(&folder.0).arg("piper").output().unwrap().stdout
    }

    fn part(folder: &Folder) -> Part {
        let path = folder.0.join("models/voice.onnx");
        Part { name: "Kerstin", url: String::new(), path, bytes: 0, sha256: String::new(), allow_link: false, is_archive: false }
    }

    pub fn speech_model(folder: &Folder) -> &'static Model {
        let file = folder.0.join("test.gguf").to_str().unwrap().to_owned().leak();
        Box::leak(Box::new(Model { file, bytes: 4, sha256: sha256(b"good").leak(), ..VAD }))
    }

    #[test]
    fn a_link_to_a_shared_speech_model_is_read_only() {
        let folder = Folder::create();
        let model = speech_model(&folder);
        let target = folder.0.join("external");
        fs::write(&target, b"good").unwrap();
        fs::hard_link(&target, folder.0.join("second")).unwrap();
        std::os::unix::fs::symlink(&target, model.path()).unwrap();
        let stamps = || (Stamp::from(fs::symlink_metadata(model.path()).unwrap()), Stamp::from(fs::metadata(&target).unwrap()));
        let before = stamps();
        let go_on = AtomicBool::new(true);
        let part = model.part();
        assert!(model.exists());
        assert_eq!(part.verify(&go_on).unwrap(), State::Verified);
        assert!(part.repair(&go_on, |_| {}).is_err());
        assert!(part.remove(&go_on).is_err());
        assert_eq!(stamps(), before);
        assert_eq!(fs::read_link(model.path()).unwrap(), target);
        assert_eq!(fs::metadata(&target).unwrap().nlink(), 2);
        assert_eq!(fs::read(&target).unwrap(), b"good");
        fs::remove_file(target).unwrap();
        assert!(!model.exists());
        assert_eq!(part.verify(&go_on).unwrap(), State::Corrupted);
        // A direct hard link to a shared speech model is also readable and read-only.
        fs::remove_file(model.path()).unwrap();
        let shared = folder.0.join("second");
        fs::hard_link(&shared, model.path()).unwrap();
        let before = Stamp::from(fs::symlink_metadata(model.path()).unwrap());
        assert!(model.exists());
        assert_eq!(part.inspect().0, State::Installed);
        assert!(part.inspect().1.linked);
        assert_eq!(part.verify(&go_on).unwrap(), State::Verified);
        assert!(part.repair(&go_on, |_| {}).is_err());
        assert!(part.remove(&go_on).is_err());
        assert_eq!(Stamp::from(fs::symlink_metadata(model.path()).unwrap()), before);
        assert_eq!(fs::metadata(&shared).unwrap().nlink(), 2);
        assert_eq!(fs::read(&shared).unwrap(), b"good");
    }

    #[test]
    fn claim_retries_when_the_previous_attempt_unlinks_the_open_file() {
        let folder = Folder::create();
        let path = folder.0.join("model.part");
        let mut attempts = 0;
        let claimed = claim_with(&path, &AtomicBool::new(true), || {
            attempts += 1;
            let file = File::create_new(&path)?;
            if attempts == 1 {
                fs::remove_file(&path)?;
                assert_eq!(file.metadata()?.nlink(), 0);
            }
            Ok(file)
        })
        .unwrap();
        assert_eq!(attempts, 2);
        assert!(is_at(&claimed, &path));
    }

    #[test]
    fn every_hugging_face_file_uses_a_commit_instead_of_a_branch() {
        use crate::voice::piper::{Piper, VOICES};
        let folder = Folder::create();
        let piper = Piper::below(&folder.0, None);
        let speech = MODELS.iter().chain([&VAD]).map(Model::part);
        let voices = VOICES.iter().flat_map(|voice| piper.parts(voice));
        for part in speech.chain(voices) {
            assert!(!part.url.contains("/resolve/main/"));
            let revision = part.url.split_once("/resolve/").unwrap().1.split('/').next().unwrap();
            assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()), "{}", part.url);
            if part.url.contains("piper-voices") {
                assert_eq!(revision, "217ddc79818708b078d0d14a8fae9608b9d77141");
            }
        }
    }

    #[test]
    fn wrong_prefix_wrong_length_and_excess_bytes_are_never_published() {
        let folder = Folder::create();
        let content = vec![6; 3 * CHUNK + 1];
        let server = Server::start(vec![("model", content.clone())]);
        let part = server.serve(part(&folder), "model", &content);
        let unfinished = part.path.with_extension("part");
        assert!(part.download(&AtomicBool::new(false), |_| panic!()).is_err());
        assert!(!unfinished.exists() && server.asked().is_empty());
        fs::create_dir_all(part.path.parent().unwrap()).unwrap();
        for size in [CHUNK + 1, content.len(), content.len() + 1] {
            let mut prefix = vec![6; size];
            prefix[CHUNK] ^= 1;
            fs::write(&unfinished, prefix).unwrap();
            assert!(part.download_while(|_| true).unwrap_err().contains("damaged"));
            assert!(!part.path.exists() && !unfinished.exists());
            assert_eq!(server.asked(), [("model".into(), size as u64)]);
        }
        for bytes in [1, part.bytes - 1, part.bytes + 1] {
            let wrong = Part { bytes, ..part.clone() };
            assert!(wrong.download_while(|done| done < bytes).unwrap_err().contains("damaged"));
            assert!(!wrong.path.exists() && !unfinished.exists());
        }
    }

    #[test]
    fn an_ignored_range_restarts_both_the_file_and_the_hash() {
        let folder = Folder::create();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let content = b"start again";
        let part = Part {
            path: folder.0.join("file"),
            url: format!("http://{}/file", listener.local_addr().unwrap()),
            bytes: content.len() as u64,
            sha256: sha256(content),
            ..part(&folder)
        };
        fs::write(part.path.with_extension("part"), "wrong").unwrap();
        let server = thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let headers = BufReader::new(&stream).lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect::<Vec<_>>();
            assert!(headers.iter().any(|line| line.to_lowercase() == "range: bytes=5-"));
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", content.len()).unwrap();
            stream.write_all(content).unwrap();
        });
        let mut first = None;
        part.download_while(|n| *first.get_or_insert(n) == 0).unwrap();
        assert_eq!(fs::read(&part.path).unwrap(), content);
        server.join().unwrap();
    }

    #[test]
    fn offline_verification_and_clean_repair_reject_links() {
        use std::os::unix::fs::symlink;
        let folder = Folder::create();
        let content = vec![9; CHUNK + 17];
        let server = Server::start(vec![("voice", content.clone())]);
        let part = server.serve(part(&folder), "voice", &content);
        let unfinished = part.path.with_extension("part");
        let go_on = AtomicBool::new(true);
        assert_eq!(part.verify(&go_on).unwrap(), State::NotInstalled);
        fs::create_dir_all(part.path.parent().unwrap()).unwrap();
        fs::write(&unfinished, b"junk").unwrap();
        assert_eq!(part.verify(&go_on).unwrap(), State::Partial);
        fs::write(&part.path, b"short").unwrap();
        assert_eq!(part.verify(&go_on).unwrap(), State::Corrupted);
        fs::write(&part.path, &content).unwrap();
        assert_eq!(part.inspect().0, State::Installed);
        assert_eq!(part.verify(&go_on).unwrap(), State::Verified);
        assert!(part.verify(&AtomicBool::new(false)).is_err());
        let mut wrong = content.clone();
        wrong[CHUNK] ^= 1;
        fs::write(&part.path, wrong).unwrap();
        assert_eq!(part.verify(&go_on).unwrap(), State::Corrupted);
        assert!(server.asked().is_empty());
        part.repair(&go_on, |_| {}).unwrap();
        assert_eq!(server.asked(), [("voice".into(), 0)]);
        assert_eq!(part.verify(&go_on).unwrap(), State::Verified);
        assert!(!unfinished.exists());
        let mine = folder.0.join("mine");
        fs::rename(&part.path, &mine).unwrap();
        symlink(&mine, &part.path).unwrap();
        assert_eq!(part.verify(&go_on).unwrap(), State::Corrupted);
        assert!(part.repair(&go_on, |_| {}).is_err() && part.remove(&go_on).is_err());
        fs::remove_file(&part.path).unwrap();
        symlink(&mine, &unfinished).unwrap();
        assert!(part.repair(&go_on, |_| {}).is_err() && part.remove(&go_on).is_err());
        assert_eq!(fs::read(&mine).unwrap(), content);
        assert!(server.asked().is_empty());
    }

    #[test]
    fn runtime_needs_ownership_an_executable_and_the_exact_binary() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let folder = Folder::create();
        let runtime = crate::voice::piper::Piper::below(&folder.0, None).runtime();
        let binary = runtime.path.join("piper");
        let marker = runtime.path.join(MARKER);
        fs::create_dir(&runtime.path).unwrap();
        let file = File::create(&binary).unwrap();
        file.set_len(crate::voice::piper::EXECUTABLE.0).unwrap();
        assert_eq!(runtime.inspect().0, State::Corrupted);
        let go_on = AtomicBool::new(true);
        assert!(runtime.remove(&go_on).is_err());
        fs::write(&marker, "").unwrap();
        assert_eq!(runtime.inspect().0, State::Corrupted);
        file.set_permissions(fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(runtime.inspect().0, State::Installed);
        assert_eq!(runtime.verify(&go_on).unwrap(), State::Corrupted);
        fs::remove_file(&binary).unwrap();
        symlink("/dev/null", &binary).unwrap();
        assert_eq!(runtime.verify(&go_on).unwrap(), State::Corrupted);
        runtime.remove(&go_on).unwrap();
        assert!(!runtime.path.exists());
    }

    #[test]
    fn a_file_gets_its_name_only_after_the_check() {
        let (folder, content) = (Folder::create(), vec![7; 300_000]);
        let server = Server::start(vec![("voice.onnx", content.clone())]);
        let part = server.serve(part(&folder), "voice.onnx", &content);
        let unfinished = part.path.with_extension("part");
        assert_eq!(part.download_while(|_| true), Ok(()));
        assert!(fs::read(&part.path).unwrap() == content && !unfinished.exists());
        // Something else than expected
        fs::remove_file(&part.path).unwrap();
        let other = Part { sha256: sha256(b"something else"), ..part.clone() };
        assert!(other.download_while(|_| true).unwrap_err().contains("damaged"));
        assert!(!part.path.exists() && !unfinished.exists());
        let gone = server.serve(part.clone(), "gone.onnx", &content);
        assert!(gone.download_while(|_| true).unwrap_err().contains("HTTP 404"));
        assert!(!part.path.exists());
    }

    #[test]
    fn a_stopped_download_goes_on_where_it_was() {
        let (folder, content) = (Folder::create(), (0..3_000_000_u32).map(|n| n as u8).collect::<Vec<u8>>());
        let server = Server::start(vec![("voice.onnx", content.clone())]);
        let part = server.serve(part(&folder), "voice.onnx", &content);
        let unfinished = part.path.with_extension("part");
        assert_eq!(part.download_while(|done| done == 0), Err("The download is paused".into()));
        let have = fs::metadata(&unfinished).unwrap().len();
        assert!(0 < have && have < part.bytes && !part.path.exists());
        assert_eq!(part.download_while(|done| done >= have), Ok(()));
        assert!(fs::read(&part.path).unwrap() == content && !unfinished.exists());
        assert_eq!(server.asked(), [("voice.onnx".into(), 0), ("voice.onnx".into(), have)]);
        // It was complete, and only the check was missing.
        fs::rename(&part.path, &unfinished).unwrap();
        assert_eq!(part.download_while(|_| panic!("nothing is left to download")), Ok(()));
        assert!(part.path.exists());
    }

    #[test]
    fn an_archive_becomes_a_folder_as_a_whole() {
        use std::os::unix::fs::PermissionsExt;
        let (folder, content) = (Folder::create(), archive("true"));
        let server = Server::start(vec![("piper.tar.gz", content.clone()), ("broken.tar.gz", b"no archive".to_vec())]);
        let part = Part { path: folder.0.join("piper"), is_archive: true, ..part(&folder) };
        let broken = server.serve(part.clone(), "broken.tar.gz", b"no archive");
        assert!(broken.download_while(|_| true).is_err() && !part.path.exists());
        // What is left of an earlier attempt does not get in the way.
        fs::create_dir(&part.path).unwrap();
        fs::remove_file(part.path.with_extension("part")).unwrap();
        let part = server.serve(part, "piper.tar.gz", &content);
        assert_eq!(part.download_while(|_| true), Ok(()));
        assert_eq!(fs::metadata(part.path.join("piper")).unwrap().permissions().mode() & 0o111, 0o111);
        assert_eq!(fs::read_to_string(part.path.join("libpiper.so")).unwrap(), "library");
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
    }

    /// Everything below this folder: what it is, where a link points and what is in a file
    fn all_in(folder: &Path) -> Vec<(PathBuf, String)> {
        let mut all = Vec::new();
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                all.extend(all_in(&path));
            }
            let content = match () {
                () if meta.is_symlink() => format!("link to {}", fs::read_link(&path).unwrap().display()),
                () if meta.is_dir() => "folder".into(),
                () => fs::read_to_string(&path).unwrap(),
            };
            all.push((path, content));
        }
        all.sort();
        all
    }

    /// An archive with these entries, which `tar` itself would not write like that: type, name, where it points
    fn crafted(entries: &[(u8, &str, &str)]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (kind, name, target) in entries {
            let content: &[u8] = if *kind == b'0' { b"evil" } else { b"" };
            let mut block = [0_u8; 512];
            let mut put = |at: usize, text: &[u8]| block[at..at + text.len()].copy_from_slice(text);
            put(0, name.as_bytes());
            put(100, b"0000755\x000001750\x000001750\0");
            put(124, format!("{:011o}\x0000000000000\0        ", content.len()).as_bytes());
            put(156, &[*kind]);
            put(157, target.as_bytes());
            put(257, b"ustar\x0000");
            let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
            block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            tar.extend(block);
            tar.extend(content);
            tar.resize(tar.len().next_multiple_of(512), 0);
        }
        tar.resize(tar.len() + 1024, 0);
        let mut gzip = Command::new("gzip").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        gzip.stdin.take().unwrap().write_all(&tar).unwrap();
        gzip.wait_with_output().unwrap().stdout
    }

    /// The program of Piper, but with this content and from this computer
    fn program(folder: &Folder, content: &[u8]) -> (Server, Part) {
        let server = Server::start(vec![("piper.tar.gz", content.to_vec())]);
        let part = Part { path: folder.0.join("piper"), is_archive: true, ..part(folder) };
        let part = server.serve(part, "piper.tar.gz", content);
        (server, part)
    }

    #[test]
    fn a_folder_of_someone_else_stays_as_it_is() {
        type Put = fn(&Path);
        let foreign: [(&str, Put); 4] = [
            ("folder", |path| {
                fs::create_dir(path).unwrap();
                fs::write(path.join("mice.conf"), "mine").unwrap();
            }),
            ("file", |path| fs::write(path, "mine").unwrap()),
            // Not even if stoop owns where it points
            ("link", |path| {
                let other = path.with_file_name("other");
                fs::create_dir(&other).unwrap();
                fs::write(other.join(MARKER), "").unwrap();
                std::os::unix::fs::symlink(&other, path).unwrap();
            }),
            ("marker that is a link", |path| {
                fs::create_dir(path).unwrap();
                std::os::unix::fs::symlink("/dev/null", path.join(MARKER)).unwrap();
            }),
        ];
        for (name, put) in foreign {
            let folder = Folder::create();
            let (server, part) = program(&folder, &archive("true"));
            put(&part.path);
            // The name that earlier versions unpacked into may also belong to someone else.
            fs::create_dir(folder.0.join("piper.new")).unwrap();
            fs::write(folder.0.join("piper.new/notes"), "also mine").unwrap();
            let before = all_in(&folder.0);
            let problem = part.download_while(|_| true).unwrap_err();
            assert!(problem.contains("is in the way. stoop did not create it"), "{name}: {problem}");
            assert_eq!(all_in(&folder.0), before, "{name}");
            // And nobody downloads 26 MB to find out.
            assert!(server.asked().is_empty(), "{name}");
        }
    }

    #[test]
    fn what_appears_during_the_download_also_stays() {
        let folder = Folder::create();
        let (_server, part) = program(&folder, &archive("true"));
        let mine = part.path.join("mice.conf");
        let put = |_| {
            let _ = fs::create_dir(&part.path);
            fs::write(&mine, "mine").unwrap();
            true
        };
        assert!(part.download_while(put).unwrap_err().contains("is in the way"));
        assert_eq!(fs::read_to_string(&mine).unwrap(), "mine");
        // Of the attempt, only the finished download is left.
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 2);
    }

    #[test]
    fn an_archive_cannot_write_outside_of_its_folder() {
        let folder = (b'5', "piper/", "");
        let cases = [
            vec![folder, (b'0', "piper/../../evil", "")],
            vec![folder, (b'0', "../evil", "")],
            vec![folder, (b'0', "/tmp/stoop-evil", "")],
            vec![folder, (b'0', "evil", "")],
            vec![folder, (b'0', "piperevil/file", "")],
            vec![folder, (b'2', "piper/lib.so", "../../evil")],
            vec![folder, (b'2', "piper/lib.so", "/etc/passwd")],
            // Harmless one by one, but the second one goes through the first one.
            vec![folder, (b'2', "piper/a", "."), (b'2', "piper/b", "a/../..")],
            vec![folder, (b'1', "piper/lib.so", "../evil")],
            vec![folder, (b'1', "piper/lib.so", "/etc/passwd")],
            vec![folder, (b'6', "piper/pipe", "")],
            vec![(b'2', "piper", "elsewhere")],
            vec![(b'0', "piper", "")],
            vec![],
        ];
        for entries in cases {
            let above = Folder::create();
            let folder = Folder(above.0.join("models"));
            fs::create_dir(&folder.0).unwrap();
            fs::write(above.0.join("evil"), "mine").unwrap();
            let (_server, part) = program(&folder, &crafted(&entries));
            let problem = part.download_while(|_| true).unwrap_err();
            let is_empty = entries.is_empty();
            assert!(is_empty || problem.contains("the archive wants to write outside of its folder"), "{entries:?}: {problem}");
            // Neither the folder nor anything of the attempt, and nothing above it
            let names = |folder: &Path| fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name()).collect::<Vec<_>>();
            assert_eq!(names(&folder.0), ["piper.part"], "{entries:?}");
            assert!(names(&above.0).len() == 2 && fs::read_to_string(above.0.join("evil")).unwrap() == "mine", "{entries:?}");
        }
        assert!(!Path::new("/tmp/stoop-evil").exists());
        // A quote in a name does not hide what comes after it.
        for (line, is_fine) in [
            (r#"-rw-r--r-- 0/0 1 2023-11-14 20:09 "piper/a \" -> \"b""#, true),
            (r#"lrwxrwxrwx 0/0 0 2023-11-14 20:09 "piper/a\\" -> "../b""#, false),
            (r#"lrwxrwxrwx 0/0 0 2023-11-14 20:09 "piper/a\" -> \"b" -> "/b""#, false),
            (r#"lrwxrwxrwx 0/0 0 2023-11-14 20:09 "piper/a" -> "a.1""#, true),
            (r#"hrw-r--r-- 0/0 0 2023-11-14 20:09 "piper/a" link to "piper/b""#, true),
            (r#"hrw-r--r-- 0/0 0 2023-11-14 20:09 "piper/a" link to "b""#, false),
            ("", false),
        ] {
            assert_eq!(is_harmless(line, OsStr::new("piper")), is_fine, "{line}");
        }
    }

    #[test]
    fn an_own_folder_is_replaced_as_a_whole() {
        let folder = Folder::create();
        let (_server, part) = program(&folder, &archive("echo old"));
        assert_eq!(part.download_while(|_| true), Ok(()));
        assert!(is_own(&part.path));
        fs::write(part.path.join("left-over"), "old").unwrap();
        // As if the program had been lost
        fs::remove_file(part.path.join("piper")).unwrap();
        let (_server, new) = program(&folder, &archive("echo new"));
        assert_eq!(new.download_while(|_| true), Ok(()));
        assert!(fs::read_to_string(part.path.join("piper")).unwrap().contains("echo new"));
        assert!(is_own(&part.path) && !part.path.join("left-over").exists());
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
        // An update that fails leaves the old one alone.
        let before = all_in(&folder.0);
        let (_server, broken) = program(&folder, b"no archive");
        assert!(broken.download_while(|_| true).is_err());
        fs::remove_file(folder.0.join("piper.part")).unwrap();
        assert_eq!(all_in(&folder.0), before);
    }

    #[test]
    fn without_a_swap_the_old_folder_comes_back_after_a_failure() {
        let folder = Folder::create();
        let (to, staging) = (folder.0.join("piper"), folder.0.join("staging"));
        let new = staging.join("piper");
        for (path, content) in [(&to, "old"), (&new, "new")] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("version"), content).unwrap();
        }
        assert!(replace_in_two_steps(&staging.join("gone"), &to).is_err());
        assert_eq!(fs::read_to_string(to.join("version")).unwrap(), "old");
        replace_in_two_steps(&new, &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("version")).unwrap(), "new");
        assert_eq!(fs::read_to_string(staging.join("old/version")).unwrap(), "old");
    }

    #[test]
    fn nobody_can_look_into_an_unfinished_folder() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::create();
        let (one, other) = (Staging::beside(&folder.0.join("piper")).unwrap(), Staging::beside(&folder.0.join("piper")).unwrap());
        assert_ne!(one.0, other.0);
        assert_eq!(fs::metadata(&one.0).unwrap().permissions().mode() & 0o777, 0o700);
        drop((one, other));
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    }

    #[test]
    fn a_link_with_the_name_of_the_download_is_not_followed() {
        type Put = fn(&Path, &Path);
        let puts: [(&str, Put); 4] = [
            ("link", |mine, name| std::os::unix::fs::symlink(mine, name).unwrap()),
            // Whoever follows this one creates a file.
            ("link to nothing", |mine, name| std::os::unix::fs::symlink(mine.with_file_name("nothing"), name).unwrap()),
            ("second name", |mine, name| fs::hard_link(mine, name).unwrap()),
            ("pipe", |_, name| assert!(Command::new("mkfifo").arg(name).status().unwrap().success())),
        ];
        let content = vec![7; 300_000];
        for (name, put) in puts {
            let folder = Folder::create();
            let server = Server::start(vec![("voice.onnx", content.clone())]);
            let part = server.serve(part(&folder), "voice.onnx", &content);
            let (mine, unfinished) = (folder.0.join("diary"), part.path.with_extension("part"));
            fs::write(&mine, "mine").unwrap();
            fs::create_dir(folder.0.join("models")).unwrap();
            put(&mine, &unfinished);
            let problem = part.download_while(|_| true).unwrap_err();
            assert!(problem.contains("is in the way"), "{name}: {problem}");
            assert!(fs::read_to_string(&mine).unwrap() == "mine" && !folder.0.join("nothing").exists(), "{name}");
            assert!(!part.path.exists() && fs::symlink_metadata(&unfinished).is_ok() && server.asked().is_empty(), "{name}");
        }
        // The same goes for the final name.
        let folder = Folder::create();
        let server = Server::start(vec![("voice.onnx", content.clone())]);
        let part = server.serve(part(&folder), "voice.onnx", &content);
        fs::create_dir(folder.0.join("models")).unwrap();
        std::os::unix::fs::symlink(folder.0.join("nothing"), &part.path).unwrap();
        assert!(part.download_while(|_| true).unwrap_err().contains("is in the way"));
        assert!(fs::symlink_metadata(&part.path).unwrap().is_symlink() && !folder.0.join("nothing").exists());
    }

    #[test]
    fn overwriting_an_already_hashed_chunk_invalidates_the_download() {
        let folder = Folder::create();
        let data = vec![3; CHUNK * 2];
        let server = Server::start(vec![("model", data.clone())]);
        let part = server.serve(part(&folder), "model", &data);
        let unfinished = part.path.with_extension("part");
        let result = part.download_while(|done| {
            if done > 0 {
                // Use the same inode and size. Let even a coarse filesystem clock advance.
                thread::sleep(Duration::from_millis(20));
                OpenOptions::new().write(true).open(&unfinished).unwrap().write_all(b"!").unwrap();
            }
            true
        });
        assert!(result.unwrap_err().contains("damaged"));
        assert!(!part.path.exists() && !unfinished.exists());
    }

    #[test]
    fn what_was_not_checked_is_not_published() {
        let (folder, content) = (Folder::create(), vec![7; 300_000]);
        let server = Server::start(vec![("voice.onnx", content.clone())]);
        let part = server.serve(part(&folder), "voice.onnx", &content);
        let unfinished = part.path.with_extension("part");
        // Another file takes the name while the right one is still being written.
        let swap = |_| {
            let _ = fs::remove_file(&unfinished);
            fs::write(&unfinished, "something else").unwrap();
            true
        };
        assert!(part.download_while(swap).unwrap_err().contains("took the place"));
        assert!(!part.path.exists() && fs::read_to_string(&unfinished).unwrap() == "something else");
    }

    #[test]
    fn two_downloads_never_write_into_the_same_file() {
        let (folder, content) = (Folder::create(), (0..3_000_000_u32).map(|n| n as u8).collect::<Vec<u8>>());
        let server = Server::start(vec![("voice.onnx", content.clone())]);
        let part = server.serve(part(&folder), "voice.onnx", &content);
        server.is_slow.store(true, Ordering::Relaxed);
        let start = |go_on: &Arc<AtomicBool>| {
            let (part, go_on) = (part.clone(), go_on.clone());
            thread::spawn(move || part.download(&go_on, |_| {}))
        };
        let (first, second) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(true)));
        let old = start(&first);
        let len = || fs::metadata(part.path.with_extension("part")).map_or(0, |meta| meta.len());
        while len() < 1_500_000 {
            thread::sleep(Duration::from_millis(5));
        }
        let new = start(&second);
        thread::sleep(Duration::from_millis(100));
        // The second one waits, and does not even ask the server yet.
        assert_eq!((server.asked().len(), len()), (1, 1_500_000));
        first.store(false, Ordering::Relaxed);
        assert_eq!(old.join().unwrap(), Err("The download is paused".into()));
        server.is_slow.store(false, Ordering::Relaxed);
        assert_eq!(new.join().unwrap(), Ok(()));
        assert_eq!(server.asked(), [("voice.onnx".into(), 1_500_000)]);
        assert!(fs::read(&part.path).unwrap() == content);
    }

    #[test]
    fn a_stopped_download_does_not_wait_for_the_server() {
        // One says nothing at all, the other one stops in the middle of the file.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let content = vec![7; 300_000];
        let server = Server::start(vec![("voice.onnx", content.clone())]);
        server.is_slow.store(true, Ordering::Relaxed);
        for is_silent in [true, false] {
            let folder = Folder::create();
            let mut part = server.serve(part(&folder), "voice.onnx", &content);
            if is_silent {
                part.url = format!("http://{}/voice.onnx", silent.local_addr().unwrap());
            }
            let go_on = Arc::new(AtomicBool::new(true));
            let (stop, path) = (go_on.clone(), part.path.clone());
            let download = thread::spawn(move || part.download(&go_on, |_| {}));
            thread::sleep(Duration::from_millis(200));
            assert!(!download.is_finished());
            let start = Instant::now();
            stop.store(false, Ordering::Relaxed);
            assert_eq!(download.join().unwrap(), Err("The download is paused".into()));
            assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
            assert!(!path.exists());
        }
        server.is_slow.store(false, Ordering::Relaxed);
    }

    #[test]
    fn a_stop_after_the_last_byte_still_counts() {
        // The file is complete, and the stop comes with the answer that says so.
        let content = archive("true");
        for is_archive in [false, true] {
            let folder = Folder::create();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/file", listener.local_addr().unwrap());
            let part = Part { url, sha256: sha256(&content), path: folder.0.join("piper"), is_archive, ..part(&folder) };
            let unfinished = part.path.with_extension("part");
            fs::write(&unfinished, &content).unwrap();
            let go_on = Arc::new(AtomicBool::new(true));
            let stop = go_on.clone();
            thread::spawn(move || {
                let mut stream = listener.accept().unwrap().0;
                let _ = BufReader::new(stream.try_clone().unwrap()).lines().find(|line| line.as_ref().is_ok_and(String::is_empty));
                stop.store(false, Ordering::Relaxed);
                stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n").unwrap();
            });
            assert_eq!(part.download(&go_on, |_| {}), Err("The download is paused".into()));
            assert!(!part.path.exists() && fs::read_dir(&folder.0).unwrap().count() == 1);
            // Also in every step after that
            let mut file = File::open(&unfinished).unwrap();
            assert!(super::sha256(&mut file, &go_on).is_err());
            assert!(unpack(&file, &part.path, &go_on, || Ok(())).is_err() && !part.path.exists());
            assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
        }
        // Nothing was wrong with it.
        let folder = Folder::create();
        let path = folder.0.join("archive");
        fs::write(&path, &content).unwrap();
        let go_on = AtomicBool::new(true);
        // The stop arrives when everything is unpacked, right before the folder gets its name.
        let last_moment = || {
            go_on.store(false, Ordering::Relaxed);
            Ok(())
        };
        assert!(unpack(&File::open(&path).unwrap(), &folder.0.join("piper"), &go_on, last_moment).is_err());
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
        go_on.store(true, Ordering::Relaxed);
        unpack(&File::open(&path).unwrap(), &folder.0.join("piper"), &go_on, || Ok(())).unwrap();
        assert!(is_own(&folder.0.join("piper")));
    }

    #[test]
    fn a_program_that_hangs_ends_with_the_download() {
        let folder = Folder::create();
        let go_on = Arc::new(AtomicBool::new(true));
        let stop = go_on.clone();
        let pid = folder.0.join("pid");
        let written = pid.clone();
        thread::spawn(move || {
            while fs::read_to_string(&written).unwrap_or_default().is_empty() {
                thread::sleep(Duration::from_millis(5));
            }
            stop.store(false, Ordering::Relaxed);
        });
        let start = Instant::now();
        assert!(run(Command::new("sh").args(["-c", "echo $$ > \"$0\"; exec sleep 60"]).arg(&pid), &go_on).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(!Path::new(&format!("/proc/{}", fs::read_to_string(&pid).unwrap().trim())).exists());
        // A list that is too long is not cut off without a word.
        go_on.store(true, Ordering::Relaxed);
        assert!(run(Command::new("sh").args(["-c", "yes | head -c 2000000"]), &go_on).unwrap_err().to_string().contains("too much"));
    }

    /// The real archive, if it is already on this computer: STOOP_PIPER_ARCHIVE=piper.tar.gz cargo test -- --ignored
    #[test]
    #[ignore = "needs the archive of Piper in STOOP_PIPER_ARCHIVE"]
    fn the_real_archive_is_harmless() {
        let folder = Folder::create();
        let to = folder.0.join("piper");
        let archive = File::open(env::var_os("STOOP_PIPER_ARCHIVE").unwrap()).unwrap();
        unpack(&archive, &to, &AtomicBool::new(true), || Ok(())).unwrap();
        assert!(is_own(&to) && to.join("libonnxruntime.so").exists());
        assert!(Command::new(to.join("piper")).arg("--help").output().unwrap().status.success());
    }

    /// STOOP_MODELS=$(mktemp -d) cargo test -p stoop-ui -- --ignored
    #[test]
    #[ignore = "downloads 1 MB and needs STOOP_MODELS"]
    fn downloads_resumes_and_checks() {
        assert!(env::var_os("STOOP_MODELS").is_some() && !VAD.exists());
        let part = VAD.path().with_extension("part");
        assert_eq!(VAD.part().download_while(|done| done == 0), Err("The download is paused".into()));
        let paused = fs::metadata(&part).unwrap().len();
        let mut first = None;
        VAD.part().download_while(|done| *first.get_or_insert(done) == paused).unwrap();
        assert!(0 < paused && paused < VAD.bytes && VAD.exists() && !part.exists());
        // A damaged file never gets its name.
        fs::remove_file(VAD.path()).unwrap();
        fs::write(&part, vec![0; VAD.bytes as usize]).unwrap();
        assert!(VAD.part().download_while(|_| true).unwrap_err().contains("damaged"));
        assert!(!VAD.exists() && !part.exists());
    }
}
