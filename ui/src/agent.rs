//! Starts the agent (`stoop --worker`), gives it tasks and reads its messages.

use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use iced::futures::{SinkExt, Stream, channel::mpsc::Sender};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, sleep_until},
};

use crate::{marker::Target, settings};

/// How long a cancelled agent may still clean up.
const GRACE: Duration = Duration::from_millis(1500);

/// GNOME needs this long until the minimized window is gone and the one below has the focus.
const SETTLE_MS: u32 = 250;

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
    /// You just agreed that this one may get screenshots.
    pub consent: Option<Recipient>,
    /// The floating orb shows where it clicks. The agent then waits before every picture until that is gone again.
    pub marker: bool,
    /// The window has the focus. A command that needs no model waits until it has stepped aside.
    pub is_in_front: bool,
}

/// A model provider and its server.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Recipient {
    pub provider: String,
    pub host: String,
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
    Phase {
        phase: Phase,
    },
    Step {
        text: String,
        actions: Vec<Action>,
    },
    /// Where it clicks right now. [`Handle::unmarked`] is the answer.
    Target(Target),
    /// Nobody agreed yet that this one may get screenshots. Nothing was sent, and the task ends.
    Consent(Recipient),
    End {
        result: Outcome,
        text: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wish {
    Run,
    /// Rest between two inputs
    Rest,
    Cancel,
    Kill,
}

/// Stops the task. If the handle is dropped, the task ends too.
#[derive(Debug)]
pub struct Handle {
    wish: watch::Sender<Wish>,
    unmarked: mpsc::UnboundedSender<u64>,
}

impl Handle {
    /// There is no way back after a cancel.
    fn wish(&self, wish: Wish) {
        self.wish.send_if_modified(|now| !matches!(now, Wish::Cancel | Wish::Kill) && std::mem::replace(now, wish) != wish);
    }

    pub fn rest(&self, on: bool) {
        self.wish(if on { Wish::Rest } else { Wish::Run });
    }

    pub fn cancel(&self) {
        self.wish(Wish::Cancel);
    }

    /// Ends the process without giving it time.
    pub fn kill(&self) {
        self.wish.send_replace(Wish::Kill);
    }

    /// Without a process, but with what it would hear about markers
    #[cfg(test)]
    pub fn fake() -> (Self, mpsc::UnboundedReceiver<u64>) {
        let (unmarked, seen) = mpsc::unbounded_channel();
        (Self { wish: watch::channel(Wish::Run).0, unmarked }, seen)
    }

    /// This marker is no longer visible.
    pub fn unmarked(&self, id: u64) {
        let _ = self.unmarked.send(id);
    }
}

/// A task that has not started yet. Its agent only loads its code and does not touch the daemon or the desktop.
/// If this is dropped, the task never starts.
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

#[derive(Debug)]
struct Process {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    /// Its last line on stderr
    error: JoinHandle<String>,
}

/// The agent process. It stays after a task, so the next one finds its code loaded and the connection to the model
/// provider open. Without a task it only waits for a line on stdin. If the control center ends, it ends too.
#[derive(Clone, Debug, Default)]
pub struct Worker(Arc<Mutex<Option<Process>>>);

impl Worker {
    /// Loads the agent before there is a task, unless it is loaded already or busy.
    pub fn warm(&self) -> impl Future<Output = ()> + Send + 'static {
        let process = self.0.clone();
        async move {
            if let Ok(mut process) = process.try_lock() {
                // If it does not start, the task will report why.
                *process = load(process.take()).ok();
            }
        }
    }

    /// The agent loads with the stream, the task only follows with [`Waiting::begin`]. After that the stream always
    /// ends with exactly one [`Event::End`]. Without a task it ends without any event.
    pub fn prepare(&self, job: Job) -> (Waiting, impl Stream<Item = Event> + Send + 'static) {
        let (wish, wishes) = watch::channel(Wish::Run);
        let (unmarked, mut seen) = mpsc::unbounded_channel();
        let (give, task) = oneshot::channel();
        let process = self.0.clone();
        let stream = iced::stream::channel(64, async move |mut out: Sender<Event>| {
            // The task before this one ends first. After a cancel that takes a moment, at most `GRACE`.
            let mut slot = process.lock().await;
            let process = load(slot.take());
            let Ok(job) = task.await else {
                *slot = process.ok();
                return;
            };
            let end = match process {
                Ok(mut process) => {
                    let end = run(&mut process, job, wishes, &mut seen, &mut out).await;
                    // After an error the next task gets a new process, which also reads changed keys again.
                    if matches!(&end, Ok(Event::End { result, .. }) if *result != Outcome::Error) {
                        *slot = Some(process);
                    }
                    end
                }
                Err(why) => Err(why),
            };
            drop(slot);
            let _ = out.send(end.unwrap_or_else(|text| Event::End { result: Outcome::Error, text })).await;
        });
        (Waiting { job, give, handle: Handle { wish, unmarked } }, stream)
    }
}

/// The old process if it still lives, otherwise a new one.
fn load(old: Option<Process>) -> Result<Process, String> {
    if let Some(mut old) = old
        && matches!(old.child.try_wait(), Ok(None))
    {
        return Ok(old);
    }
    let (program, args) = command();
    let mut command = Command::new(&program);
    if env::var_os("NODE_COMPILE_CACHE").is_none_or(|folder| folder.is_empty()) {
        // Node keeps the compiled code there, so the next start is faster.
        command.env("NODE_COMPILE_CACHE", settings::folder("XDG_CACHE_HOME", ".cache").join("node-compile"));
    }
    let child =
        command.args(args).arg("--worker").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn();
    let mut child = child.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            format!("{} is missing. Install Node.js 24 and run: npm install -g stoop-cli", program.display())
        }
        _ => format!("The agent does not start: {e}"),
    })?;
    let stdin = child.stdin.take().expect("stdin is piped");
    let lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    let mut errors = BufReader::new(child.stderr.take().expect("stderr is piped")).split(b'\n');
    // Read along, otherwise the agent would hang on a full pipe.
    let error = tokio::spawn(async move {
        let mut last = String::new();
        while let Ok(Some(line)) = errors.next_segment().await {
            let line = String::from_utf8_lossy(&line);
            if !line.trim().is_empty() {
                last = line.trim().to_owned();
            }
        }
        last
    });
    Ok(Process { child, stdin, lines, error })
}

async fn run(
    process: &mut Process,
    job: Job,
    mut wishes: watch::Receiver<Wish>,
    unmarked: &mut mpsc::UnboundedReceiver<u64>,
    out: &mut Sender<Event>,
) -> Result<Event, String> {
    let Process { child, stdin, lines, error } = process;
    if matches!(*wishes.borrow(), Wish::Cancel | Wish::Kill) {
        return Ok(cancelled()); // It ended while the task before it did.
    }
    let previous = job.previous.map(|(task, outcome)| json!({ "task": task, "outcome": outcome }));
    let access = if job.access == Access::Full { "full" } else { "safe" };
    // The task goes via stdin because anyone could read it in the process list.
    let request = json!({
        "task": job.task, "access": access, "previous": previous, "turbo": job.turbo, "consent": job.consent,
        "settle_ms": if job.is_in_front { SETTLE_MS } else { 0 }, "marker": job.marker,
    });
    let _ = stdin.write_all(format!("{request}\n").as_bytes()).await;

    let (mut deadline, mut connected) = (None, true);
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => match serde_json::from_str(&line) {
                    // The agent still closes its session now. The daemon already has the request for that.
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
            Some(id) = unmarked.recv() => drop(stdin.write_all(format!("unmarked {id}\n").as_bytes()).await),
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
    let error = error.await.unwrap_or_default();
    Err(if error.is_empty() { "The agent ended without a result".into() } else { error })
}

fn cancelled() -> Event {
    Event::End { result: Outcome::Cancelled, text: "Cancelled.".into() }
}

/// The source folder, if this program was built and started there
fn source() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    exe.ancestors().nth(3).filter(|root| root.join("agent/src/main.ts").exists()).map(Path::to_owned)
}

/// What the agent finds in its environment, or in the source folder in the `.env` that [`command`] gives to Node. The
/// agent only uses it if `~/.config/stoop/.env` says nothing.
pub fn inherited(name: &str) -> Option<String> {
    if cfg!(test) {
        return None; // Tests must not depend on the keys of whoever runs them.
    }
    let value = env::var(name).ok().or_else(|| crate::env::value(&crate::env::read(&source()?.join(".env")).ok()?, name));
    value.filter(|value| !value.is_empty())
}

/// In the source folder, the agent runs from there, otherwise the installed `stoop`. `STOOP_AGENT` takes
/// precedence.
fn command() -> (PathBuf, Vec<String>) {
    if let Ok(own) = env::var("STOOP_AGENT") {
        let mut words = own.split_whitespace().map(str::to_owned);
        return (words.next().unwrap_or_default().into(), words.collect());
    }
    if let Some(root) = source() {
        let file = |path: &str| Path::display(&root.join(path)).to_string();
        return ("node".into(), vec![format!("--env-file-if-exists={}", file(".env")), file("agent/src/main.ts")]);
    }
    // Installed together, they lie next to each other and fit together, whatever else is in the PATH.
    let beside = env::current_exe().ok().map(|exe| exe.with_file_name("stoop")).filter(|agent| agent.is_file());
    (beside.unwrap_or_else(|| "stoop".into()), Vec::new())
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
        let to = Recipient { provider: "deepseek".into(), host: "api.deepseek.com".into() };
        assert_eq!(read(r#"{"type":"consent","provider":"deepseek","host":"api.deepseek.com"}"#), Event::Consent(to));
        let target = r#"{"type":"target","id":3,"at":[0.5,0.25],"desktop":{"x":0,"y":0,"width":1920,"height":1080},"until":5}"#;
        assert!(matches!(read(target), Event::Target(Target { id: 3, at: (0.5, 0.25), to: None, .. })));
        assert_eq!(read(r#"{"type":"end","result":"done","text":"b"}"#), Event::End { result: Outcome::Done, text: "b".into() });
    }

    /// One test for everything, because `STOOP_AGENT` applies to the whole process.
    #[tokio::test]
    async fn runs_cancels_and_kills_a_process() {
        let job = || Job {
            task: "Test".into(),
            access: Access::Full,
            previous: None,
            turbo: true,
            consent: None,
            marker: false,
            is_in_front: false,
        };
        let folder = env::temp_dir().join(format!("stoop-ui-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let run = async |script: &str, stop: fn(&Handle)| {
            let file = folder.join("agent.sh");
            std::fs::write(&file, script).unwrap();
            // SAFETY: No other test in this file reads or writes the environment.
            unsafe { env::set_var("STOOP_AGENT", format!("sh {}", file.display())) };
            let (waiting, events) = Worker::default().prepare(job());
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
            let handle = Handle { wish: handle.wish.clone(), unmarked: handle.unmarked.clone() };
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

        // From here on, one process does several tasks. Its answer names itself and what it was asked.
        let (file, loaded) = (folder.join("agent.sh"), folder.join("loaded"));
        let script = r#"echo "$$ $1 ${NODE_COMPILE_CACHE:-none}" > LOADED.new; mv LOADED.new LOADED
            end() { echo "{\"type\":\"end\",\"result\":\"$1\",\"text\":\"$$ $2\"}"; }
            while read -r job; do case "$job" in
                *'"task":"wait"'*) echo '{"type":"phase","phase":"acting"}'; read -r word; end cancelled "$word";;
                *'"task":"deaf"'*) echo '{"type":"phase","phase":"acting"}'; exec sleep 20;;
                *'"task":"crash"'*) echo Boom >&2; exit 1;;
                *'"task":"error"'*) end error "";;
                *'"turbo":true'*) end done turbo;;
                *'"turbo":false'*) end done plain;;
                *) end stopped "$job";;
            esac; done"#;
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
        let is_alive = |id: &str| std::fs::read_to_string(format!("/proc/{id}/stat")).is_ok_and(|stat| !stat.contains(") Z "));
        let pid = |events: &[Event]| match events.last() {
            Some(Event::End { text, .. }) => text.split(' ').next().unwrap().to_owned(),
            _ => panic!("{events:?}"),
        };
        let task = |name: &str, turbo| Job { task: name.into(), turbo, ..job() };
        let ask = async |worker: &Worker, name: &str, turbo| {
            let (waiting, events) = worker.prepare(task(name, turbo));
            let _handle = waiting.begin();
            events.collect::<Vec<_>>().await
        };
        let stop = async |worker: &Worker, name: &str, stop: fn(&Handle)| {
            let (waiting, events) = worker.prepare(task(name, true));
            let (handle, mut events) = (waiting.begin(), Box::pin(events));
            assert_eq!(events.next().await, Some(Event::Phase { phase: Phase::Acting }));
            stop(&handle);
            events.collect::<Vec<_>>().await
        };

        let worker = Worker::default();
        worker.warm().await;
        until(&|| loaded.exists()).await;
        let said = std::fs::read_to_string(&loaded).unwrap();
        let words: Vec<_> = said.split_whitespace().collect();
        assert!(words[1] == "--worker" && words[2] != "none", "{said}");
        let first = words[0].to_owned();
        worker.warm().await;
        // The model can change with every task, the process stays.
        for turbo in [true, false, true] {
            let text = format!("{first} {}", if turbo { "turbo" } else { "plain" });
            assert_eq!(ask(&worker, "Test", turbo).await, [end(Outcome::Done, &text)]);
        }
        // A cancel that it obeys does not cost the process either.
        assert_eq!(stop(&worker, "wait", Handle::cancel).await, [end(Outcome::Cancelled, &format!("{first} cancel"))]);
        assert_eq!(pid(&ask(&worker, "Test", true).await), first);

        // A task without a start says nothing. One that replaces another waits until that one has ended.
        let (waiting, events) = worker.prepare(task("Test", true));
        drop(waiting);
        assert_eq!(events.collect::<Vec<_>>().await, []);
        let (old, old_events) = worker.prepare(task("wait", true));
        let (old, mut old_events) = (old.begin(), Box::pin(old_events));
        old_events.next().await;
        let (next, next_events) = worker.prepare(task("Test", false));
        let (next_events, _next) = (tokio::spawn(next_events.collect::<Vec<_>>()), next.begin());
        old.cancel();
        assert_eq!(pid(&old_events.collect::<Vec<_>>().await), first);
        assert_eq!(next_events.await.unwrap(), [end(Outcome::Done, &format!("{first} plain"))]);
        // What was stopped before its turn never reaches the agent.
        for early in [Handle::cancel, Handle::kill] {
            let (waiting, events) = worker.prepare(task("Test", true));
            early(&waiting.begin());
            assert_eq!(events.collect::<Vec<_>>().await, [cancelled()]);
            assert!(is_alive(&first));
        }

        // Kill, no answer to a cancel, an error and a crash: the process is gone, and the next task gets a new one.
        let mut now = first;
        for name in ["kill", "deaf", "error", "crash", "died while idle"] {
            let start = Instant::now();
            let events = match name {
                "kill" => stop(&worker, "wait", Handle::kill).await,
                "deaf" => stop(&worker, "deaf", Handle::cancel).await,
                "died while idle" => {
                    let mut slot = worker.0.lock().await;
                    slot.as_mut().unwrap().child.kill().await.unwrap();
                    vec![cancelled()]
                }
                _ => ask(&worker, name, true).await,
            };
            let expected = match name {
                "error" => end(Outcome::Error, &format!("{now} ")),
                "crash" => end(Outcome::Error, "Boom"),
                _ => cancelled(),
            };
            assert_eq!(events, [expected], "{name}");
            assert!((start.elapsed() < GRACE) == (name != "deaf") && start.elapsed() < GRACE * 2, "{name}");
            until(&|| !is_alive(&now)).await;
            let fresh = pid(&ask(&worker, "Test", true).await);
            assert!(fresh != now && is_alive(&fresh), "{name}");
            now = fresh;
        }

        // If the whole program lets go of it, nothing is left behind, not even in the middle of a task.
        let (waiting, events) = worker.prepare(task("wait", true));
        let (_handle, mut events) = (waiting.begin(), Box::pin(events));
        events.next().await;
        drop(events);
        until(&|| !is_alive(&now)).await;
        let now = pid(&ask(&worker, "Test", true).await);
        drop(worker);
        until(&|| !is_alive(&now)).await;
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
