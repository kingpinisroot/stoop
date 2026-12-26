//! The program itself, without a display. `install` and `uninstall` are left out on purpose: they change the app grid.

use std::process::{Command, Output};

/// Without a display and a home folder, a control center that starts by mistake ends right away.
fn stoop_ui(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stoop-ui")).args(args).env_clear().output().unwrap()
}

#[test]
fn options_answer_and_end() {
    for flag in ["--version", "-V"] {
        assert_eq!(String::from_utf8(stoop_ui(&[flag]).stdout).unwrap(), concat!("stoop-ui ", env!("CARGO_PKG_VERSION"), "\n"));
    }
    for flag in ["--help", "-h"] {
        let output = stoop_ui(&[flag]);
        assert!(output.status.success() && String::from_utf8(output.stdout).unwrap().contains("Usage: stoop-ui"));
    }
    let output = stoop_ui(&["--nope"]);
    assert!(!output.status.success() && String::from_utf8(output.stderr).unwrap().contains("stoop-ui --help"));
}
