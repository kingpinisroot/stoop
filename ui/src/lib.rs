//! stoop-ui: das Control Center für stoopd.
//!
//! Es steuert den Desktop nie selbst. Aufgaben erledigt der Agent (`stoop --json`), und jede Eingabe läuft über
//! stoopd mit seinen Rückfragen, dem Not-Aus und den Sperren. Fällt dieses Programm aus, gilt das alles weiter.

pub mod agent;
pub mod app;
pub mod launcher;
pub mod models;
pub mod orb;
pub mod settings;
pub mod stoopd;
pub mod theme;
mod view;
pub mod voice;
