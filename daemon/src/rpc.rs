//! JSON-RPC 2.0 over a Unix socket, one JSON object per line.

use std::{sync::Arc, time::Instant};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, watch},
};

use crate::{
    log,
    session::{Client, Daemon},
};

const MAX_LINE: u64 = 1024 * 1024;

#[derive(Debug)]
pub struct Error {
    code: i64,
    message: String,
}

#[allow(dead_code)] // Builds with only one feature do not need all codes.
impl Error {
    pub const NO_SESSION: i64 = -32001;
    pub const DISABLED: i64 = -32002;
    pub const PORTAL: i64 = -32003;
    pub const CAPTURE: i64 = -32004;
    pub const INPUT: i64 = -32005;
    pub const KILLED: i64 = -32006;
    pub const BUSY: i64 = -32007;
    pub const CANCELLED: i64 = -32008;
    pub const BLOCKED: i64 = -32009;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub fn and(self, more: &str) -> Self {
        let message = self.message.trim_end_matches('.');
        Self { message: format!("{message}. {more}"), ..self }
    }
}

#[derive(Deserialize)]
struct Request {
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

pub fn args<T: DeserializeOwned>(params: Value) -> Result<T, Error> {
    let params = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(params).map_err(|e| Error::new(-32602, e.to_string()))
}

pub async fn serve(stream: UnixStream, daemon: Arc<Daemon>) {
    let client = daemon.client();
    drop(daemon);
    let (read, mut write) = stream.into_split();
    let (out, mut outbox) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(mut line) = outbox.recv().await {
            line.push('\n');
            if write.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });

    // Actions run in the order they are sent. Only `daemon.*` and `safety.*` overtake them,
    // so the kill switch takes effect right away even during a running action.
    let (queue, mut actions) = mpsc::unbounded_channel::<Request>();
    let worker = tokio::spawn({
        let (client, out) = (client.clone(), out.clone());
        async move {
            while let Some(request) = actions.recv().await {
                answer(&client, request, &out).await;
            }
        }
    });

    // Ends with the connection, and thereby also ends an open `daemon.wait`.
    let connected = watch::Sender::new(());
    let mut reader = BufReader::new(read);
    loop {
        let mut line = Vec::new();
        if (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line).await.unwrap_or(0) == 0 {
            break;
        }
        if line.last() != Some(&b'\n') && line.len() as u64 == MAX_LINE {
            let _ = out.send(failure(Value::Null, &Error::new(-32600, "Line too long")));
            break;
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        let request = match serde_json::from_slice::<Value>(&line) {
            Err(e) => {
                let _ = out.send(failure(Value::Null, &Error::new(-32700, e.to_string())));
                continue;
            }
            Ok(value) => {
                let id = value.get("id").cloned().unwrap_or(Value::Null);
                match serde_json::from_value::<Request>(value) {
                    Ok(request) if request.jsonrpc == "2.0" => request,
                    _ => {
                        let _ = out.send(failure(id, &Error::new(-32600, "Not a valid JSON-RPC 2.0 request")));
                        continue;
                    }
                }
            }
        };
        if request.method.starts_with("daemon.") || request.method.starts_with("safety.") {
            let (client, out, mut gone) = (client.clone(), out.clone(), connected.subscribe());
            let waits = request.method == "daemon.wait";
            tokio::spawn(async move {
                tokio::select! { _ = answer(&client, request, &out) => {}, _ = gone.changed(), if waits => {} }
            });
        } else {
            // Showing only a notification does not keep a session open.
            if !request.method.starts_with("desktop.") {
                client.uses_session();
            }
            let _ = queue.send(request);
        }
    }
    let was_user = client.leave();
    drop((queue, out, connected));
    let _ = worker.await;
    // One of the last actions could have held something again.
    if was_user {
        client.let_go();
    }
    let _ = writer.await;
}

async fn answer(client: &Client, request: Request, out: &mpsc::UnboundedSender<String>) {
    let start = Instant::now();
    let result = client.handle(&request.method, request.params).await;
    let ms = start.elapsed().as_millis();
    match &result {
        Ok(value) => log!("{} ok {ms} ms{}", request.method, timings(value)),
        Err(e) => log!("{} error {} after {ms} ms: {}", request.method, e.code, e.message),
    }
    let Some(id) = request.id else { return };
    let _ = out.send(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
        Err(e) => failure(id, &e),
    });
}

/// Only the timing fields for the log. Picture and text content never end up there.
fn timings(result: &Value) -> String {
    let fields = result.as_object().into_iter().flatten().filter(|(key, _)| key.ends_with("_ms"));
    fields.map(|(key, value)| format!(" {key}={value}")).collect()
}

fn failure(id: Value, e: &Error) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": e.code, "message": e.message } }).to_string()
}

#[cfg(test)]
mod tests {
    use tokio::io::Lines;

    use super::*;

    struct Peer(tokio::io::WriteHalf<UnixStream>, Lines<BufReader<tokio::io::ReadHalf<UnixStream>>>);

    impl Peer {
        fn new(daemon: &Arc<Daemon>) -> Self {
            let (ours, theirs) = UnixStream::pair().unwrap();
            tokio::spawn(serve(theirs, daemon.clone()));
            let (read, write) = tokio::io::split(ours);
            Self(write, BufReader::new(read).lines())
        }

        async fn raw(&mut self, line: &str) -> Value {
            self.0.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            serde_json::from_str(&self.1.next_line().await.unwrap().unwrap()).unwrap()
        }

        async fn call(&mut self, method: &str, params: Value) -> Value {
            self.raw(&json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params }).to_string()).await
        }
    }

    #[tokio::test]
    async fn protocol_errors() {
        let mut c = Peer::new(&Daemon::new());
        let hello = c.call("daemon.hello", json!({})).await;
        assert_eq!((&hello["id"], &hello["result"]["state"]), (&json!(7), &json!("idle")));
        assert_eq!(c.call("quatsch", Value::Null).await["error"]["code"], -32601);
        assert_eq!(c.call("session.start", json!({ "captur": true })).await["error"]["code"], -32602);
        assert_eq!(c.call("capture.screenshot", Value::Null).await["error"]["code"], Error::NO_SESSION);
        assert_eq!(c.raw("{kaputt").await["error"]["code"], -32700);
        let wrong = c.raw(r#"{"id":"a","method":"daemon.hello"}"#).await;
        assert_eq!((&wrong["id"], &wrong["error"]["code"]), (&json!("a"), &json!(-32600)));
        // A notification gets no answer, the next line belongs to the next request.
        c.0.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"daemon.status\"}\n").await.unwrap();
        assert_eq!(c.call("daemon.status", Value::Null).await["id"], 7);
    }

    #[tokio::test]
    async fn a_notification_holds_no_session_open() {
        let daemon = Daemon::new();
        let (watcher, mut c) = (daemon.client(), Peer::new(&daemon));
        assert_eq!(c.call("desktop.notify", json!({ "wrong": 1 })).await["error"]["code"], -32602);
        assert!(!watcher.is_session_used());
        c.call("capture.screenshot", json!({})).await;
        assert!(watcher.is_session_used());
    }

    #[tokio::test]
    async fn oversized_line_ends_connection() {
        let mut c = Peer::new(&Daemon::new());
        assert_eq!(c.raw(&"x".repeat(MAX_LINE as usize + 1)).await["error"]["code"], -32600);
        assert!(c.1.next_line().await.is_ok_and(|line| line.is_none()));
    }

    #[tokio::test]
    async fn kill_locks_until_reset() {
        let daemon = Daemon::new();
        let (mut a, mut b) = (Peer::new(&daemon), Peer::new(&daemon));
        let killed = a.call("safety.kill", Value::Null).await;
        assert_eq!((&killed["result"]["state"], &killed["result"]["closed"]), (&json!("killed"), &json!(true)));
        for method in ["session.start", "capture.screenshot"] {
            assert_eq!(b.call(method, json!({})).await["error"]["code"], Error::KILLED, "{method}");
        }
        assert_eq!(b.call("daemon.status", Value::Null).await["result"]["killed_by"], "safety.kill");
        assert_eq!(b.call("daemon.reset", Value::Null).await["result"]["state"], "idle");
        assert_eq!(b.call("capture.screenshot", json!({})).await["error"]["code"], Error::NO_SESSION);
    }

    #[tokio::test]
    async fn cancel_stops_old_connections_only() {
        let daemon = Daemon::new();
        let (mut agent, mut center) = (Peer::new(&daemon), Peer::new(&daemon));
        assert_eq!(agent.call("capture.screenshot", json!({})).await["error"]["code"], Error::NO_SESSION);
        assert_eq!(center.call("safety.cancel", Value::Null).await["result"]["stopped"], false);
        for method in ["session.start", "session.stop", "capture.screenshot", "safety.confirm"] {
            let params = if method == "safety.confirm" { json!({ "title": "", "text": "" }) } else { json!({}) };
            assert_eq!(agent.call(method, params).await["error"]["code"], Error::CANCELLED, "{method}");
        }
        // No lock: the next agent may start right away.
        assert_eq!(center.call("daemon.status", Value::Null).await["result"]["state"], "idle");
        assert_eq!(Peer::new(&daemon).call("capture.screenshot", json!({})).await["error"]["code"], Error::NO_SESSION);
        // The kill switch applies to all and takes precedence.
        center.call("safety.kill", Value::Null).await;
        assert_eq!(agent.call("capture.screenshot", json!({})).await["error"]["code"], Error::KILLED);
    }

    #[tokio::test]
    async fn wait_reports_changes_and_ends_with_the_connection() {
        let daemon = Daemon::new();
        let (mut a, mut b) = (Peer::new(&daemon), Peer::new(&daemon));
        // The state is already different: immediate answer.
        assert_eq!(a.call("daemon.wait", json!({ "state": "killed" })).await["result"]["state"], "idle");
        let waiting = tokio::spawn(async move { a.call("daemon.wait", json!({ "state": "idle" })).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        b.call("safety.kill", Value::Null).await;
        assert_eq!(waiting.await.unwrap()["result"]["killed_by"], "safety.kill");

        let mut c = Peer::new(&daemon);
        c.0.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"daemon.wait\",\"params\":{\"state\":\"killed\"}}\n").await.unwrap();
        c.0.shutdown().await.unwrap();
        // Without the end of `daemon.wait` the connection would stay open forever.
        let end = tokio::time::timeout(std::time::Duration::from_secs(2), c.1.next_line()).await;
        assert!(end.expect("the connection stays open").unwrap().is_none());
    }
}
