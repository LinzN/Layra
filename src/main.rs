//! Layra – filament inventory and print cost tracking for Snapmaker U1 printers.
//!
//! Reads printer state and events from snapmaker2mqtt, books the used filament
//! on the spools in the inventory and serves a web UI.

mod anker;
mod calc;
mod config;
mod db;
mod ebay;
mod ebay_orders;
mod ebay_products;
mod filament_types;
mod invoice;
mod mail;
mod orders;
mod pdf;
mod shop;
mod tracker;
mod web;

use std::path::PathBuf;
use std::sync::Arc;

fn usage() -> ! {
    eprintln!(
        "Layra {}\n\nUsage: layra [--config FILE]\n\n  --config FILE   config file (default: config.yml, created if missing)\n  --version       print version",
        env!("CARGO_PKG_VERSION")
    );
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut config_path = PathBuf::from("config.yml");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" | "-c" => config_path = args.next().map(PathBuf::from).unwrap_or_else(|| usage()),
            "--version" | "-V" => {
                println!("layra {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => usage(),
        }
    }

    let cfg = match config::Config::load_or_create(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let db = match db::Db::open(&cfg.database) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            eprintln!("cannot open database {}: {e}", cfg.database);
            std::process::exit(1);
        }
    };
    let live: tracker::Live = Default::default();

    let meters_changed = Arc::new(tokio::sync::Notify::new());
    tokio::spawn(ebay_orders::run(db.clone()));
    tokio::spawn(tracker::run(cfg.mqtt.clone(), cfg.eufymake.clone(), db.clone(), live.clone(), meters_changed.clone()));

    let auth = (!cfg.web.password.is_empty()).then(|| (cfg.web.username.clone(), cfg.web.password.clone()));
    let app = web::router(web::AppState { db, live, auth, meters_changed });
    let addr = format!("{}:{}", cfg.web.bind, cfg.web.port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot bind {addr}: {e}");
            std::process::exit(1);
        }
    };
    tracing::info!("Layra {} listening on http://{addr}", env!("CARGO_PKG_VERSION"));
    let shutdown = async {
        #[cfg(unix)]
        {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = term.recv() => {},
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutting down");
    };
    if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown).await {
        eprintln!("server error: {e}");
    }
}
