//! The program itself: options answer and end, and nothing unknown starts a daemon by accident.

use std::process::{Command, Output};

/// Without a runtime folder, a daemon that starts by mistake ends right away and touches nothing.
fn stoopd(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stoopd")).args(args).env_clear().output().unwrap()
}

#[test]
fn help_and_version_end_without_a_desktop() {
    for args in [["--version"], ["-V"]] {
        let output = stoopd(&args);
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap(), concat!("stoopd ", env!("CARGO_PKG_VERSION"), "\n"));
    }
    for args in [["--help"], ["-h"]] {
        let output = stoopd(&args);
        assert!(output.status.success() && String::from_utf8(output.stdout).unwrap().contains("Usage: stoopd"));
    }
}

#[test]
fn unknown_options_are_an_error() {
    for args in [&["--verison"][..], &["start"], &[""], &["--version", "x"], &["--help", "--nope"]] {
        let output = stoopd(args);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success() && output.stdout.is_empty() && error.contains("stoopd --help"), "{args:?} {error}");
    }
    // Without any option it is the daemon, which needs a desktop session.
    assert!(String::from_utf8(stoopd(&[]).stderr).unwrap().contains("XDG_RUNTIME_DIR is not set"));
}
