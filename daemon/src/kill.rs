//! Not-Aus. In jedem Build enthalten, unabhängig von Features.
//!
//! [`Kill::trigger`] ist der einzige Eingang. RPC `safety.kill`, Signale und das Ende der
//! Freigabe durch GNOME rufen ihn auf; ein GlobalShortcuts- oder evdev-Watcher würde dasselbe tun.
//! Danach bleibt der Daemon gesperrt, bis `daemon.reset` kommt.

use std::time::Instant;
use tokio::sync::watch;

#[derive(Clone)]
pub struct Kill(watch::Sender<Option<(String, Instant)>>);

impl Kill {
    pub fn new() -> Self {
        Self(watch::Sender::new(None))
    }

    pub fn trigger(&self, reason: &str) {
        self.0.send_if_modified(|state| {
            let first = state.is_none();
            if first {
                crate::log!("KILL SWITCH: {reason}");
                *state = Some((reason.to_owned(), Instant::now()));
            }
            first
        });
    }

    pub fn reason(&self) -> Option<String> {
        self.0.borrow().as_ref().map(|(reason, _)| reason.clone())
    }

    pub fn since(&self) -> Option<Instant> {
        self.0.borrow().as_ref().map(|(_, at)| *at)
    }

    pub fn watch(&self) -> watch::Receiver<Option<(String, Instant)>> {
        self.0.subscribe()
    }

    pub async fn wait(&self) {
        let _ = self.0.subscribe().wait_for(Option::is_some).await;
    }

    pub fn reset(&self) {
        self.0.send_replace(None);
    }
}
