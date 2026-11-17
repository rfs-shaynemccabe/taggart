//! `taggart-hub`: serves many stores over HTTP. `taggart-hub taggartd ...`
//! is `taggartd`, for a hub that runs its stores' daemons from its own
//! binary.

use std::process::ExitCode;
use std::sync::Arc;

use taggart_hub::config::{Config, USAGE};
use taggart_hub::{router, Hub};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    if args.peek().map(String::as_str) == Some("taggartd") {
        args.next();
        return taggart_daemon::run_with(args);
    }
    let config = match Config::parse(args) {
        Ok(c) => c,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("taggart-hub: {e}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("taggart-hub: {e}");
            return ExitCode::FAILURE;
        }
    };
    let hub = match Hub::open(config, runtime.handle()) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("taggart-hub: {e}");
            return ExitCode::FAILURE;
        }
    };
    let served = runtime.block_on(serve(hub.clone()));
    eprintln!("taggart-hub: stopping every store");
    hub.shutdown();
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("taggart-hub: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(hub: Arc<Hub>) -> Result<(), String> {
    let listen = hub.config.listen;
    let listener = tokio::net::TcpListener::bind(listen).await.map_err(|e| format!("{listen}: {e}"))?;
    let mode = if hub.config.dev { " in dev mode (X-Taggart-Dev-Principal names the caller)" } else { "" };
    println!("taggart-hub {}: serving on http://{}{mode}", env!("CARGO_PKG_VERSION"), listener.local_addr().map_err(|e| e.to_string())?);
    let repinner = hub.clone();
    tokio::task::spawn_blocking(move || repinner.repin());
    let sweeper = hub.clone();
    tokio::spawn(async move {
        let every = sweeper.sweep_every();
        loop {
            tokio::time::sleep(every).await;
            let hub = sweeper.clone();
            let _ = tokio::task::spawn_blocking(move || hub.sweep()).await;
        }
    });
    axum::serve(listener, router(hub)).with_graceful_shutdown(stopped()).await.map_err(|e| e.to_string())
}

/// SIGTERM or SIGINT.
async fn stopped() {
    use tokio::signal::unix::{signal, SignalKind};
    match (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) {
        (Ok(mut term), Ok(mut int)) => {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
        }
        _ => std::future::pending().await,
    }
}
