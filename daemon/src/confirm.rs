//! Question to the human: a GNOME notification with the buttons "Allow" and "Deny".
//!
//! Unlike a dialog window it does not take the focus away from the window below. `notify-send`
//! is out: Ubuntu's AppArmor profile does not let it ask for buttons, so they are missing.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
};

use ashpd::zbus::{Connection, Proxy, Result, Variant};
use futures_util::StreamExt;
use tokio::sync::OnceCell;

const NAME: &str = "org.freedesktop.Notifications";
/// The app ID of the Control Center, matching its launcher in the app grid
const CENTER: &str = "io.github.kingpinisroot.stoop";

/// One connection for all notifications. GNOME clears a notification as soon as the connection of its sender ends.
async fn bus() -> Result<&'static Connection> {
    static BUS: OnceCell<Connection> = OnceCell::const_new();
    BUS.get_or_try_init(Connection::session).await
}

/// Only a click on "Allow" counts as yes. If `stop` ends first, the notification disappears again.
pub async fn ask(title: &str, text: &str, stop: impl Future<Output = ()>) -> Result<bool> {
    let server = Proxy::new(bus().await?, NAME, "/org/freedesktop/Notifications", NAME).await?;
    // Subscribed before the question, so no answer gets lost. A shared stream keeps the order: the click is followed immediately by the close.
    let mut signals = server.receive_all_signals().await?;
    // No `desktop-entry`: otherwise GNOME would take the click for an app launch and take the focus from the window.
    let urgent = HashMap::from([("urgency", Variant::from(2u8))]);
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let actions = ["allow", "Allow", "deny", "Deny"];
    let id: u32 = server.call("Notify", &("stoop", 0u32, "", title, text, actions.as_slice(), urgent, 0i32)).await?;
    let answer = async {
        while let Some(signal) = signals.next().await {
            let (header, body) = (signal.header(), signal.body());
            match header.member().map(|name| name.as_str()) {
                Some("ActionInvoked") => match body.deserialize::<(u32, String)>()? {
                    (which, key) if which == id => return Ok(key == "allow"),
                    _ => {}
                },
                Some("NotificationClosed") if body.deserialize::<(u32, u32)>()?.0 == id => return Ok(false),
                _ => {}
            }
        }
        Ok(false)
    };
    tokio::select! {
        answer = answer => {
            // The connection stays open, so nothing else would clear the question.
            if answer.is_err() {
                let _ = server.call::<_, _, ()>("CloseNotification", &id).await;
            }
            answer
        }
        _ = stop => {
            server.call::<_, _, ()>("CloseNotification", &id).await?;
            Ok(false)
        }
    }
}

/// Shows a notification without buttons, a click on it brings the Control Center to the front. A new one
/// replaces the old one, an empty text removes it.
pub async fn show(title: &str, text: &str) -> Result<()> {
    static LAST: AtomicU32 = AtomicU32::new(0);
    let server = Proxy::new(bus().await?, NAME, "/org/freedesktop/Notifications", NAME).await?;
    let last = LAST.swap(0, Ordering::Relaxed);
    if text.is_empty() {
        return if last == 0 { Ok(()) } else { server.call("CloseNotification", &last).await };
    }
    let hints = HashMap::from([("desktop-entry", Variant::from(CENTER))]);
    let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let id: u32 = server.call("Notify", &("stoop", last, "", title, text, [""; 0].as_slice(), hints, -1i32)).await?;
    LAST.store(id, Ordering::Relaxed);
    Ok(())
}
