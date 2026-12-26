//! Which part of the desktop a session shows: the screen that was picked, a certain one, all of them or one window.
//!
//! The portal alone decides what is shared, the daemon can only compare. If something else comes back than what was
//! asked for, the session does not start. A whole screen instead of one window would show far too much.

use std::collections::HashMap;

use ashpd::{
    desktop::{
        PersistMode,
        screencast::{CursorMode, SelectSourcesOptions, SourceType, Stream},
    },
    zbus::{Connection, OwnedVariant, Proxy},
};
use serde::Deserialize;
#[cfg(feature = "capture")]
use serde_json::{Value, json};

use crate::rpc::Error;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Choice {
    /// Whatever screen the user picks
    #[default]
    Any,
    /// Counted from 1, from left to right and then from top to bottom
    Monitor(u32),
    All,
    Window,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
pub enum Monitor {
    Number(u32),
    Word(Word),
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Word {
    All,
}

impl Choice {
    pub fn new(monitor: Option<Monitor>, is_window: bool) -> Result<Self, Error> {
        match (monitor, is_window) {
            (None, false) => Ok(Self::Any),
            (None, true) => Ok(Self::Window),
            (Some(_), true) => Err(Error::new(-32602, "monitor and window exclude each other")),
            (Some(Monitor::Word(Word::All)), false) => Ok(Self::All),
            (Some(Monitor::Number(0)), false) => Err(Error::new(-32602, "monitors are counted from 1")),
            (Some(Monitor::Number(number)), false) => Ok(Self::Monitor(number)),
        }
    }

    /// Where the permission for this choice is saved. One for another choice would skip the dialog and share the wrong
    /// thing. A window is asked for every time, its permission would not fit to the next one.
    pub fn token(self, base: &str) -> Option<String> {
        match self {
            Self::Any => Some(base.into()),
            Self::Monitor(number) => Some(format!("{base}-monitor-{number}")),
            Self::All => Some(format!("{base}-all")),
            Self::Window => None,
        }
    }

    pub fn persist(self) -> PersistMode {
        if self == Self::Window { PersistMode::DoNot } else { PersistMode::ExplicitlyRevoked }
    }

    pub fn sources(self) -> SelectSourcesOptions {
        let kind = if self == Self::Window { SourceType::WINDOW } else { SourceType::MONITOR };
        SelectSourcesOptions::default().set_sources(kind).set_multiple(self == Self::All).set_cursor_mode(CursorMode::EMBEDDED)
    }

    /// Asked before the dialog, so that a wrong number does not bother anyone with it.
    pub async fn wanted(self) -> Result<Option<(i32, i32)>, Error> {
        let Self::Monitor(number) = self else { return Ok(None) };
        let places = monitors().await.map_err(|e| {
            Error::new(Error::PORTAL, format!("GNOME does not say which monitors there are, so none can be chosen by number: {e}"))
        })?;
        let place = places.get(number as usize - 1).copied();
        place.map(Some).ok_or_else(|| Error::new(-32602, format!("There is no monitor {number}. {}", list(&places))))
    }

    /// Compares what was shared with what was asked for. The result is ordered like the screens stand on the desk.
    pub fn check(self, wanted: Option<(i32, i32)>, mut shared: Vec<Shared>) -> Result<Vec<Shared>, Error> {
        let refuse = |why: &str| Err(Error::new(Error::PORTAL, why));
        match self {
            _ if shared.is_empty() => return refuse("GNOME did not share a screen"),
            Self::Window if shared.len() > 1 || shared[0].kind != Some(SourceType::WINDOW) => {
                return refuse(
                    "GNOME did not confirm that only one window is shared, so nothing starts. Without --window it is a whole screen",
                );
            }
            Self::Monitor(number) if shared.len() > 1 || shared[0].place.is_none() || shared[0].place != wanted => {
                let place = wanted.map_or(String::new(), |(x, y)| format!(" (its corner is at {x},{y})"));
                return refuse(&format!("Another screen than monitor {number}{place} was picked in the GNOME dialog, so nothing starts"));
            }
            Self::All if shared.iter().any(|stream| stream.kind == Some(SourceType::WINDOW)) => {
                return refuse("GNOME shared a window instead of the screens, so nothing starts");
            }
            Self::Any => shared.truncate(1),
            _ => {}
        }
        shared.sort_by_key(|stream| stream.place);
        Ok(shared)
    }
}

/// A picture stream as the portal describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Shared {
    pub node: u32,
    pub mapping: Option<String>,
    kind: Option<SourceType>,
    /// On the desktop in logical pixels
    place: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
}

impl From<&Stream> for Shared {
    fn from(stream: &Stream) -> Self {
        Self {
            node: stream.pipe_wire_node_id(),
            mapping: stream.mapping_id().map(str::to_owned),
            kind: stream.source_type(),
            place: stream.position(),
            size: stream.size(),
        }
    }
}

#[cfg(feature = "capture")]
impl Shared {
    /// Its area in the screenshot and, if known, on the desktop.
    pub fn info(&self, (left, width, height): (u32, u32, u32)) -> Value {
        let desktop = self.place.zip(self.size).filter(|_| self.kind != Some(SourceType::WINDOW));
        let desktop = desktop.map(|((x, y), (width, height))| json!({ "x": x, "y": y, "width": width, "height": height }));
        json!({ "x": left, "width": width, "height": height, "desktop": desktop })
    }
}

fn list(places: &[(i32, i32)]) -> String {
    let all: Vec<_> = places.iter().enumerate().map(|(n, (x, y))| format!("{} at {x},{y}", n + 1)).collect();
    format!("There are: {}", all.join(", "))
}

/// The upper left corners of all monitors in their order. Mirrored ones count as one.
async fn monitors() -> ashpd::zbus::Result<Vec<(i32, i32)>> {
    type Id = (String, String, String, String);
    type Mode = (String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedVariant>);
    type Physical = (Id, Vec<Mode>, HashMap<String, OwnedVariant>);
    type Logical = (i32, i32, f64, u32, bool, Vec<Id>, HashMap<String, OwnedVariant>);
    type State = (u32, Vec<Physical>, Vec<Logical>, HashMap<String, OwnedVariant>);
    let bus = Connection::session().await?;
    let name = "org.gnome.Mutter.DisplayConfig";
    let display = Proxy::new(&bus, name, "/org/gnome/Mutter/DisplayConfig", name).await?;
    let (_, _, logical, _): State = display.call("GetCurrentState", &()).await?;
    let mut places: Vec<_> = logical.iter().map(|monitor| (monitor.0, monitor.1)).collect();
    places.sort();
    Ok(places)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(node: u32, kind: Option<SourceType>, place: Option<(i32, i32)>) -> Shared {
        Shared { node, mapping: None, kind, place, size: Some((1920, 1080)) }
    }

    #[test]
    fn only_what_was_asked_for_starts() {
        let screen = |node, x| stream(node, Some(SourceType::MONITOR), Some((x, 0)));
        let window = || stream(9, Some(SourceType::WINDOW), None);
        let nodes =
            |choice: Choice, wanted, shared| choice.check(wanted, shared).map(|all| all.iter().map(|s| s.node).collect::<Vec<_>>()).ok();
        // The default stays as it always was: the first screen, whatever GNOME says about it.
        assert_eq!(nodes(Choice::Any, None, vec![stream(4, None, None), screen(5, 0)]), Some(vec![4]));
        assert_eq!(nodes(Choice::Any, None, vec![]), None);
        // One window or nothing. If GNOME leaves open what it is, that is not enough.
        assert_eq!(nodes(Choice::Window, None, vec![window()]), Some(vec![9]));
        for shared in [vec![], vec![screen(1, 0)], vec![stream(1, None, None)], vec![window(), window()], vec![window(), screen(1, 0)]] {
            assert_eq!(nodes(Choice::Window, None, shared.clone()), None, "{shared:?}");
        }
        // A certain monitor
        let second = Some((1920, 0));
        assert_eq!(nodes(Choice::Monitor(2), second, vec![screen(3, 1920)]), Some(vec![3]));
        for shared in [vec![screen(3, 0)], vec![stream(3, None, None)], vec![window()], vec![screen(3, 1920), screen(4, 0)]] {
            assert_eq!(nodes(Choice::Monitor(2), second, shared.clone()), None, "{shared:?}");
        }
        // All of them, from left to right
        assert_eq!(nodes(Choice::All, None, vec![screen(3, 1920), screen(4, 0)]), Some(vec![4, 3]));
        assert_eq!(nodes(Choice::All, None, vec![screen(3, 1920), window()]), None);
    }

    #[test]
    fn choices_do_not_share_their_permission() {
        let number = |n| Some(Monitor::Number(n));
        let all = Some(Monitor::Word(Word::All));
        assert_eq!(Choice::new(None, false).unwrap(), Choice::Any);
        assert_eq!(Choice::new(number(2), false).unwrap(), Choice::Monitor(2));
        assert!(Choice::new(number(0), false).is_err() && Choice::new(number(1), true).is_err() && Choice::new(all, true).is_err());
        let tokens =
            [Choice::Any, Choice::Monitor(1), Choice::Monitor(2), Choice::All, Choice::Window].map(|choice| choice.token("control"));
        assert_eq!(
            tokens.each_ref().map(Option::as_deref),
            [Some("control"), Some("control-monitor-1"), Some("control-monitor-2"), Some("control-all"), None]
        );
        assert!(matches!(Choice::Window.persist(), PersistMode::DoNot));
        for (text, ok) in [("1", true), ("\"all\"", true), ("\"both\"", false), ("-1", false), ("1.5", false)] {
            assert_eq!(serde_json::from_str::<Monitor>(text).is_ok(), ok, "{text}");
        }
    }
}
