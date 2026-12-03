//! `serve --watch` (DEV-SFR-83): runs `serve` as a child process, polls the
//! project's files and, after a change and a successful `cargo build`,
//! restarts the child on the new binary. A failed build leaves the running
//! server alone. Polling the modification times keeps it free of a file
//! notification dependency.

use std::{
    future::Future,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::{Duration, SystemTime},
};

use tokio::{
    process::{Child, Command as Process},
    time::{sleep, timeout},
};

use crate::{CommandError, DRAIN_TIMEOUT};

/// How often `serve --watch` reads the modification times.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// What `serve --watch` watches, relative to the project directory.
const WATCHED: &[&str] = &[
    "src",
    "config",
    "templates",
    "migrations",
    "build.rs",
    "Cargo.toml",
];

/// Every watched file with its modification time and length, sorted by
/// path. Hidden files and names ending in `~` (editor swap and backup
/// files) are left out: an open editor would otherwise restart the server.
type Snapshot = Vec<(PathBuf, SystemTime, u64)>;

fn snapshot(root: &Path) -> Snapshot {
    fn visit(path: &Path, files: &mut Snapshot) {
        let Ok(metadata) = path.metadata() else {
            return;
        };
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.') && !name.ends_with('~') {
                    visit(&entry.path(), files);
                }
            }
        } else if let Ok(modified) = metadata.modified() {
            files.push((path.to_owned(), modified, metadata.len()));
        }
    }
    let mut files = Snapshot::new();
    for watched in WATCHED {
        visit(&root.join(watched), &mut files);
    }
    files.sort();
    files
}

/// Resolves when `server` exits, never when there is none.
async fn exited(server: &mut Option<Child>) -> io::Result<ExitStatus> {
    match server {
        Some(child) => child.wait().await,
        None => std::future::pending().await,
    }
}

fn say(line: &str) {
    // A closed stderr must not stop the watcher: the lines are a courtesy.
    let _ = writeln!(io::stderr(), "{line}");
}

/// Supervises `serve --listen <listen>` until `shutdown` resolves.
///
/// The project directory is `CARGO_MANIFEST_DIR`, which `cargo run` sets,
/// else the current directory; cargo is `$CARGO`, else `cargo` on the
/// `PATH`. The rebuild is `cargo build --bin <this binary>`, with
/// `--release` when this binary is a release build.
///
/// A restart kills the old server: requests in flight are cut, which is
/// fine in development. On shutdown the server gets [`DRAIN_TIMEOUT`] and a
/// second to stop on its own (Ctrl-C in a terminal reaches it too) before it
/// is killed.
pub(crate) async fn watch(
    listen: SocketAddr,
    shutdown: impl Future<Output = ()>,
) -> Result<(), CommandError> {
    // Read once: on Linux the path of a replaced executable gets " (deleted)".
    let exe = std::env::current_exe()?;
    let root = match std::env::var_os("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => std::env::current_dir()?,
    };
    let mut build = Process::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    build.arg("build").current_dir(&root);
    if let Some(bin) = exe.file_stem() {
        build.arg("--bin").arg(bin);
    }
    if exe.parent().and_then(Path::file_name) == Some("release".as_ref()) {
        build.arg("--release");
    }
    let start = || {
        Process::new(&exe)
            .args(["serve", "--listen", &listen.to_string()])
            .kill_on_drop(true)
            .spawn()
    };

    let mut seen = snapshot(&root);
    let mut server = Some(start()?);
    say(&format!(
        "Watching {} in {} for changes",
        WATCHED.join(", "),
        root.display()
    ));
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            status = exited(&mut server) => {
                server = None;
                say(&format!("Server stopped ({}), waiting for a change", status?));
                continue;
            }
            () = sleep(POLL_INTERVAL) => {}
        }
        if snapshot(&root) == seen {
            continue;
        }
        // Editors save in several writes: build once the files stop moving.
        loop {
            sleep(POLL_INTERVAL).await;
            let next = snapshot(&root);
            if next == seen {
                break;
            }
            seen = next;
        }
        say("Change detected, building");
        if !build.status().await?.success() {
            say("Build failed, still serving the previous build");
            continue;
        }
        if let Some(mut old) = server.take() {
            old.kill().await?;
        }
        server = Some(start()?);
    }
    if let Some(mut server) = server
        && timeout(DRAIN_TIMEOUT + Duration::from_secs(1), server.wait())
            .await
            .is_err()
    {
        server.kill().await?;
    }
    Ok(())
}
