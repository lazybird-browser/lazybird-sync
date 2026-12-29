mod api;
mod store;

use std::{
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail};

use crate::{api::Server, store::Store};

const USAGE: &str = "\
Usage:
  lazybird-sync                  Run the server
  lazybird-sync backup <file>    Write a copy of the database to a new file

Environment variables:
  DATABASE                 The database file (default: lazybird-sync.db)
  LISTEN                   The address and port (default: 127.0.0.1:8675)
  SIGNUPS                  'on' or 'off'. 'off' refuses new accounts (default: on)
  HISTORY_RETENTION_DAYS   Deletes history that is older. 0 keeps all history (default: 1825)";

fn setting(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_owned())
}

/// In seconds since 1970.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

fn main() -> Result<()> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let database = PathBuf::from(setting("DATABASE", "lazybird-sync.db"));
    match arguments.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => serve(database),
        ["backup", to] => {
            // SQLite would make an empty database, and the backup would look good.
            if !database.exists() {
                bail!("there is no database at {}", database.display());
            }
            Store::open(&database)?.backup(to.as_ref())
        }
        ["help" | "--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("unknown arguments\n\n{USAGE}"),
    }
}

#[tokio::main(worker_threads = 2)]
async fn serve(database: PathBuf) -> Result<()> {
    let signups = match setting("SIGNUPS", "on").as_str() {
        "on" => true,
        "off" => false,
        other => bail!("SIGNUPS must be 'on' or 'off', not '{other}'"),
    };
    let history_retention_days = setting("HISTORY_RETENTION_DAYS", "1825")
        .parse()
        .context("HISTORY_RETENTION_DAYS must be a number of days")?;
    let store = Store::open(&database)
        .with_context(|| format!("unable to open the database {}", database.display()))?;
    let server = Server {
        store: Arc::new(Mutex::new(store)),
        signups,
        history_retention_days,
    };

    tokio::spawn({
        let server = server.clone();
        async move {
            loop {
                server.expire_history();
                tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
            }
        }
    });

    let address = setting("LISTEN", "127.0.0.1:8675");
    let listener = tokio::net::TcpListener::bind(&address)
        .await
        .with_context(|| format!("unable to listen on {address}"))?;
    println!("Lazybird Sync listens on http://{}", listener.local_addr()?);
    axum::serve(listener, api::router(server))
        .with_graceful_shutdown(stop_signal())
        .await?;
    Ok(())
}

/// Docker stops a container with SIGTERM.
async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate()).expect("the signal handler installs");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
