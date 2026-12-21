//! `sipring` starts the server, `sipring healthcheck` asks a running one.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::ExitCode;
use std::time::Duration;

use sipring::{App, Settings, router};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info};

fn main() -> ExitCode {
    let settings = match Settings::from_env(|name| std::env::var(name).ok()) {
        Ok(settings) => settings,
        Err(e) => {
            eprintln!("sipring: {e}");
            return ExitCode::from(2);
        }
    };
    let result = match std::env::args().nth(1).as_deref() {
        None => serve(settings),
        Some("healthcheck") => healthcheck(&settings),
        Some("--version") => {
            println!("sipring {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(_) => {
            eprintln!("Usage: sipring [healthcheck | --version]");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = result {
        eprintln!("sipring: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[tokio::main]
async fn serve(settings: Settings) -> std::io::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(settings.log_level)
        .with_target(false)
        .init();
    let address = format!("{}:{}", settings.host, settings.port);
    info!(
        "SIPring {} starting, data dir: {}",
        env!("CARGO_PKG_VERSION"),
        settings.data_dir.display()
    );
    let app = App::new(settings);
    if let Err(e) = app.events.prune() {
        error!("Can't use the data dir: {e}");
    }
    let listener = TcpListener::bind(&address).await?;
    info!("Listening on http://{address}");

    let (mut term, mut int) = (
        signal(SignalKind::terminate())?,
        signal(SignalKind::interrupt())?,
    );
    let (stop, stopping) = tokio::sync::oneshot::channel::<()>();
    let service = router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let server = axum::serve(listener, service).with_graceful_shutdown(async {
        let _ = stopping.await;
    });
    let server = tokio::spawn(server.into_future());
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    info!("SIPring shutting down");
    // Docker waits 10 seconds before it kills the container
    app.rings.shutdown(Duration::from_secs(6)).await;
    let _ = stop.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
    Ok(())
}

fn healthcheck(settings: &Settings) -> std::io::Result<()> {
    let host = match settings.host.as_str() {
        "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "[::1]",
        host => host,
    };
    let mut stream = TcpStream::connect(format!("{host}:{}", settings.port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    if answer.starts_with("HTTP/1.1 200") {
        return Ok(());
    }
    Err(std::io::Error::other(format!(
        "unhealthy: {}",
        answer.lines().next().unwrap_or_default()
    )))
}
