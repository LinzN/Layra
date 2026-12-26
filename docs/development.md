# Development

## Build and test

Layra needs a current stable Rust toolchain (1.92 or newer).

```bash
cargo build --release   # target/release/layra
cargo test
cargo install cargo-deb && cargo deb   # target/debian/layra_<version>_amd64.deb
```

The same tests run against PostgreSQL with:

```bash
LAYRA_TEST_PG="host=localhost user=postgres password=postgres dbname=postgres" cargo test
```

`LAYRA_EBAY_API` and `LAYRA_ETSY_API` point the marketplace connections at a mock server.

The web UI is a single file, `static/index.html`, and is compiled into the binary. Rebuild after changing it.

## Project structure

```
src/          server, one module per topic (each file starts with a short description)
  main.rs       entry point and command line
  web.rs        HTTP API and embedded UI
  tracker.rs    MQTT client, print tracking, spool assignment
  db.rs, sql.rs schema, queries, SQLite and PostgreSQL
  calc.rs       cost model
  orders.rs     orders, positions, invoices
  workflow.rs   steps of an order and the to-do list
  pdf/          PDF writer
static/       web UI, login page, icons, font
docs/         manual, API reference, technical notes
packaging/    systemd unit, default configuration, Debian and APT files
scripts/      release script
```

## Release

Run the **Release** workflow under *Actions*. Leave the version empty to release the version in `Cargo.toml` (or the
next patch version if it is already tagged), or enter `X.Y.Z`. The workflow sets the version, commits and tags it and
starts the **Build** workflow, which publishes the GitHub release and the packages for the `stable` suite of the APT
repository. Every push to `main` goes to the `dev` suite. `scripts/release.sh X.Y.Z` does the same locally.

The APT job needs the repository secrets `APT_HOST` (user@host), `APT_SSH_KEY`, `APT_KNOWN_HOSTS`, `APT_REPO`
(reprepro directory) and optionally `APT_PORT`. Without them the job is skipped. More in
[packaging/apt](../packaging/apt/README.md).
