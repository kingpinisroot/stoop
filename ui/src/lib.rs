//! stoop-ui: the control center for stoopd.
//!
//! It never controls the desktop itself. The agent (`stoop --worker`) does tasks, and every input goes through
//! stoopd with its approval prompts, the kill switch and the locks. If this program fails, all of that still applies.

pub mod agent;
pub mod app;
pub mod env;
pub mod floating;
pub mod launcher;
pub mod management;
pub mod marker;
pub mod models;
pub mod orb;
pub mod providers;
pub mod settings;
pub mod shortcut;
pub mod stoopd;
pub mod theme;
pub mod update;
mod view;
pub mod voice;
pub mod voices;
