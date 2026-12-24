//! Startet den Agenten (`stoop --json`) für eine Aufgabe und liest seine Meldungen.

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
    process::Command,
    sync::watch,
    time::{Instant, sleep_until},
};

use crate::settings;

/// So lange darf ein abgebrochener Agent noch aufräumen.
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
    /// Vorige Aufgabe und wie sie endete.
    pub previous: Option<(String, String)>,
    /// Mit dem schnellsten Modell statt mit dem eingestellten.
    pub turbo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Looking,
    Thinking,
    /// Der Anbieter nimmt gerade keine Anfrage an.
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
    /// Zwischen zwei Eingaben ruhen
    Rest,
    Cancel,
    Kill,
}

/// Hält den Agenten an. Fällt der Griff weg, endet der Agent ebenfalls.
#[derive(Debug)]
pub struct Handle(watch::Sender<Wish>);

impl Handle {
    /// Nach einem Abbruch gibt es kein Zurück.
    fn wish(&self, wish: Wish) {
        self.0.send_if_modified(|now| !matches!(now, Wish::Cancel | Wish::Kill) && std::mem::replace(now, wish) != wish);
    }

    pub fn rest(&self, on: bool) {
        self.wish(if on { Wish::Rest } else { Wish::Run });
    }

    pub fn cancel(&self) {
        self.wish(Wish::Cancel);
    }

    /// Beendet den Prozess, ohne ihm Zeit zu lassen.
    pub fn kill(&self) {
        self.0.send_replace(Wish::Kill);
    }
}

/// Der Strom endet immer mit genau einem [`Event::End`].
pub fn start(job: Job) -> (Handle, impl Stream<Item = Event> + Send + 'static) {
    let (wish, wishes) = watch::channel(Wish::Run);
    let stream = iced::stream::channel(64, async move |mut out: Sender<Event>| {
        let end = run(job, wishes, &mut out).await.unwrap_or_else(|text| Event::End { result: Outcome::Error, text });
        let _ = out.send(end).await;
    });
    (Handle(wish), stream)
}

async fn run(job: Job, mut wishes: watch::Receiver<Wish>, out: &mut Sender<Event>) -> Result<Event, String> {
    let (program, args) = command();
    let mut child = Command::new(&program)
        .args(args)
        .arg("--json")
        // Auch das leere Wort zählt mehr als eine Zeile in `.env`.
        .env("STOOP_PROFILE", if job.turbo { settings::TURBO } else { "" })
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
        })?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();
    let mut errors = child.stderr.take().expect("stderr is piped");
    // Mitlesen, sonst bliebe der Agent an einer vollen Pipe hängen.
    let errors = tokio::spawn(async move {
        let mut text = Vec::new();
        let _ = (&mut errors).take(64 * 1024).read_to_end(&mut text).await;
        let _ = tokio::io::copy(&mut errors, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&text).into_owned()
    });
    let previous = job.previous.map(|(task, outcome)| json!({ "task": task, "outcome": outcome }));
    let access = if job.access == Access::Full { "full" } else { "safe" };
    // Die Aufgabe geht über stdin, in der Prozessliste könnte sie jeder lesen.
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
                    // Fällt der Griff weg, endet der Lauf auch.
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

/// Im Quellcode-Ordner der Agent von dort, sonst das installierte `stoop`. `STOOP_AGENT` hat Vorrang.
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

    /// Ein Test für alles, denn `STOOP_AGENT` gilt für den ganzen Prozess.
    #[tokio::test]
    async fn runs_cancels_and_kills_a_process() {
        let folder = env::temp_dir().join(format!("stoop-ui-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let run = async |script: &str, stop: fn(&Handle)| {
            let file = folder.join("agent.sh");
            std::fs::write(&file, script).unwrap();
            // SAFETY: Kein anderer Test in dieser Datei liest oder schreibt die Umgebung.
            unsafe { env::set_var("STOOP_AGENT", format!("sh {}", file.display())) };
            let (handle, events) = start(Job { task: "Test".into(), access: Access::Full, previous: None, turbo: false });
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

        // Der Auftrag kommt an, und zwar über stdin.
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
        // Pause und Weiter gehen durch, ein Abbruch danach auch.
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
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
