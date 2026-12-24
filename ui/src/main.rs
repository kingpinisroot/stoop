use std::process::ExitCode;

const HELP: &str = "The control center for stoop, the computer-use agent for GNOME Wayland.

Usage: stoop-ui              open the control center
       stoop-ui install      add stoop to your app grid
       stoop-ui uninstall    remove it from there
       stoop-ui --version";

fn main() -> ExitCode {
    let result = match std::env::args().nth(1).as_deref() {
        None => stoop_ui::app::run().map_err(|e| e.to_string()),
        Some("install") => stoop_ui::launcher::install().map_err(|e| e.to_string()),
        Some("uninstall") => stoop_ui::launcher::uninstall().map_err(|e| e.to_string()),
        Some("--version" | "-V") => {
            println!("stoop-ui {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some(other) => Err(format!("Unknown option: {other}\n\n{HELP}")),
    };
    result.map_or_else(
        |why| {
            eprintln!("{why}");
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}
