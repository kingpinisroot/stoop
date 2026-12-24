//! A shortcut that works in every window. GNOME asks you once, and you can change the keys in its settings.

use ashpd::{
    AppID,
    desktop::{
        ResponseError,
        global_shortcuts::{GlobalShortcuts, NewShortcut},
    },
};
use iced::futures::{SinkExt, Stream, StreamExt, channel::mpsc::Sender};

const ORB: &str = "orb";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The keys as GNOME calls them
    Ready(String),
    Pressed,
    /// You did not want it.
    Declined,
    Failed(String),
}

/// Waits for the shortcut for as long as the stream lives. Until someone presses it, nothing happens here.
pub fn listen() -> impl Stream<Item = Event> + Send + 'static {
    iced::stream::channel(4, async move |mut out: Sender<Event>| {
        let end = match wait(&mut out).await {
            Ok(()) => return,
            Err(ashpd::Error::Response(ResponseError::Cancelled)) => Event::Declined,
            Err(e) => Event::Failed(e.to_string()),
        };
        let _ = out.send(end).await;
    })
}

async fn wait(out: &mut Sender<Event>) -> ashpd::Result<()> {
    // GNOME remembers the answer for this app ID. It needs the launcher that `stoop-ui install` creates.
    ashpd::register_host_app(AppID::try_from(crate::launcher::ID)?).await?;
    let portal = GlobalShortcuts::new().await?;
    let session = portal.create_session(Default::default()).await?;
    let mut presses = portal.receive_activated().await?;
    let wanted = [NewShortcut::new(ORB, "Show or hide the orb").preferred_trigger("LOGO+ALT+o")];
    let bound = portal.bind_shortcuts(&session, &wanted, None, Default::default()).await?.response()?;
    let keys = bound.shortcuts().iter().find(|shortcut| shortcut.id() == ORB).map(|shortcut| shortcut.trigger_description().to_owned());
    let _ = out.send(Event::Ready(keys.as_deref().map(readable).unwrap_or_default())).await;
    while let Some(press) = presses.next().await {
        if press.shortcut_id() == ORB {
            let _ = out.send(Event::Pressed).await;
        }
    }
    Ok(())
}

/// GNOME describes the keys in a sentence in its own language, for example "Drücken Sie <Alt><Super>o".
fn readable(sentence: &str) -> String {
    let keys = sentence.split_whitespace().last().unwrap_or_default().replace('<', "").replace('>', "+");
    match keys.char_indices().last() {
        // A single letter at the end
        Some((at, letter)) if at == 0 || keys[..at].ends_with('+') => format!("{}{}", &keys[..at], letter.to_uppercase()),
        _ => keys,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_readable() {
        assert_eq!(readable("Drücken Sie <Alt><Super>o"), "Alt+Super+O");
        assert_eq!(readable("Press <Control>F9"), "Control+F9");
        assert_eq!(readable(""), "");
    }
}
