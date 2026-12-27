use std::process::ExitCode;

const HELP: &str = "stoop-ui: the control center for stoop, a computer-use agent for GNOME Wayland

Usage: stoop-ui [command]

Without a command it opens the control center.

Commands:
  install         add stoop to your app grid
  uninstall       remove it from there

Options:
  -h, --help      show this help
  -V, --version   show the version

Agent in the terminal: stoop --help. Daemon behind both: stoopd --help";

fn main() -> ExitCode {
    let result = match std::env::args().nth(1).as_deref() {
        None => stoop_ui::app::run().map_err(|e| e.to_string()),
        // Only the control center itself starts this.
        Some("orb") => {
            let at: Vec<i32> = std::env::args().skip(2).filter_map(|number| number.parse().ok()).collect();
            stoop_ui::floating::run(at.try_into().ok().map(|[x, y]: [i32; 2]| (x, y))).map_err(|e| e.to_string())
        }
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
        Some(other) => Err(format!("Unknown command or option {other}.\nRun \"stoop-ui --help\" for all options.")),
    };
    result.map_or_else(
        |why| {
            eprintln!("{why}");
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}
