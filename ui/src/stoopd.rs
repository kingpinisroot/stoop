//! Verbindung zu stoopd: JSON-RPC 2.0 über den Unix-Socket. Läuft kein Daemon, startet das Control Center einen.

use std::{
    collections::HashMap,
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::OpenOptionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tokio::{sync::oneshot, time::timeout};

use crate::settings::folder;

type Answer = Result<Value, String>;

#[derive(Debug)]
pub struct Stoopd {
    socket: Mutex<UnixStream>,
    waiting: Arc<Mutex<Waiting>>,
    next: AtomicU64,
    /// Der Prozess am anderen Ende, auch wenn ihn jemand anders gestartet hat.
    pid: Option<Pid>,
    child: Mutex<Option<Child>>,
}

#[derive(Debug, Default)]
struct Waiting {
    answers: HashMap<u64, oneshot::Sender<Answer>>,
    lost: bool,
}

/// Zustand laut Daemon.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub state: String,
    pub killed_by: Option<String>,
}

const LOST: &str = "Lost the connection to stoopd";

impl Stoopd {
    /// Verbindet sich, startet vorher bei Bedarf den Daemon. Blockiert bis zu drei Sekunden.
    pub fn open() -> Result<Arc<Self>, String> {
        let runtime = env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
        let path = PathBuf::from(runtime).join("stoopd/daemon.sock");
        if let Ok(socket) = UnixStream::connect(&path) {
            return Self::with(socket, None);
        }
        let logs = folder("XDG_STATE_HOME", ".local/state");
        let _ = fs::create_dir_all(&logs);
        let log = logs.join("stoopd.log");
        let out = fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&log).map_err(|e| e.to_string())?;
        // Neben dem Control Center liegt der passende Daemon, sowohl im Quellcode als auch nach `cargo install`.
        let beside = env::current_exe().ok().map(|exe| exe.with_file_name("stoopd")).filter(|path| path.exists());
        let mut command = Command::new(beside.unwrap_or_else(|| "stoopd".into()));
        let child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(out).spawn();
        let mut child = child.map_err(|_| "stoopd is missing. Run this first: cargo install stoopd")?;
        for _ in 0..100 {
            if let Ok(socket) = UnixStream::connect(&path) {
                return Self::with(socket, Some(child));
            }
            if child.try_wait().is_ok_and(|status| status.is_some()) {
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = child.kill();
        Err(format!("stoopd does not start, see {}", log.display()))
    }

    pub fn with(socket: UnixStream, child: Option<Child>) -> Result<Arc<Self>, String> {
        let reader = socket.try_clone().map_err(|e| e.to_string())?;
        let pid = rustix::net::sockopt::socket_peercred(&socket).ok().map(|cred| cred.pid);
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        thread::Builder::new()
            .name("stoopd-reader".into())
            .spawn({
                let waiting = waiting.clone();
                move || read(reader, &waiting)
            })
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(Self { socket: Mutex::new(socket), waiting, next: AtomicU64::new(1), pid, child: Mutex::new(child) }))
    }

    /// Schickt die Anfrage sofort ab, noch bevor jemand auf die Antwort wartet.
    pub fn call(&self, method: &str, params: Value) -> impl Future<Output = Answer> + Send + use<> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (answer, result) = oneshot::channel();
        {
            let mut waiting = self.waiting.lock().unwrap();
            if !waiting.lost {
                waiting.answers.insert(id, answer);
            }
        }
        let line = format!("{}\n", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let sent = self.socket.lock().unwrap().write_all(line.as_bytes());
        if sent.is_err() {
            self.waiting.lock().unwrap().answers.remove(&id);
        }
        async move { result.await.unwrap_or_else(|_| Err(LOST.into())) }
    }

    /// Not-Aus. Antwortet der Daemon nicht, endet sein Prozess und mit ihm die Freigabe durch GNOME.
    pub fn kill(self: &Arc<Self>) -> impl Future<Output = Duration> + Send + use<> {
        let start = Instant::now();
        let answer = self.call("safety.kill", json!({}));
        let this = self.clone();
        async move {
            if !matches!(timeout(Duration::from_secs(1), answer).await, Ok(Ok(_)))
                && let Some(pid) = this.pid
            {
                eprintln!("stoopd does not answer the kill switch, ending its process");
                let _ = kill_process(pid, Signal::KILL);
            }
            start.elapsed()
        }
    }

    pub async fn status(&self) -> Result<Status, String> {
        self.call("daemon.status", json!({})).await.map(Status::from)
    }

    /// Kehrt zurück, sobald sich der Zustand ändert.
    pub fn changed(&self, state: &str) -> impl Future<Output = Result<Status, String>> + Send + use<> {
        let answer = self.call("daemon.wait", json!({ "state": state }));
        async move { answer.await.map(Status::from) }
    }

    /// Beendet den Daemon, falls ihn dieses Programm gestartet hat.
    pub fn close(&self) {
        let Some(mut child) = self.child.lock().unwrap().take() else { return };
        let _ = kill_process(Pid::from_child(&child), Signal::TERM);
        for _ in 0..100 {
            if child.try_wait().is_ok_and(|status| status.is_some()) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
    }
}

impl Drop for Stoopd {
    fn drop(&mut self) {
        // Weckt auch den Lesethread, der sonst ewig wartet.
        let _ = self.socket.lock().unwrap().shutdown(std::net::Shutdown::Both);
        self.close();
    }
}

impl From<Value> for Status {
    fn from(value: Value) -> Self {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        // Ob gerade auf- oder abgebaut wird, spielt hier keine Rolle.
        Self { state: text("state").filter(|state| state != "busy").unwrap_or_else(|| "idle".into()), killed_by: text("killed_by") }
    }
}

fn read(socket: UnixStream, waiting: &Mutex<Waiting>) {
    for line in BufReader::new(socket).lines().map_while(Result::ok) {
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else { continue };
        let answer = message["id"].as_u64().and_then(|id| waiting.lock().unwrap().answers.remove(&id));
        let error = message["error"]["message"].as_str().map(str::to_owned);
        if let Some(answer) = answer {
            let _ = answer.send(error.map_or(Ok(message["result"].take()), Err));
        }
    }
    let mut waiting = waiting.lock().unwrap();
    waiting.lost = true;
    waiting.answers.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn matches_answers_and_notices_the_end() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let stoopd = Stoopd::with(ours, None).unwrap();
        let (wait, status) = (stoopd.changed("idle"), stoopd.call("daemon.status", json!({})));
        let mut lines = BufReader::new(theirs.try_clone().unwrap()).lines();
        let ids: Vec<Value> =
            (0..2).map(|_| serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap()["id"].take()).collect();
        // Die zweite Antwort kommt zuerst.
        let mut theirs = theirs;
        writeln!(theirs, "{}", json!({ "id": ids[1], "error": { "message": "nein" } })).unwrap();
        writeln!(theirs, "{}", json!({ "id": ids[0], "result": { "state": "killed", "killed_by": "SIGUSR1" } })).unwrap();
        assert_eq!(status.await, Err("nein".into()));
        assert_eq!(wait.await, Ok(Status { state: "killed".into(), killed_by: Some("SIGUSR1".into()) }));
        let open = stoopd.changed("killed");
        theirs.shutdown(std::net::Shutdown::Both).unwrap();
        assert_eq!(open.await, Err(LOST.into()));
        assert_eq!(stoopd.status().await, Err(LOST.into()));
    }
}
