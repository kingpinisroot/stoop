//! Lokaler Dienst, über den der Agent den Bildschirm sieht und Maus und Tastatur bedient.
//! Ein Unix-Socket nur für denselben Nutzer, kein Netzwerk.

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
mod token;

use std::{
    env,
    fs::{self, DirBuilder, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::PathBuf,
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

/// Protokoll auf stderr, mit Sekunden seit dem Start. Der Text entsteht vor der Zeitangabe, denn
/// manche Aufrufer berechnen ihn erst beim Loggen.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        let text = format!($($arg)*);
        eprintln!("[{:9.3}] {text}", $crate::START.elapsed().as_secs_f64());
    }};
}

#[tokio::main(worker_threads = 2)]
async fn main() -> io::Result<()> {
    LazyLock::force(&START);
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
    // Nicht auf hängende Threads warten: Die Sitzung ist zu, und Mutter räumt den Rest auf.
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
        // Rest eines abgestürzten Daemons.
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(&path)?,
        Err(_) => {}
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    Ok((listener, path))
}
