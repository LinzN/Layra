//! Layra – filament inventory and print cost tracking for Snapmaker U1 printers.
//!
//! Reads printer state and events from snapmaker2mqtt, books the used filament
//! on the spools in the inventory and serves a web UI.

mod ai;
mod anker;
mod article_prints;
mod article_requests;
mod backup;
mod auth;
mod calc;
mod colors;
mod config;
mod customer_mails;
mod db;
mod discounts;
mod dryers;
mod ebay;
mod ebay_coupons;
mod ebay_deletion;
mod ebay_orders;
mod ebay_products;
mod etsy;
mod etsy_orders;
mod etsy_products;
mod filament_types;
mod finance;
mod guard;
mod imap;
mod inbox;
mod inventory;
mod invoice;
mod invoice_mail;
mod item_calc;
mod job_split;
mod labels;
mod letter;
mod library;
mod mail;
mod order_notice;
mod orders;
mod packaging;
mod parcel;
mod pictures;
mod preview;
mod pdf;
mod power_stats;
mod quotes;
mod recolor;
mod reminder;
mod reset;
mod retention;
mod ship_labels;
mod shipping;
mod shop;
mod shop_articles;
mod shop_colors;
mod slicer;
mod spool_notice;
mod sql;
mod status;
mod taxonomy;
mod throughput;
mod tracker;
mod two_factor;
mod variants;
mod web;
mod workflow;
mod zip;

use std::path::PathBuf;
use std::sync::Arc;

fn usage() -> ! {
    eprintln!(
        "Layra {}\n\nUsage: layra [--config FILE] [--set-password USER] [--reset-2fa USER] [--update-config]\n\n  --config FILE         config file (default: config.yml, created if missing)\n  --set-password USER   set (or create) a login, reads the password from stdin, then exits\n  --reset-2fa USER      switch two-factor authentication off (phone and recovery codes lost), then exits\n  --update-config       add entries missing in the config file (after an update), then exit\n  --version             print version",
        env!("CARGO_PKG_VERSION")
    );
    std::process::exit(2);
}

fn user_named(db: &db::Db, name: &str) -> Option<auth::User> {
    db.users().unwrap_or_default().into_iter().find(|u| u.username.eq_ignore_ascii_case(name))
}

/// Result of a command like `--set-password`.
fn finish(r: Result<String, String>) {
    match r {
        Ok(m) => println!("{m}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut config_path = PathBuf::from("config.yml");
    let mut set_password: Option<String> = None;
    let mut reset_2fa: Option<String> = None;
    let mut update_config = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--config" | "-c" => config_path = args.next().map(PathBuf::from).unwrap_or_else(|| usage()),
            "--set-password" => set_password = Some(args.next().unwrap_or_else(|| usage())),
            "--reset-2fa" => reset_2fa = Some(args.next().unwrap_or_else(|| usage())),
            "--update-config" => update_config = true,
            "--version" | "-V" => {
                println!("layra {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            _ => usage(),
        }
    }

    if update_config {
        match config::Config::update_file(&config_path) {
            Ok(a) if a.is_empty() => println!("{}: vollständig", config_path.display()),
            Ok(a) => println!("{}: ergänzt um {}", config_path.display(), a.join(", ")),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    let cfg = match config::Config::load_or_create(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let opened = if cfg.postgres.trim().is_empty() {
        db::Db::open(&cfg.database).map_err(|e| format!("cannot open database {}: {e}", cfg.database))
    } else {
        db::Db::open_postgres(cfg.postgres.trim(), Some(&cfg.database))
    };
    let db = match opened {
        Ok(d) => Arc::new(d),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    if let Some(user) = set_password {
        // forgotten password: `echo 'neues-passwort' | layra --config … --set-password niklas`
        let mut pw = String::new();
        if std::io::stdin().read_line(&mut pw).is_err() || pw.trim().is_empty() {
            eprintln!("Passwort auf stdin erwartet");
            std::process::exit(2);
        }
        let pw = pw.trim_end_matches(['\r', '\n']);
        return finish(match user_named(&db, &user) {
            Some(u) => db.set_password(u.id, pw).map(|_| {
                db.delete_sessions(u.id, None);
                format!("Passwort von {} geändert", u.username)
            }),
            None => db.create_user(&user, pw).map(|_| format!("Benutzer {user} angelegt")),
        });
    }
    if let Some(user) = reset_2fa {
        return finish(match user_named(&db, &user) {
            Some(u) => db.disable_two_factor(u.id).map(|_| format!("Zwei-Faktor-Anmeldung von {} ausgeschaltet", u.username)),
            None => Err(format!("Den Benutzer {user} gibt es nicht")),
        });
    }
    status::started();
    backup::init(&cfg.database);
    let live: tracker::Live = Default::default();
    if let Err(e) = workflow::since(&db) {
        tracing::warn!("Abläufe älterer Aufträge: {e}");
    }

    let meters_changed = Arc::new(tokio::sync::Notify::new());
    tokio::spawn(ebay_orders::run(db.clone()));
    tokio::spawn(etsy_orders::run(db.clone()));
    tokio::spawn(invoice_mail::run(db.clone()));
    tokio::spawn(customer_mails::run(db.clone()));
    tokio::spawn(order_notice::run(db.clone()));
    tokio::spawn(spool_notice::run(db.clone()));
    tokio::spawn(inbox::run(db.clone()));
    tokio::spawn(quotes::run(db.clone()));
    tokio::spawn(reminder::run(db.clone()));
    tokio::spawn(retention::run(db.clone()));
    tokio::spawn(backup::scheduler(db.clone()));
    tokio::spawn(library::redraw_previews(db.clone()));
    tokio::spawn(parcel::run(db.clone()));
    tokio::spawn(dryers::scheduler(db.clone()));
    tokio::spawn(tracker::run(cfg.mqtt.clone(), cfg.eufymake.clone(), db.clone(), live.clone(), meters_changed.clone()));

    db.migrate_auth(&cfg.web.username, &cfg.web.password);
    if !db.has_users() {
        tracing::warn!("Noch kein Benutzer: öffne die Weboberfläche und lege das Admin-Konto an");
    }
    let proxies = Arc::new(guard::proxies(&cfg.web.trusted_proxies));
    let app = web::router(web::AppState { db, live, meters_changed, proxies });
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
    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown).await {
        eprintln!("server error: {e}");
    }
}
