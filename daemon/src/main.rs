//! Local service through which the agent sees the screen and operates mouse and keyboard.
//! A Unix socket for the same user only, no network.

#[cfg(feature = "capture")]
mod capture;
#[cfg(feature = "input")]
mod clipboard;
#[cfg(all(feature = "capture", feature = "input"))]
mod confirm;
#[cfg(feature = "input")]
mod guard;
#[cfg(feature = "input")]
mod input;
mod kill;
mod rpc;
mod session;
mod source;
mod token;

use std::{
    env,
    fs::{self, DirBuilder, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    process::ExitCode,
    sync::LazyLock,
    time::Instant,
};

use tokio::{
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
};

use session::Daemon;

#[cfg(feature = "atspi")]
compile_error!("The feature `atspi` is not implemented. On Wayland the positions were wrong and slow to read, see the README.");
#[cfg(feature = "overlay")]
compile_error!("The feature `overlay` is reserved and not implemented yet.");
#[cfg(not(any(feature = "capture", feature = "input")))]
compile_error!("At least one of the features `capture` and `input` must be enabled.");

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Log to stderr, with seconds since start. The text is built before the timestamp, because
/// some callers only compute it when logging.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        let text = format!($($arg)*);
        eprintln!("[{:9.3}] {text}", $crate::START.elapsed().as_secs_f64());
    }};
}

const HELP: &str = "stoopd: the local daemon of stoop. It captures the screen and operates mouse and keyboard.

Usage: stoopd [option]

Without an option it runs until SIGTERM and listens on $XDG_RUNTIME_DIR/stoopd/daemon.sock,
only for the same user. You rarely have to start it, stoop and stoop-ui do that.

Options:
  -h, --help      show this help
  -V, --version   show the version

Signals:
  SIGUSR1         kill switch: stop all input at once and lock the daemon

Agent in the terminal: stoop --help. Control center: stoop-ui --help";

fn main() -> ExitCode {
    LazyLock::force(&START);
    let mut args = env::args_os().skip(1);
    let failed = match args.next() {
        None => serve().err().map(|e| e.to_string()),
        Some(arg) if args.len() > 0 => Some(format!("Too many arguments after {}.\nRun \"stoopd --help\" for all options.", arg.display())),
        Some(arg) if arg == "--version" || arg == "-V" => {
            println!("stoopd {}", env!("CARGO_PKG_VERSION"));
            None
        }
        Some(arg) if arg == "--help" || arg == "-h" => {
            println!("{HELP}");
            None
        }
        Some(arg) => Some(format!("Unknown option {}.\nRun \"stoopd --help\" for all options.", arg.display())),
    };
    failed.map_or(ExitCode::SUCCESS, |why| {
        eprintln!("{why}");
        ExitCode::FAILURE
    })
}

#[tokio::main(worker_threads = 2)]
async fn serve() -> io::Result<()> {
    let (listener, path) = listen().await?;
    log!("stoopd {} is listening on {}", env!("CARGO_PKG_VERSION"), path.display());

    let daemon = Daemon::new();
    let me = rustix::process::getuid().as_raw();
    let mut usr1 = signal(SignalKind::user_defined1())?;
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    let reason = loop {
        tokio::select! {
            _ = usr1.recv() => daemon.kill.trigger("SIGUSR1"),
            _ = term.recv() => break "SIGTERM",
            _ = int.recv() => break "SIGINT",
            client = listener.accept() => {
                let (stream, _) = client?;
                if stream.peer_cred()?.uid() != me {
                    log!("Rejected a connection from another user");
                    continue;
                }
                tokio::spawn(rpc::serve(stream, daemon.clone()));
            }
        }
    };
    let _ = daemon.kill_now(reason).await;
    let _ = fs::remove_file(&path);
    // Do not wait for hanging threads: the session is closed, and Mutter cleans up the rest.
    std::process::exit(0)
}

async fn listen() -> io::Result<(UnixListener, PathBuf)> {
    let runtime = env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let dir = PathBuf::from(runtime).join("stoopd");
    if let Err(e) = DirBuilder::new().mode(0o700).create(&dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other(format!("{} is not private to you", dir.display())));
    }
    let path = dir.join("daemon.sock");
    match UnixStream::connect(&path).await {
        Ok(_) => return Err(io::Error::new(io::ErrorKind::AddrInUse, "stoopd is already running")),
        // Remnant of a crashed daemon.
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(&path)?,
        Err(_) => {}
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    Ok((listener, path))
}
