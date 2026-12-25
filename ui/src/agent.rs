//! Starts the agent (`stoop --json`), gives it a task and reads its messages.

use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use iced::futures::{SinkExt, Stream, channel::mpsc::Sender};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{oneshot, watch},
    time::{Instant, sleep_until},
};

use crate::settings;

/// How long a cancelled agent may still clean up.
const GRACE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    Safe,
    Full,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub task: String,
    pub access: Access,
    /// Previous task and how it ended.
    pub previous: Option<(String, String)>,
    /// With the fastest model instead of the configured one.
    pub turbo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Looking,
    Thinking,
    /// The provider is not accepting requests right now.
    Waiting,
    Acting,
    Asking,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Done,
    Stopped,
    Cancelled,
    Killed,
    Error,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Action {
    pub label: String,
    pub result: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    Phase { phase: Phase },
    Step { text: String, actions: Vec<Action> },
    End { result: Outcome, text: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wish {
    Run,
    /// Rest between two inputs
    Rest,
    Cancel,
    Kill,
}

/// Stops the agent. If the handle is dropped, the agent ends too.
#[derive(Debug)]
pub struct Handle(watch::Sender<Wish>);

impl Handle {
    /// There is no way back after a cancel.
    fn wish(&self, wish: Wish) {
        self.0.send_if_modified(|now| !matches!(now, Wish::Cancel | Wish::Kill) && std::mem::replace(now, wish) != wish);
    }

    pub fn rest(&self, on: bool) {
        self.wish(if on { Wish::Rest } else { Wish::Run });
    }

    pub fn cancel(&self) {
        self.wish(Wish::Cancel);
    }

    /// Ends the process without giving it time.
    pub fn kill(&self) {
        self.0.send_replace(Wish::Kill);
    }
}

/// An agent without a task. It only loads its code and does not touch the daemon or the desktop.
/// If this is dropped, its process ends.
#[derive(Debug)]
pub struct Waiting {
    pub job: Job,
    give: oneshot::Sender<Job>,
    handle: Handle,
}

impl Waiting {
    /// From here on the agent works.
    pub fn begin(self) -> Handle {
        let _ = self.give.send(self.job);
        self.handle
    }
}

/// The process starts with the stream, the task only follows with [`Waiting::begin`]. After that the stream
/// always ends with exactly one [`Event::End`]. Without a task it ends without any event.
pub fn prepare(job: Job) -> (Waiting, impl Stream<Item = Event> + Send + 'static) {
    let (wish, wishes) = watch::channel(Wish::Run);
    let (give, task) = oneshot::channel();
    let turbo = job.turbo;
    let stream = iced::stream::channel(64, async move |mut out: Sender<Event>| {
        let child = spawn(turbo);
        let Ok(job) = task.await else {
            if let Ok(mut child) = child {
                let _ = child.kill().await;
            }
            return;
        };
        let end = match child {
            Ok(child) => run(child, job, wishes, &mut out).await,
            Err(why) => Err(why),
        };
        let _ = out.send(end.unwrap_or_else(|text| Event::End { result: Outcome::Error, text })).await;
    });
    (Waiting { job, give, handle: Handle(wish) }, stream)
}

fn spawn(turbo: bool) -> Result<Child, String> {
    let (program, args) = command();
    let mut command = Command::new(&program);
    if env::var_os("NODE_COMPILE_CACHE").is_none_or(|folder| folder.is_empty()) {
        // Node keeps the compiled code there, so the next start is faster.
        command.env("NODE_COMPILE_CACHE", settings::folder("XDG_CACHE_HOME", ".cache").join("node-compile"));
    }
    command
        .args(args)
        .arg("--json")
        // Even the empty value takes precedence over a line in `.env`.
        .env("STOOP_PROFILE", if turbo { settings::TURBO } else { "" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                format!("{} is missing. Install Node.js 24 and run: npm install -g stoop-cli", program.display())
            }
            _ => format!("The agent does not start: {e}"),
        })
}

async fn run(mut child: Child, job: Job, mut wishes: watch::Receiver<Wish>, out: &mut Sender<Event>) -> Result<Event, String> {
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    let mut errors = child.stderr.take().expect("stderr is piped");
    // Read along, otherwise the agent would hang on a full pipe.
    let errors = tokio::spawn(async move {
        let mut text = Vec::new();
        let _ = (&mut errors).take(64 * 1024).read_to_end(&mut text).await;
        let _ = tokio::io::copy(&mut errors, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&text).into_owned()
    });
    let previous = job.previous.map(|(task, outcome)| json!({ "task": task, "outcome": outcome }));
    let access = if job.access == Access::Full { "full" } else { "safe" };
    // The task goes via stdin because anyone could read it in the process list.
    let request = json!({ "task": job.task, "access": access, "previous": previous });
    let _ = stdin.write_all(format!("{request}\n").as_bytes()).await;

    let (mut deadline, mut connected) = (None, true);
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => match serde_json::from_str(&line) {
                    Ok(end @ Event::End { .. }) => return Ok(end),
                    Ok(event) => drop(out.send(event).await),
                    Err(_) => eprintln!("agent: {line}"),
                },
                _ => break,
            },
            changed = wishes.changed(), if connected => {
                connected = changed.is_ok();
                let wish = *wishes.borrow_and_update();
                let line: &[u8] = match wish {
                    Wish::Kill => {
                        let _ = child.kill().await;
                        return Ok(cancelled());
                    }
                    // If the handle is dropped, the run ends too.
                    _ if !connected => b"cancel\n",
                    Wish::Cancel => b"cancel\n",
                    Wish::Rest => b"pause\n",
                    Wish::Run => b"resume\n",
                };
                if deadline.is_none() {
                    deadline = line.starts_with(b"cancel").then(|| Instant::now() + GRACE);
                    let _ = stdin.write_all(line).await;
                }
            }
            _ = async { sleep_until(deadline.unwrap_or_else(Instant::now)).await }, if deadline.is_some() => {
                let _ = child.kill().await;
                return Ok(cancelled());
            }
        }
    }
    let _ = child.wait().await;
    if deadline.is_some() {
        return Ok(cancelled());
    }
    let errors = errors.await.unwrap_or_default();
    Err(errors.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("The agent ended without a result").trim().to_owned())
}

fn cancelled() -> Event {
    Event::End { result: Outcome::Cancelled, text: "Cancelled.".into() }
}

/// In the source folder, the agent runs from there, otherwise the installed `stoop`. `STOOP_AGENT` takes
/// precedence.
fn command() -> (PathBuf, Vec<String>) {
    if let Ok(own) = env::var("STOOP_AGENT") {
        let mut words = own.split_whitespace().map(str::to_owned);
        return (words.next().unwrap_or_default().into(), words.collect());
    }
    let exe = env::current_exe().unwrap_or_default();
    if let Some(root) = exe.ancestors().nth(3).filter(|root| root.join("agent/src/main.ts").exists()) {
        let file = |path: &str| Path::display(&root.join(path)).to_string();
        return ("node".into(), vec![format!("--env-file-if-exists={}", file(".env")), file("agent/src/main.ts")]);
    }
    ("stoop".into(), Vec::new())
}

#[cfg(test)]
mod tests {
    use iced::futures::StreamExt;

    use super::*;

    #[test]
    fn reads_events_of_the_agent() {
        let read = |line: &str| serde_json::from_str::<Event>(line).unwrap();
        assert_eq!(read(r#"{"type":"phase","phase":"thinking"}"#), Event::Phase { phase: Phase::Thinking });
        let step = read(r#"{"type":"step","step":1,"text":"a","actions":[{"label":"Click","result":"Done."}],"tokens":{"input":1}}"#);
        assert_eq!(step, Event::Step { text: "a".into(), actions: vec![Action { label: "Click".into(), result: "Done.".into() }] });
        assert_eq!(read(r#"{"type":"end","result":"done","text":"b"}"#), Event::End { result: Outcome::Done, text: "b".into() });
    }

    /// One test for everything, because `STOOP_AGENT` applies to the whole process.
    #[tokio::test]
    async fn runs_cancels_and_kills_a_process() {
        let job = || Job { task: "Test".into(), access: Access::Full, previous: None, turbo: true };
        let folder = env::temp_dir().join(format!("stoop-ui-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let run = async |script: &str, stop: fn(&Handle)| {
            let file = folder.join("agent.sh");
            std::fs::write(&file, script).unwrap();
            // SAFETY: No other test in this file reads or writes the environment.
            unsafe { env::set_var("STOOP_AGENT", format!("sh {}", file.display())) };
            let (waiting, events) = prepare(job());
            let handle = waiting.begin();
            let mut events = Box::pin(events);
            let mut seen = Vec::new();
            let start = std::time::Instant::now();
            while let Some(event) = events.next().await {
                if seen.is_empty() {
                    stop(&handle);
                }
                seen.push(event);
            }
            (seen, start.elapsed())
        };
        let end = |result, text: &str| Event::End { result, text: text.into() };
        let phase = r#"echo '{"type":"phase","phase":"acting"}'"#;

        // The job arrives over stdin.
        let (seen, _) = run(
            r#"read -r job; case "$job" in *'"access":"full"'*'"task":"Test"'*) echo '{"type":"end","result":"done","text":"ok"}';; esac"#,
            |_| {},
        )
        .await;
        assert_eq!(seen, [end(Outcome::Done, "ok")]);
        let (seen, _) = run("echo Erste >&2; echo 'Key is missing' >&2; exit 1", |_| {}).await;
        assert_eq!(seen, [end(Outcome::Error, "Key is missing")]);
        let polite = format!(
            "read -r job; {phase}; read -r word; [ \"$word\" = cancel ] && echo '{{\"type\":\"end\",\"result\":\"cancelled\",\"text\":\"x\"}}'"
        );
        let (seen, took) = run(&polite, Handle::cancel).await;
        assert_eq!((seen.last(), took < GRACE), (Some(&end(Outcome::Cancelled, "x")), true));
        // Pause and resume go through, and a cancel after them too.
        let resting = format!(
            "read -r job; {phase}; read -r a; read -r b; read -r c; echo \"{{\\\"type\\\":\\\"end\\\",\\\"result\\\":\\\"cancelled\\\",\\\"text\\\":\\\"$a $b $c\\\"}}\""
        );
        let (seen, _) = run(&resting, |handle| {
            let handle = Handle(handle.0.clone());
            std::thread::spawn(move || {
                for step in [|h: &Handle| h.rest(true), |h: &Handle| h.rest(false), Handle::cancel, |h: &Handle| h.rest(true)] {
                    step(&handle);
                    std::thread::sleep(Duration::from_millis(60));
                }
            });
        })
        .await;
        assert_eq!(seen.last(), Some(&end(Outcome::Cancelled, "pause resume cancel")));
        let deaf = format!("{phase}; exec sleep 20");
        let (seen, took) = run(&deaf, Handle::cancel).await;
        assert_eq!((seen.last(), took < GRACE * 2), (Some(&end(Outcome::Cancelled, "Cancelled.")), true));
        let (_, took) = run(&deaf, Handle::kill).await;
        assert!(took < GRACE, "{took:?}");

        // It loads before it has a task, with the right profile and a place for the compiled code.
        let (file, loaded) = (folder.join("agent.sh"), folder.join("loaded"));
        let script = r#"echo "$$ $STOOP_PROFILE ${NODE_COMPILE_CACHE:-none}" > LOADED.new; mv LOADED.new LOADED
            read -r job; case "$job" in *'"task":"Test"'*) echo '{"type":"end","result":"done","text":"ok"}';; esac"#;
        std::fs::write(&file, script.replace("LOADED", &loaded.display().to_string())).unwrap();
        let until = async |reached: &dyn Fn() -> bool| {
            for _ in 0..1000 {
                if reached() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("waited for too long");
        };
        let load = async || {
            let _ = std::fs::remove_file(&loaded);
            let (waiting, events) = prepare(job());
            let events = tokio::spawn(events.collect::<Vec<_>>());
            until(&|| loaded.exists()).await;
            let said = std::fs::read_to_string(&loaded).unwrap();
            let words: Vec<_> = said.split_whitespace().map(str::to_owned).collect();
            assert!(words[1] == settings::TURBO && words[2] != "none", "{said}");
            let process = PathBuf::from(format!("/proc/{}", words[0]));
            assert!(process.exists() && !events.is_finished());
            (waiting, events, process)
        };
        let (waiting, events, process) = load().await;
        waiting.begin();
        assert_eq!(events.await.unwrap(), [end(Outcome::Done, "ok")]);
        until(&|| !process.exists()).await;
        // Without a task it says nothing and leaves nothing behind.
        let (waiting, events, process) = load().await;
        drop(waiting);
        assert_eq!(events.await.unwrap(), []);
        assert!(!process.exists());
        // The same if the whole program lets go of it.
        let (_waiting, events, process) = load().await;
        events.abort();
        until(&|| !process.exists()).await;
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
