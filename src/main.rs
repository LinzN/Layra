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
mod description;
mod discounts;
mod dryers;
mod ebay;
mod ebay_coupons;
mod ebay_deletion;
mod ebay_orders;
mod ebay_products;
mod ebay_switch;
mod etsy;
mod etsy_orders;
mod etsy_products;
mod file_body;
mod filament_types;
mod finance;
mod guard;
mod gzip;
mod holidays;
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
mod many;
mod model_estimate;
mod order_notice;
mod orders;
mod packaging;
mod piece_packaging;
mod parcel;
mod pictures;
mod policies;
mod preview;
mod pdf;
mod power_stats;
mod print_notice;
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
mod tasks;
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
    if let Err(e) = workflow::add_labor(&db) {
        tracing::warn!("Arbeitszeit in älteren Aufträgen: {e}");
    }

    let meters_changed = Arc::new(tokio::sync::Notify::new());
    macro_rules! keep {
        ($name:literal, $run:path) => {
            let db = db.clone();
            tasks::keep($name, move || $run(db.clone()));
        };
    }
    keep!("Abgleich mit eBay", ebay_orders::run);
    keep!("Abgleich mit Etsy", etsy_orders::run);
    keep!("Rechnungen per E-Mail", invoice_mail::run);
    keep!("E-Mails an Kunden", customer_mails::run);
    keep!("Hinweise auf neue Bestellungen", order_notice::run);
    keep!("Hinweise auf leere Spulen", spool_notice::run);
    keep!("Postfach", inbox::run);
    keep!("Angebote nachfassen", quotes::run);
    keep!("Erinnerungen", reminder::run);
    keep!("Alte Daten löschen", retention::run);
    keep!("Backup", backup::scheduler);
    keep!("Vorschaubilder", library::redraw_previews);
    keep!("Modelle vermessen", parcel::run);
    keep!("Trockner", dryers::scheduler);
    {
        let (db, live) = (db.clone(), live.clone());
        tasks::keep("Hinweise auf Drucke", move || print_notice::run(db.clone(), live.clone()));
    }
    {
        let (db, live, meters_changed) = (db.clone(), live.clone(), meters_changed.clone());
        let (mqtt, eufy) = (cfg.mqtt.clone(), cfg.eufymake.clone());
        tasks::keep("Drucker", move || tracker::run(mqtt.clone(), eufy.clone(), db.clone(), live.clone(), meters_changed.clone()));
    }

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
    let (stop, stopping) = tokio::sync::oneshot::channel();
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
        let _ = stop.send(());
    };
    // requests that go on for too long do not hold up the stop
    let too_long = async {
        if stopping.await.is_err() {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    };
    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::select! {
        r = axum::serve(listener, app).with_graceful_shutdown(shutdown) => {
            if let Err(e) = r {
                eprintln!("server error: {e}");
            }
        }
        _ = too_long => {}
    }
    tasks::finish(std::time::Duration::from_secs(20)).await;
}
