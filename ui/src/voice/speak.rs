//! Reads results aloud, locally: with a natural voice from Piper, or through the speech output of the system
//! (`spd-say`) if that is what you chose or Piper cannot.
//!
//! Every process here belongs to one text and ends with it.

use std::{
    env, io,
    os::{fd::OwnedFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    pin::pin,
    process::Stdio,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    join,
    process::{Child, Command},
    select,
    sync::{
        mpsc::{Receiver, Sender, channel},
        watch,
    },
    time::timeout,
};

use super::piper::{Piper, Voice};
use crate::settings::{Engine, Language, Settings};

/// Nobody likes to listen to longer texts to the end.
const LONGEST: usize = 400;
/// As much sound as fits into a pipe. At 16 kHz that is two seconds.
const CHUNK: usize = 1 << 16;
/// So many chunks wait for the player. After that, Piper waits too.
const WAITING: usize = 4;
/// About six minutes of sound. Even [`LONGEST`] digits are over before that, so whoever writes more is broken.
const MOST: usize = 1 << 24;
/// This much is kept of what Piper says about itself. The reason for a failure is at the end.
const LOG: usize = 1 << 13;
/// A player that takes none of it for this long has no sound output.
const STUCK: Duration = Duration::from_secs(10);
/// How long a `spd-say --cancel` may take, and a killed process to end.
const SOON: Duration = Duration::from_secs(2);

/// An executable from the PATH
pub fn program(name: &str) -> Option<PathBuf> {
    let is_program = |path: &PathBuf| path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    env::split_paths(&env::var_os("PATH")?).map(|folder| folder.join(name)).find(is_program)
}

/// Without sound output, `spd-say` waits forever, and for that long hands-free only listened for "stop".
fn limit(text: &str) -> Duration {
    Duration::from_millis(5000 + 100 * text.chars().count() as u64)
}

/// How one text is read
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub language: Language,
    /// Without one, the system speaks.
    pub voice: Option<&'static Voice>,
}

/// The programs that can speak on this computer
#[derive(Clone, Debug)]
pub struct Speaker {
    pub piper: Piper,
    /// `spd-say`
    system: Option<PathBuf>,
    /// In the order in which they are tried
    players: Vec<PathBuf>,
    cancels: Cancels,
}

impl Speaker {
    /// Everything on this computer. This may take seconds, see [`super::piper::in_path`].
    pub fn find() -> Self {
        let mut new = Self::known();
        if !cfg!(test) && !new.piper.has_own() {
            new.piper.find_own();
        }
        new
    }

    /// Everything that can be found without starting a program. Tests find nothing: they must neither make a sound nor see
    /// the voices of whoever runs them.
    pub fn known() -> Self {
        #[cfg(test)]
        return Self::with(Piper::below(Path::new("/dev/null/stoop"), None), None, Vec::new());
        #[cfg(not(test))]
        {
            let player = env::var_os("STOOP_AUDIO_PLAYER").filter(|path| !path.is_empty()).map(PathBuf::from);
            let players = player.map_or_else(|| ["pw-play", "paplay", "aplay"].into_iter().filter_map(program).collect(), |one| vec![one]);
            Self { piper: Piper::known(), system: program("spd-say"), players, cancels: Cancels::default() }
        }
    }

    #[cfg(test)]
    pub fn with(piper: Piper, system: Option<PathBuf>, players: Vec<PathBuf>) -> Self {
        Self { piper, system, players, cancels: Cancels::default() }
    }

    pub fn has_system(&self) -> bool {
        self.system.is_some()
    }

    /// Whether this voice can be heard.
    pub fn is_ready(&self, voice: &Voice) -> bool {
        !self.players.is_empty() && self.piper.is_ready(voice)
    }

    /// Whether anything here can read a result.
    pub fn can_speak(&self, settings: &Settings) -> bool {
        self.has_system() || [Language::De, Language::En].iter().any(|language| self.is_ready(settings.voice(*language)))
    }

    /// Picks language and voice. The system takes over for a voice that is not there, and the other way round.
    pub fn plan(&self, settings: &Settings, text: &str) -> Plan {
        let language = settings.spoken(text);
        let is_wanted = settings.speech_engine == Engine::Piper || !self.has_system();
        Plan { language, voice: Some(settings.voice(language)).filter(|voice| is_wanted && self.is_ready(voice)) }
    }

    /// Returns when the text has been spoken or cancelled with [`Speech::hush`], and then says what went wrong. After a
    /// problem with Piper, the system has read the text instead.
    pub async fn say(self, speech: Speech, text: String, plan: Plan) -> Option<String> {
        // Piper would make a separate text out of every line.
        let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(LONGEST).collect();
        if text.is_empty() {
            return None;
        }
        let problem = match plan.voice {
            Some(voice) => match self.say_with_piper(&speech, &text, voice).await {
                Ok(()) => return None,
                Err(why) => Some(why),
            },
            None => None,
        };
        let system = self.say_with_system(&speech, &text, plan.language).await;
        // Whoever wanted silence does not want to hear why there is some.
        if speech.is_over() {
            return None;
        }
        let problem = match (problem, system) {
            (Some(why), Ok(())) => Some(format!("The system voice took over. {why}.")),
            (Some(why), Err(_)) | (None, Err(why)) => Some(format!("{why}.")),
            (None, Ok(())) => None,
        };
        problem.inspect(|problem| eprintln!("Speech output: {problem}"))
    }

    async fn say_with_system(&self, speech: &Speech, text: &str, language: Language) -> Result<(), String> {
        let program = self.system.as_ref().ok_or("There is no speech output, spd-say is missing")?;
        // Otherwise the end of the previous text would also be the end of this one.
        self.cancels.arrived().await;
        let mut command = Command::new(program);
        command.args(["--wait", "--language", language.code().unwrap_or("en"), "--", text]).stdin(Stdio::null());
        let mut child = speech.start(&mut command, Some((program, &self.cancels))).map_err(|e| format!("spd-say does not start: {e}"))?;
        match timeout(limit(text), child.wait()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(format!("spd-say failed with {status}")),
            Ok(Err(e)) => Err(format!("spd-say: {e}")),
            Err(_) => {
                speech.state().silence();
                let _ = timeout(SOON, child.wait()).await;
                Err("The speech output of the system does not answer".into())
            }
        }
    }

    /// The first words are heard while Piper still computes the rest.
    async fn say_with_piper(&self, speech: &Speech, text: &str, voice: &Voice) -> Result<(), String> {
        let (mut command, rate) = self.piper.command(voice).ok_or("Piper is not installed")?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let piper = speech.start(&mut command, None).map_err(|e| format!("Piper does not start: {e}"))?;
        let (sender, sound) = channel(WAITING);
        let (mut computed, mut played) = (pin!(compute(piper, text, sender, limit(text))), pin!(self.play(speech, rate, sound)));
        // Without Piper, there is no reason to play the rest: the system reads the whole text. Without a player, Piper may
        // still say what was wrong. Whoever is not done yet ends with this function.
        select! {
            result = &mut computed => {
                result?;
                played.await
            }
            result = &mut played => computed.await.and(result),
        }
    }

    /// If a player fails, for example because PipeWire does not run, the next one starts from the beginning.
    async fn play(&self, speech: &Speech, rate: u32, mut sound: Receiver<Vec<u8>>) -> Result<(), String> {
        let mut heard = sound.recv().await.ok_or("Piper made no sound")?;
        for player in &self.players {
            let Ok(mut child) = speech.start(player_command(player, rate).stdin(Stdio::piped()), None) else { continue };
            let Some(mut stdin) = child.stdin.take() else { continue };
            let mut sent = 0;
            loop {
                if sent == heard.len() {
                    let Some(more) = sound.recv().await else { break };
                    heard.extend(more);
                }
                let next = heard.len().min(sent + CHUNK);
                match timeout(STUCK, stdin.write_all(&heard[sent..next])).await {
                    Ok(Ok(())) => sent = next,
                    // It has ended, and its status says why.
                    Ok(Err(_)) => break,
                    Err(_) => return Err("There is no sound output".into()),
                }
            }
            drop(stdin);
            match timeout(STUCK, child.wait()).await {
                Ok(Ok(status)) if status.success() => return Ok(()),
                Ok(_) => {}
                Err(_) => return Err("There is no sound output".into()),
            }
        }
        Err("No program could play the sound".into())
    }
}

/// Passes on what Piper makes of the text, until it has ended. The time in which it has to wait for the player does not
/// count.
async fn compute(mut piper: Child, text: &str, sound: Sender<Vec<u8>>, mut patience: Duration) -> Result<(), String> {
    const SLOW: &str = "Piper takes too long";
    const ENDLESS: &str = "Piper does not come to an end";
    let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) = (piper.stdin.take(), piper.stdout.take(), piper.stderr.take()) else {
        return Err("Piper does not start".into());
    };
    let give = async move {
        // If it does not read, its status says why.
        let _ = stdin.write_all(format!("{text}\n").as_bytes()).await;
    };
    let listen = async move {
        let (mut log, mut chunk, mut all) = (Vec::new(), vec![0; LOG], 0);
        while let Ok(count @ 1..) = stderr.read(&mut chunk).await {
            all += count;
            if all > MOST {
                return Err(ENDLESS);
            }
            log.extend_from_slice(&chunk[..count]);
            log.drain(..log.len().saturating_sub(LOG));
        }
        Ok(log)
    };
    let mut talk = pin!(async { join!(give, listen).1 });
    let (mut said, mut chunk, mut all) = (None, vec![0; CHUNK], 0);
    loop {
        let start = Instant::now();
        let count = select! {
            count = timeout(patience, stdout.read(&mut chunk)) => count.map_err(|_| SLOW)?.unwrap_or(0),
            log = &mut talk, if said.is_none() => {
                said = Some(log?);
                patience = patience.saturating_sub(start.elapsed());
                continue;
            }
        };
        patience = patience.saturating_sub(start.elapsed());
        all += count;
        if count == 0 {
            break;
        }
        if all > MOST {
            return Err(ENDLESS.into());
        }
        // Even if nobody plays it anymore, Piper gets to its end and can say what was wrong.
        let _ = sound.send(chunk[..count].to_vec()).await;
    }
    drop(sound);
    let end = async {
        let log = if let Some(log) = said { log } else { talk.await? };
        Ok::<_, String>((log, piper.wait().await.map_err(|e| format!("Piper failed: {e}"))?))
    };
    let (log, status) = timeout(patience, end).await.map_err(|_| SLOW)??;
    if status.success() {
        return Ok(());
    }
    let log = String::from_utf8_lossy(&log);
    let why = log.lines().rfind(|line| !line.trim().is_empty()).map_or(status.to_string(), |line| line.trim().into());
    Err(format!("Piper failed: {why}"))
}

/// Plays raw sound from stdin. An unknown player gets what `pw-play` gets.
fn player_command(player: &Path, rate: u32) -> Command {
    let mut command = Command::new(player);
    let rate = rate.to_string();
    match player.file_name().and_then(|name| name.to_str()) {
        Some("paplay") => command.args(["--raw", "--format=s16le", "--channels=1"]).arg(format!("--rate={rate}")),
        Some("aplay") => command.args(["-q", "-t", "raw", "-f", "S16_LE", "-c", "1", "-r", &rate, "-"]),
        _ => command.args(["--raw", "--format", "s16", "--channels", "1", "--rate", &rate, "-"]),
    };
    command.stdout(Stdio::null()).stderr(Stdio::null());
    command
}

/// How many `spd-say --cancel` are on their way. Each of them ends whatever the system is saying when it arrives, so
/// nothing new begins until then.
#[derive(Clone, Debug, Default)]
struct Cancels(Arc<watch::Sender<usize>>);

/// One of them, until its process is gone
struct OnItsWay(Cancels);

impl Drop for OnItsWay {
    fn drop(&mut self) {
        self.0.0.send_modify(|count| *count -= 1);
    }
}

impl Cancels {
    /// Does not wait. A thread sees to it that the process ends and leaves no zombie behind.
    fn send(&self, program: &Path) {
        let Ok(mut child) = std::process::Command::new(program).arg("--cancel").stdin(Stdio::null()).spawn() else { return };
        self.0.send_modify(|count| *count += 1);
        let on_its_way = OnItsWay(self.clone());
        let watch = move || {
            let _on_its_way = on_its_way;
            let start = Instant::now();
            while start.elapsed() < SOON && matches!(child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(5));
            }
            let _ = child.kill();
            let _ = child.wait();
        };
        let _ = thread::Builder::new().spawn(watch);
    }

    /// Takes a little more than [`SOON`] at most.
    async fn arrived(&self) {
        let _ = self.0.subscribe().wait_for(|count| *count == 0).await;
    }
}

/// The handle to silence one text, from any thread and without waiting.
#[derive(Clone, Debug, Default)]
pub struct Speech(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    is_over: bool,
    /// A process ID could already belong to someone else, these cannot.
    processes: Vec<OwnedFd>,
    /// `spd-say` only passes the text on, so ending it is not enough.
    system: Option<(PathBuf, Cancels)>,
}

impl State {
    fn silence(&mut self) {
        for process in self.processes.drain(..) {
            // One that has already ended does not mind.
            let _ = pidfd_send_signal(process, Signal::KILL);
        }
        if let Some((program, cancels)) = self.system.take() {
            cancels.send(&program);
        }
    }
}

impl Speech {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nothing starts anymore after [`Speech::hush`], and nothing slips through in between.
    fn start(&self, command: &mut Command, system: Option<(&PathBuf, &Cancels)>) -> io::Result<Child> {
        let mut state = self.state();
        if state.is_over {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let child = command.kill_on_drop(true).spawn()?;
        if let Some(pid) = child.id().and_then(|id| Pid::from_raw(id.cast_signed())) {
            state.processes.push(pidfd_open(pid, PidfdFlags::empty())?);
        }
        state.system = system.map(|(program, cancels)| (program.clone(), cancels.clone()));
        Ok(child)
    }

    fn is_over(&self) -> bool {
        self.state().is_over
    }

    /// Silence at once, and for good.
    pub fn hush(&self) {
        let mut state = self.state();
        state.is_over = true;
        state.silence();
    }
}

#[cfg(test)]
pub mod tests {
    use std::{fs, io::Write, time::Instant};

    use super::*;
    use crate::{env::tests::Folder, voice::piper::VOICES};

    /// A program that is a shell script. Another process writes it: as long as a file is open for writing somewhere, it
    /// does not start, and other tests start programs at the same time, which inherit open files for a moment.
    pub fn mock(folder: &Path, name: &str, script: &str) -> PathBuf {
        let path = folder.join(name);
        let mut shell = std::process::Command::new("sh");
        let mut shell = shell.args(["-c", "cat > \"$0\" && chmod 755 \"$0\""]).arg(&path).stdin(Stdio::piped()).spawn().unwrap();
        write!(shell.stdin.take().unwrap(), "#!/bin/sh\n{script}\n").unwrap();
        assert!(shell.wait().unwrap().success());
        path
    }

    /// Says what it was asked to do and makes this sound.
    pub const PIPER: &str = "printf '%s\\n' \"$*\" > \"$0.args\"; cat > \"$0.text\"; printf 'some sound'";
    pub const PLAYER: &str = "printf '%s\\n' \"$*\" > \"$0.args\"; cat > \"$0.sound\"";
    pub const SYSTEM: &str = "printf '%s\\n' \"$*\" >> \"$0.args\"";
    /// Begins and does not end by itself.
    pub const ENDLESS: &str = "printf 'some sound'; echo $$ > \"$0.new\"; mv \"$0.new\" \"$0.pid\"; exec sleep 60";

    /// A folder with programs that make no sound, and with all voices
    pub struct Stage {
        pub speaker: Speaker,
        pub folder: Folder,
    }

    impl Stage {
        pub fn new(piper: &str, player: &str) -> Self {
            let folder = Folder::create();
            let own = Some(mock(&folder.0, "own-piper", piper));
            let (system, player) = (mock(&folder.0, "spd-say", SYSTEM), mock(&folder.0, "pw-play", player));
            fs::create_dir(folder.0.join("models")).unwrap();
            for voice in &VOICES {
                fs::write(folder.0.join(format!("models/{}.onnx", voice.id)), "").unwrap();
                fs::write(folder.0.join(format!("models/{}.onnx.json", voice.id)), r#"{"audio":{"sample_rate":16000}}"#).unwrap();
            }
            Self { speaker: Speaker::with(Piper::below(&folder.0, own), Some(system), vec![player]), folder }
        }

        pub fn read(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.folder.0.join(name)).ok()
        }

        pub async fn started(&self, name: &str) -> u32 {
            for _ in 0..1000 {
                if let Some(id) = self.read(&format!("{name}.pid")) {
                    return id.trim().parse().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("{name} did not start");
        }

        async fn say(&self, text: &str, settings: &Settings) -> Option<String> {
            self.speaker.clone().say(Speech::default(), text.into(), self.speaker.plan(settings, text)).await
        }
    }

    /// Whether this process ends within a second. A dead one nobody asked about yet counts as ended.
    pub async fn ends(id: u32) -> bool {
        for _ in 0..200 {
            let state = fs::read_to_string(format!("/proc/{id}/stat")).ok();
            if state.is_none_or(|state| state.rsplit(')').next().unwrap().trim_start().starts_with(['Z', 'X'])) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        false
    }

    #[tokio::test]
    async fn piper_speaks_through_the_player() {
        let stage = Stage::new(PIPER, PLAYER);
        assert_eq!(stage.say("Der Rechner\n ist  offen.", &Settings::default()).await, None);
        let models = stage.folder.0.join("models");
        let model = models.join(VOICES[0].id).display().to_string();
        assert_eq!(stage.read("own-piper.args").unwrap(), format!("--model {model}.onnx --config {model}.onnx.json --output_raw\n"));
        // One line is one text for Piper.
        assert_eq!(stage.read("own-piper.text").unwrap(), "Der Rechner ist offen.\n");
        assert_eq!(stage.read("pw-play.sound").unwrap(), "some sound");
        assert_eq!(stage.read("pw-play.args").unwrap(), "--raw --format s16 --channels 1 --rate 16000 -\n");
        assert_eq!(stage.read("spd-say.args"), None);
        // Another language is another voice, and nobody listens to more than this.
        stage.say(&"word ".repeat(200), &Settings::default()).await;
        assert!(stage.read("own-piper.args").unwrap().contains("en_US-amy-medium.onnx "));
        assert_eq!(stage.read("own-piper.text").unwrap().trim_end().chars().count(), LONGEST - 1);
        // Without words there is nothing to start.
        fs::remove_file(stage.folder.0.join("own-piper.args")).unwrap();
        assert_eq!(stage.say(" \n ", &Settings::default()).await, None);
        assert_eq!((stage.read("own-piper.args"), stage.read("spd-say.args")), (None, None));
    }

    #[tokio::test]
    async fn silence_comes_at_once_and_stays() {
        // Whoever computes and whoever plays, both in the middle of it
        let stage = Stage::new(ENDLESS, ENDLESS);
        let speech = Speech::default();
        let plan = stage.speaker.plan(&Settings::default(), "Hello");
        let said = tokio::spawn(stage.speaker.clone().say(speech.clone(), "Hello".into(), plan));
        let processes = [stage.started("own-piper").await, stage.started("pw-play").await];
        let start = Instant::now();
        speech.hush();
        for process in processes {
            assert!(ends(process).await);
        }
        assert_eq!(said.await.unwrap(), None);
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
        // The system neither takes over nor hears about a text it never got.
        assert_eq!(stage.read("spd-say.args"), None);
        // Even what was just about to start does not anymore.
        let late = stage.speaker.clone().say(speech, "Hello".into(), plan);
        let _ = fs::remove_file(stage.folder.0.join("own-piper.pid"));
        assert_eq!((late.await, stage.read("own-piper.pid"), stage.read("spd-say.args")), (None, None, None));
    }

    #[tokio::test]
    async fn an_abandoned_text_leaves_no_process() {
        let stage = Stage::new(ENDLESS, ENDLESS);
        let plan = stage.speaker.plan(&Settings::default(), "Hello");
        let said = tokio::spawn(stage.speaker.clone().say(Speech::default(), "Hello".into(), plan));
        let processes = [stage.started("own-piper").await, stage.started("pw-play").await];
        said.abort();
        for process in processes {
            assert!(ends(process).await);
        }
    }

    #[tokio::test]
    async fn silence_also_reaches_the_speech_output_of_the_system() {
        let mut stage = Stage::new(PIPER, PLAYER);
        stage.speaker.system = Some(mock(&stage.folder.0, "spd-say", &format!("{SYSTEM}; [ \"$1\" = --cancel ] || {{ {ENDLESS}; }}")));
        let (speech, settings) = (Speech::default(), Settings { speech_engine: Engine::System, ..Settings::default() });
        let plan = stage.speaker.plan(&settings, "Das ist fertig");
        let said = tokio::spawn(stage.speaker.clone().say(speech.clone(), "Das ist fertig".into(), plan));
        let process = stage.started("spd-say").await;
        speech.hush();
        assert!(ends(process).await && said.await.unwrap().is_none());
        for _ in 0..200 {
            if stage.read("spd-say.args").unwrap().contains("--cancel") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(stage.read("spd-say.args").unwrap(), "--wait --language de -- Das ist fertig\n--cancel\n");
        assert_eq!(stage.read("own-piper.args"), None);
    }

    #[tokio::test]
    async fn the_system_takes_over_when_piper_cannot() {
        let text = "Der Rechner ist offen.";
        let spoken = Some(format!("--wait --language de -- {text}\n"));
        for (script, reason) in [
            ("cat > /dev/null; echo loading >&2; echo '  what():  no such voice' >&2; exit 134", Some("what():  no such voice")),
            ("exit 3", Some("exit status: 3")),
            ("cat > /dev/null", Some("no sound")),
            // It breaks in the middle.
            ("cat > /dev/null; printf 'some'; exit 1", Some("exit status: 1")),
        ] {
            let stage = Stage::new(script, PLAYER);
            let problem = stage.say(text, &Settings::default()).await;
            assert!(problem.as_ref().zip(reason).is_some_and(|(problem, reason)| problem.contains(reason)), "{problem:?}");
            assert_eq!(stage.read("spd-say.args"), spoken, "{script}");
        }
        // A voice that was never downloaded is no problem worth a word.
        let stage = Stage::new(PIPER, PLAYER);
        fs::remove_file(stage.folder.0.join("models/de_DE-kerstin-low.onnx")).unwrap();
        assert_eq!(stage.say(text, &Settings::default()).await, None);
        assert_eq!((stage.read("spd-say.args"), stage.read("own-piper.args")), (spoken.clone(), None));
        // Neither is a missing program.
        let mut stage = Stage::new(PIPER, PLAYER);
        stage.speaker.piper = Piper::below(&stage.folder.0, None);
        assert_eq!(stage.say(text, &Settings::default()).await, None);
        assert_eq!(stage.read("spd-say.args"), spoken);
        // Nobody is left to speak.
        let mut stage = Stage::new("exit 1", PLAYER);
        stage.speaker.system = None;
        assert!(stage.say(text, &Settings::default()).await.unwrap().starts_with("Piper failed"));
    }

    #[tokio::test]
    async fn a_piper_without_an_end_is_stopped_and_the_system_speaks() {
        for script in ["cat > /dev/null; exec cat /dev/zero", "cat > /dev/null; exec cat /dev/zero >&2"] {
            let stage = Stage::new(&format!("echo $$ > \"$0.pid\"; {script}"), PLAYER);
            let start = Instant::now();
            let problem = stage.say("Hello", &Settings::default()).await.unwrap();
            assert!(problem.contains("The system voice took over") && problem.contains("does not come to an end"), "{problem}");
            // Not only after the time for the whole text is up
            assert!(start.elapsed() < limit("Hello"), "{:?}", start.elapsed());
            assert_eq!(stage.read("spd-say.args").unwrap(), "--wait --language en -- Hello\n");
            assert!(is_gone(stage.started("own-piper").await).await);
            assert!(fs::metadata(stage.folder.0.join("pw-play.sound")).map_or(0, |meta| meta.len()) <= MOST as u64);
        }
        // Much, but not too much: the reason is at the end, and nobody keeps the rest.
        let stage = Stage::new("cat > /dev/null; head -c 3000000 /dev/zero >&2; printf '\\nno such voice\\n' >&2; exit 1", PLAYER);
        assert_eq!(stage.say("Hello", &Settings::default()).await.unwrap(), "The system voice took over. Piper failed: no such voice.");
    }

    #[tokio::test]
    async fn piper_waits_for_the_player() {
        // The player takes nothing, so what Piper makes has nowhere to go.
        let script = "cat > /dev/null; head -c 100000 /dev/zero; echo > \"$0.some\"; head -c 3000000 /dev/zero; echo > \"$0.all\"";
        let stage = Stage::new(script, ENDLESS);
        let (speech, plan) = (Speech::default(), stage.speaker.plan(&Settings::default(), "Hello"));
        let said = tokio::spawn(stage.speaker.clone().say(speech.clone(), "Hello".into(), plan));
        stage.started("pw-play").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(stage.read("own-piper.some").is_some() && stage.read("own-piper.all").is_none());
        speech.hush();
        assert_eq!(said.await.unwrap(), None);
    }

    #[tokio::test]
    async fn only_piper_itself_can_take_too_long() {
        let start = |script: &str| {
            let mut command = Command::new("sh");
            let command = command.args(["-c", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            (command.kill_on_drop(true).spawn().unwrap(), channel::<Vec<u8>>(1))
        };
        // The player needs longer than Piper may take.
        let (piper, (sender, mut sound)) = start("cat > /dev/null; head -c 1000000 /dev/zero");
        let play = async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let mut heard = 0;
            while let Some(chunk) = sound.recv().await {
                heard += chunk.len();
            }
            heard
        };
        assert_eq!(join!(compute(piper, "Hello", sender, Duration::from_secs(1)), play), (Ok(()), 1_000_000));
        // Silent from the beginning, with half of the sound, and after its end
        for script in ["exec sleep 60", "printf some; exec sleep 60", "exec 1>&-; exec sleep 60", "exec 1>&- 2>&-; exec sleep 60"] {
            let (piper, (sender, _sound)) = start(script);
            let result = compute(piper, "Hello", sender, Duration::from_millis(200)).await;
            assert_eq!(result, Err("Piper takes too long".into()), "{script}");
        }
    }

    /// Whether nothing is left of this process, not even a zombie.
    async fn is_gone(id: u32) -> bool {
        for _ in 0..400 {
            if !Path::new(&format!("/proc/{id}")).exists() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        false
    }

    #[tokio::test]
    async fn an_old_cancel_never_ends_the_next_text() {
        // Like the real one, it takes a moment. Every text that is not silenced goes on for a while.
        let script = "if [ \"$1\" = --cancel ]; then sleep 0.2; echo cancel >> \"$0.log\"; exit; fi
            echo \"$5\" >> \"$0.log\"; echo $$ > \"$0.new\"; mv \"$0.new\" \"$0.pid\"; [ \"$5\" = last ] || exec sleep 60";
        let mut stage = Stage::new(PIPER, PLAYER);
        stage.speaker.system = Some(mock(&stage.folder.0, "spd-say", script));
        let plan = Plan { language: Language::En, voice: None };
        let say = |text: &str| {
            let speech = Speech::default();
            (speech.clone(), tokio::spawn(stage.speaker.clone().say(speech, text.into(), plan)))
        };
        let mut processes = Vec::new();
        for text in ["one", "two", "three"] {
            let (speech, said) = say(text);
            processes.push(stage.started("spd-say").await);
            fs::remove_file(stage.folder.0.join("spd-say.pid")).unwrap();
            // The way the window does it
            speech.hush();
            said.abort();
        }
        // These two do not even get to their first word.
        for text in ["four", "five"] {
            let (speech, said) = say(text);
            tokio::task::yield_now().await;
            speech.hush();
            said.abort();
        }
        assert_eq!(say("last").1.await.unwrap(), None);
        assert_eq!(stage.read("spd-say.log").unwrap(), "one\ncancel\ntwo\ncancel\nthree\ncancel\nlast\n");
        for process in processes {
            assert!(is_gone(process).await);
        }
    }

    #[tokio::test]
    async fn a_cancel_that_hangs_is_ended() {
        let mut stage = Stage::new(PIPER, PLAYER);
        let script = format!("[ \"$1\" = --cancel ] || [ \"$5\" = first ] || {{ {SYSTEM}; exit; }}; {ENDLESS}");
        stage.speaker.system = Some(mock(&stage.folder.0, "spd-say", &script));
        let plan = Plan { language: Language::En, voice: None };
        let speech = Speech::default();
        let said = tokio::spawn(stage.speaker.clone().say(speech.clone(), "first".into(), plan));
        let first = stage.started("spd-say").await;
        fs::remove_file(stage.folder.0.join("spd-say.pid")).unwrap();
        let start = Instant::now();
        speech.hush();
        // Whoever wants silence does not wait for it.
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(said.await.unwrap(), None);
        let cancel = stage.started("spd-say").await;
        assert_eq!(stage.speaker.clone().say(Speech::default(), "second".into(), plan).await, None);
        assert!((SOON..SOON * 2).contains(&start.elapsed()), "{:?}", start.elapsed());
        assert_eq!(stage.read("spd-say.args").unwrap(), "--wait --language en -- second\n");
        assert!(is_gone(first).await && is_gone(cancel).await);
    }

    #[tokio::test]
    async fn the_next_player_begins_from_the_start() {
        // More than fits into a pipe, and the first player gives up in the middle of it.
        let mut stage = Stage::new("cat > /dev/null; seq 100000", PLAYER);
        let (gone, broken) = (stage.folder.0.join("gone"), mock(&stage.folder.0, "aplay", "head -c 70000 > /dev/null; exit 1"));
        stage.speaker.players.splice(0..0, [gone, broken]);
        assert_eq!(stage.say("Hello", &Settings::default()).await, None);
        assert_eq!(stage.read("pw-play.sound").unwrap(), (1..=100_000).map(|n| format!("{n}\n")).collect::<String>());
        // Without any player the system speaks.
        stage.speaker.players.pop();
        assert!(stage.say("Hello", &Settings::default()).await.unwrap().contains("No program could play"));
        assert_eq!(stage.read("spd-say.args").unwrap(), "--wait --language en -- Hello\n");
    }

    #[test]
    fn the_plan_follows_the_settings() {
        let stage = Stage::new(PIPER, PLAYER);
        let (german, english) = ("Der Rechner ist offen.", "The calculator is open.");
        let mut settings = Settings::default();
        let plan = |settings: &Settings, text| {
            let Plan { language, voice } = stage.speaker.plan(settings, text);
            (language, voice.map(|voice| voice.name))
        };
        assert_eq!(plan(&settings, german), (Language::De, Some("Kerstin")));
        assert_eq!(plan(&settings, english), (Language::En, Some("Amy")));
        settings.choose(&VOICES[1]);
        settings.choose(&VOICES[5]);
        assert_eq!(plan(&settings, german), (Language::De, Some("Ramona")));
        assert_eq!(plan(&settings, english), (Language::En, Some("Alba")));
        settings.speech_language = Language::De;
        assert_eq!(plan(&settings, english), (Language::De, Some("Ramona")));
        settings.speech_engine = Engine::System;
        assert_eq!(plan(&settings, english), (Language::De, None));
        // Piper is better than silence.
        let mut speaker = stage.speaker.clone();
        speaker.system = None;
        assert!(speaker.plan(&settings, english).voice.is_some());
    }

    #[test]
    fn one_way_to_speak_is_enough() {
        let stage = Stage::new(PIPER, PLAYER);
        let settings = Settings::default();
        let mut speaker = stage.speaker.clone();
        assert!(speaker.can_speak(&settings));
        speaker.system = None;
        assert!(speaker.can_speak(&settings));
        for voice in [&VOICES[0], &VOICES[3]] {
            assert!(speaker.can_speak(&settings));
            speaker.piper.remove(voice).unwrap();
        }
        // The other voices are there, but nobody chose them.
        assert!(!speaker.can_speak(&settings) && stage.speaker.can_speak(&settings));
        assert!(!Speaker::find().can_speak(&settings));
    }

    #[test]
    fn every_player_understands_its_own_words() {
        let args = |name: &str| {
            let command = player_command(Path::new(name), 22_050);
            command.as_std().get_args().map(|arg| arg.to_str().unwrap()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(args("/usr/bin/pw-play"), "--raw --format s16 --channels 1 --rate 22050 -");
        assert_eq!(args("/usr/bin/paplay"), "--raw --format=s16le --channels=1 --rate=22050");
        assert_eq!(args("/usr/bin/aplay"), "-q -t raw -f S16_LE -c 1 -r 22050 -");
    }
}
