//! Rückfrage beim Menschen: eine GNOME-Meldung mit den Knöpfen „Erlauben“ und „Ablehnen“.
//!
//! Anders als ein Dialogfenster nimmt sie dem Fenster darunter den Fokus nicht weg. `notify-send`
//! scheidet aus: Ubuntus AppArmor-Profil lässt es nicht nach Knöpfen fragen, sie fehlen dann.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU32, Ordering},
};

use ashpd::zbus::{Connection, Proxy, Result, Variant};
use futures_util::StreamExt;

const NAME: &str = "org.freedesktop.Notifications";
/// Die App-ID des Control Centers, passend zu seinem Starter in der App-Übersicht
const CENTER: &str = "io.github.kingpinisroot.stoop";

/// Nur ein Klick auf „Erlauben“ gilt als Ja. Endet vorher `stop`, verschwindet die Meldung wieder.
pub async fn ask(title: &str, text: &str, stop: impl Future<Output = ()>) -> Result<bool> {
    let bus = Connection::session().await?;
    let server = Proxy::new(&bus, NAME, "/org/freedesktop/Notifications", NAME).await?;
    // Ein gemeinsamer Strom hält die Reihenfolge: Auf den Klick folgt sofort das Schließen.
    let mut signals = server.receive_all_signals().await?;
    // Kein `desktop-entry`: GNOME hielte den Klick sonst für einen App-Start und nähme dem Fenster den Fokus.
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
        answer = answer => answer,
        _ = stop => {
            server.call::<_, _, ()>("CloseNotification", &id).await?;
            Ok(false)
        }
    }
}

/// Zeigt eine Meldung ohne Knöpfe, ein Klick darauf holt das Control Center nach vorn. Eine neue ersetzt die alte, ein
/// leerer Text nimmt sie weg.
pub async fn show(title: &str, text: &str) -> Result<()> {
    // GNOME räumt eine Meldung ab, sobald die Verbindung ihres Absenders endet.
    static BUS: tokio::sync::OnceCell<Connection> = tokio::sync::OnceCell::const_new();
    static LAST: AtomicU32 = AtomicU32::new(0);
    let bus = BUS.get_or_try_init(Connection::session).await?;
    let server = Proxy::new(bus, NAME, "/org/freedesktop/Notifications", NAME).await?;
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
