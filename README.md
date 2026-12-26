# Layra

Self-hosted filament inventory and print cost tracking for **Snapmaker U1** printers. Built for Mirra's PrintLab.

Layra listens to the MQTT topics of [snapmaker2mqtt](https://github.com/LinzN/snapmaker2mqtt), books every
millimetre of filament the printers use on the right spool in your inventory and calculates what each print really
cost. Everything is managed in a web UI (German).

```
Snapmaker U1 ──► snapmaker2mqtt ──► MQTT broker ──► Layra ──► web UI (http://server:8090)
                                                      │
                                                      └── PostgreSQL or SQLite (spools, prints, orders, …)
```

---

## Features

- **Automatic print tracking** – every print is recorded with printer, file, duration, status and the filament used
  per toolhead. Works for multi-color prints and cancelled prints, and survives a restart of Layra.
- **Spool inventory** – add spools with material, variant, vendor, color, net weight and purchase price (several
  identical spools at once). Remaining weight, remaining value and a "low stock" warning are always up to date.
- **eBay listings for custom orders** – an order (e.g. a shop request) is listed as a fixed-price "Reserviert für …"
  listing with quantity 1 via the Sell Inventory API (OAuth authorization code grant, business policies, Media API
  for pictures) and the link goes to the customer by mail. Automatically when the quote is mailed or right when a
  shop request arrives; ended when the order is cancelled; a purchase moves the order to "offen".
- **Login** – own login page with user accounts (Argon2 passwords, 30-day sessions, lockout after 5 failures per
  address and name, so nobody can lock you out from elsewhere; requests from other websites are refused), first
  admin account created in the browser, `--set-password USER` (password on stdin) for a forgotten password. API tokens
  with scope `shop` (only `/api/shop/`) or `admin` (whole API except users, tokens and restoring backups), shown once
  and stored as hash, revocable. API clients may also use basic auth with a Layra user without two-factor
  authentication.
- **Two-factor authentication** (TOTP, RFC 6238) with any authenticator app and ten recovery codes, switched on per user
  under *Einstellungen → Benutzer*; `--reset-2fa USER` if phone and recovery codes are lost. From outside the own
  network (by the visitor's address, also behind a reverse proxy) only users with a second factor get in, and the first
  account can only be created from inside. The settings list where you are logged in. Changing accounts, creating
  tokens, downloading, restoring or deleting backups and resetting the data need the password again (15 minutes).
  How to reach Layra from outside (HTTPS address or VPN, Apache and nginx examples) is in the
  [manual](docs/handbuch.md).
- **Inventory of finished prints** – each article has a stock and a storage place; book pieces in straight from a print
  (*Ins Inventar*, also several prints as one object), see every change with its reason. eBay offers this stock.
- **Prints of articles book themselves in** – Layra knows the article of a finished print by the linked model or the file
  name and books its pieces: first for orders that wait for it, the rest on stock. Variants are found by the file name or
  the color of the spool; if it is not clear, the owner is asked. An article below its minimum stock is on the to-do list.
- **Articles from files** – drop the sliced file, the 3D model and photos on the article list: name, print time, filament,
  cost, price (with margin and eBay fees), pieces per print and pictures are filled in. Files of several articles open one
  article after the other. Large G-code files are read in the browser, only their values are sent.
- **Shipping method by size and weight** – the weight of the print and the size of the 3D model, with an estimate for the
  box, choose the cheapest shipping method that takes the parcel: for shop requests, new articles and quotes. DHL's
  limits and prices are built in; if no method fits, the right postage is added with one click.
- **Everything at hand for the next step** – which spool to load and where it is, weight and size of the parcel for the
  label, other open orders of the same buyer that could go into the same parcel.
- **eBay without stock** – an article can stay buyable with a fixed number of pieces; what is sold beyond the stock comes
  on the to-do list to be printed.
- **eBay category and item specifics** – find the category by its name (Taxonomy API), new articles start with eBay's
  suggestion; the specifics a category requires or buyers filter by get their own fields, filled with what Layra knows
  (material, color, country …). The AI button writes the texts, picks the category and fills in the specifics. Name,
  address and e-mail of the manufacturer (GPSR) go into every offer.
- **eBay articles and orders** – catalog articles marked "bei eBay anbieten" are listed and kept in sync (price, texts,
  pictures, stock; archive/delete ends the listing); every purchase lowers the stock. Two-way: every 10 minutes Layra retries failed
  pushes and reads each listing back (price, title, text, pictures changed on eBay are taken over). Paid eBay orders become Layra orders
  (buyer address, positions, shipping), a bought custom listing is linked to its order, and shipping with carrier and
  tracking number is reported back (Fulfillment API). Polled every 10 minutes. Each eBay order gets an invoice with the
  eBay payment method, paid right away (PayPal, card …) or open until eBay reports the payment (bank transfer).
  eBay fees (commission % on the total incl. shipping + fixed fee per order, defaults for German business sellers,
  editable in Settings → eBay) are deducted from the order and article profit, using eBay's totalMarketplaceFee once
  reported; internal only, never on an invoice.
- **Etsy shop** (Open API v3, OAuth 2.0 with PKCE) – articles marked "bei Etsy anbieten" become Etsy listings with
  stock, price, text (plain), tags, up to 10 pictures and variants (custom variations 513/514, full grid, missing
  combinations switched off); Layra is the master and re-pushes changed or failed articles every 10 minutes, stock 0
  deactivates the listing. Paid Etsy orders (receipts) become Layra orders with invoice (paid), lower the stock (eBay
  follows) and shipping with tracking is reported back. Etsy reports no fees per order: they are estimated from
  Settings → Etsy (6.5 % transaction, 4 % + 0.30 € payment processing, listing fee per piece, VAT on Etsy fees).
  Tests use env `LAYRA_ETSY_API` → mock server.
- **Filament types** – templates such as "Elegoo PLA+ Schwarz" (vendor, material, color, weight, price); new spools
  are created from a type with one click, and the type shows how much of it is in stock.
- **Automatic spool detection** – when a spool is loaded, Layra compares the RFID data of the U1 (type, color,
  vendor) with the inventory and assigns the matching spool to the toolhead. Colors match fuzzily (closest color within
  a tolerance), subtype and vendor narrow it down, the spool last used on that toolhead and opened spools are preferred.
  Third-party spools are assigned by hand on the overview page; manual assignments stay until the filament is unloaded.
  Usage booked without a spool (running print and prints of the last 6 hours on that toolhead) is moved onto the spool
  once one is assigned.
- **Costs per print** – filament (from the spool's purchase price), electricity (power × print time × price per kWh,
  plus an optional chamber heater such as the Panda Breath) and machine wear (depreciation + maintenance per hour), plus a suggested selling price with your margin.
- **Re-weighing** – correct a spool by entering the scale reading (the empty spool weight is subtracted) or the
  remaining grams directly.
- **Corrections** – assign unknown usage to a spool afterwards, move usage to another spool, delete a print (its
  filament is credited back).
- **Quote calculator** – price a planned print from slicer values, incl. labor, extras, failure surcharge and
  per-piece price.
- **Orders, quotes & invoices** – orders for a customer with tracked prints, manually entered prints, catalog articles,
  free positions, shipping and discounts; costs and profit per order; quote and invoice as PDF with your logo; paid /
  overdue / cancelled invoices and a CSV export per year (see below).
- **Order flow and to-do list** – every order shows its steps from the request to the parcel. Layra ticks off what it
  sees itself (quote sent, bought, paid, printed, shipped), the rest takes one click, and the status follows. Everything
  that waits for you is listed with its deadline (eBay's ship-by date or working days from *Einstellungen → Automatik*).
  Taken from the shelf, packed and handed over are ticked off right in the list.
- **Reminder by mail** – at most once a day and only if something waits for you: what is due or went wrong comes the next
  morning, the rest every few days, with links to the orders (*Einstellungen → E-Mail*).
- **Sliced files** – drop the G-code (Snapmaker Orca, Orca, Bambu Studio, PrusaSlicer, Cura) or a sliced 3MF project on
  an order: print time and grams per filament go into its calculation, costs and price follow, missing filament is
  reported.
- **Prints find their order** – by a short mark in the file name that Layra adds to downloaded models, or by the name of
  the order's files and of ordered articles. The real costs of the prints replace the estimate at the end.
- **Quotes with one click** – eBay listing, PDF and mail in one go after you checked the price; one reminder and the end
  of quotes that ran out (both can be switched off), questions and refusals as prepared mails.
- **Labels** – sheets of labels with logo, name, website and QR code as PDF, e.g. as a seal for parcels; the dimensions
  of any label sheet can be entered, with start position, print offset and a test print (*Artikel → Etiketten*). For
  shipping labels Layra remembers which places of the sheet are printed.
- **Shop requests** – the shop (printlab-shop) gets materials/colors in stock and a non-binding price for uploaded STL
  files from Layra, and its requests become orders with the status *Anfrage*, the STL attached. Layra confirms them to
  the customer by e-mail and notifies you. Quotes and invoices can be sent as PDF by e-mail (SMTP). The status page of
  the shop shows the customer the steps of the request, the open eBay listing and the tracking number. Requests that were
  not bought are deleted after 180 days (configurable).
- **Delivery note** – PDF for the parcel without prices, with the manufacturer and a model number for each article as the
  EU's product safety regulation (GPSR) asks for.
- **Manual prints** – prints from printers without MQTT (or from before Layra) are entered by hand and deducted from
  the inventory.
- **Automatic backups** – a ZIP every 24 h (configurable) with a consistent copy of the database (`VACUUM INTO`) plus
  every invoice as PDF (`rechnungen/<year>/`) and a CSV list, in `/var/lib/layra/backups`; keeps the newest N plus one
  per month, optional off-site copy to a WebDAV folder (Nextcloud, Storage Box, NAS), "Backup jetzt", download,
  delete and restore (upload or from the list; the current state is backed up first). Shown in the header status.
- **Home screen app** (iPhone, Android): Layra can be added to the home screen and runs there without the browser bars.
- **User manual** in German under *Hilfe* in the web UI ([docs/handbuch.md](docs/handbuch.md)).
- Prices without VAT (small business rule, § 19 UStG).

---

## How consumption is measured

snapmaker2mqtt publishes `filamentUsed` (mm of filament used by the current job) and `activeToolhead` in every state
message. Layra books the growth of `filamentUsed` since the previous message on the toolhead that was active, and
through the toolhead's assignment on that spool. The final value from `print_finished` / `print_cancelled` /
`print_failed` closes the job.

Millimetres are converted to grams with the spool's diameter and the material density
(`g = mm × π × (d/2)² / 1000 × density`). Densities can be edited under *Einstellungen → Materialien*.

The split between toolheads is as exact as the state interval of the bridge (`publishInterval`, default 1 s).

### Chamber heater (optional)

A chamber heater such as the Panda Breath is included in the energy costs when the printer's state message contains
one of these keys. snapmaker2mqtt adds `chamberHeaterOn`, `chamberHeaterTemperature` and `chamberHeaterTarget` for a
Panda Breath configured under `chamberHeaters:` in its config.yml. Its own topics (`<base>/<heater>/…`) are ignored by
Layra.

| Key                        | Type   | Use                                                                    |
|----------------------------|--------|------------------------------------------------------------------------|
| `chamberHeaterPower`       | number | current power in W – preferred, integrated over time                   |
| `chamberHeaterOn`          | bool   | heater on/off – the rated power set per printer in the UI is used      |
| `chamberHeaterTemperature` | number | shown on the overview (optional)                                       |
| `chamberHeaterTarget`      | number | shown on the overview (optional)                                       |

The Panda Breath does not report its power, and snapmaker2mqtt only knows whether it is switched to heating (auto
mode: while the bed target is at or above the heater threshold). Layra then counts the rated power you enter per
printer for that whole time, which is an upper bound because the heater cycles once the chamber is warm. For exact
values put the Panda Breath on a power meter plug and tick *inkl. Heizung* (same plug as the printer).

While a job runs, the heater power is integrated between state messages (gaps longer than 120 s are capped) and
stored with the job. Its energy is added to the electricity costs and shown separately. The quote calculator has an
optional average heater power as well.

### Filament dryers (optional)

*Lager → Trockner* manages filament dryers such as the Sunlu FilaDryer S4 (template: 4 spool places, max. 70 °C).
A drying run lists the spools in the dryer, its temperature and planned duration. Without a meter you start it by
hand and it ends after the planned duration; the energy is estimated from the dryer's average power (default 150 W).
With a power meter (same fields and templates as for printers) a run starts above 15 W with the spools of the last
run and ends after 10 minutes below; the measured energy is used and, after two measured runs, the learned average
replaces the estimate. The cost (energy × electricity price at the end) is stored per run and shown per month/year.
It is split equally over the run's spools and divided by the filament each had left, which raises the spool's price
per gram for later prints (stock value stays at purchase price). A dryer place can be coupled with a printer toolhead whose filament runs through the
dryer: the place then always shows the toolhead's spool (or the filament the printer reports), runs take those spools
over, and a spool assigned to the toolhead during a run is added to it.

### Power meter (optional)

Instead of the estimated printer power, Layra can use the real consumption from a power meter / smart plug that
publishes to MQTT (Tasmota, Shelly, Zigbee2MQTT, …). Set it per printer under *Einstellungen → Strommessgeräte*:

| Field          | Meaning                                                                                  |
|----------------|------------------------------------------------------------------------------------------|
| Topic          | MQTT topic of the meter (no wildcards)                                                   |
| Feld Leistung  | JSON path of the current power in W, e.g. `ENERGY.Power`; empty = the payload is the number |
| Feld Zähler    | optional JSON path of an energy counter, e.g. `ENERGY.Total` – preferred when set        |
| Einheit        | unit of the counter (`kWh` or `Wh`)                                                      |
| inkl. Heizung  | the chamber heater is on the same plug, so its energy is not added a second time         |

Templates for the common firmwares:

| Template     | Topic                          | Power          | Counter              |
|--------------|--------------------------------|----------------|----------------------|
| Tasmota      | `tele/<device>/SENSOR`         | `ENERGY.Power` | `ENERGY.Total` (kWh) |
| Shelly Gen2+ | `<device>/status/switch:0`     | `apower`       | `aenergy.total` (Wh) |
| Shelly Gen1  | `shellies/<device>/relay/0/power` | *(empty)*   | –                    |
| Zigbee2MQTT  | `zigbee2mqtt/<device>`         | `power`        | `energy` (kWh)       |

Only energy while a job of that printer runs is booked. With a counter, the difference between two messages is used
(resets are ignored); with power only, the last power value is integrated over time (gaps capped at 15 minutes – with
Tasmota a counter is recommended, its default telemetry interval is 5 minutes). Prints with meter data show the
measured kWh and the average printer power in the print history; the overview shows the current power.

### AnkerMake / eufyMake printers (eufymake2mqtt)

AnkerMake M5 / M5C printers are tracked through [eufymake2mqtt](https://github.com/LinzN/eufymake2mqtt), which mirrors
the printers' cloud notices to the same broker (`eufymake2mqtt/printers/<serial>/data` by default, set `eufymake.topic`
in config.yml if you changed `mqtt.publishTopic` there). Each printer appears under its serial number; give it a
display name and power value in the settings like any other printer.

| commandType | Used for                                                                |
|-------------|-------------------------------------------------------------------------|
| 1000        | print state (1 printing, 2 paused, 0 ended, 8 aborted)                  |
| 1001        | file name, progress, elapsed / remaining time, `filamentUsed` if present |
| 1003 / 1004 | nozzle / bed temperature                                                |
| 1052        | layers                                                                  |

- The printers have one toolhead and no RFID: choose the loaded spool on the overview page once. It stays assigned, and
  when a print starts without an assignment Layra takes the spool last used on that printer again.
- Filament comes from `filamentUsed` (with `filamentUnit`) of the 1001 message. A value that stays constant during the
  print is treated as the total of the file and booked along the progress; a growing value is booked as it is. If your
  firmware sends no filament value, the print is tracked with time and energy only and the filament stays at 0 g.
- A switched-off printer sends nothing. It is shown as off after 10 minutes without messages, and a print that has not
  reported for 20 minutes is closed (as finished if it was at ≥ 99 %, else as interrupted). A power meter plug works
  for these printers as well.

---

## Orders and invoices

Under **Aufträge** you create an order (title, customer, address). Prints are added from the order page or with
"+ Auftrag" in the print list. Each print can belong to one order only. Description, price (the suggested price) and
costs are taken from the print and can be changed. Free positions (shipping, design work, …) work too; the first line
of a description is the title, further lines are printed smaller below it.

"Rechnung erstellen" freezes the positions into an invoice with a unique number (prefix with the date from the settings
plus five random digits, e.g. `RE-{YYYY}{MM}{DD}-` → `RE-20261225-48213`) and opens the PDF. Invoices are never deleted: under **Rechnungen** they are
marked as paid (with date) or cancelled. The PDF is A4 with a DIN 5008 address window, fold marks and the § 19 UStG
note, and is designed for black-and-white printers.

Positions can also come from a **manual print** (printer without MQTT; the filament is deducted from the chosen
spools), a catalog **article** (*Artikel*), the quote calculator (*Zu Auftrag hinzufügen*), a discount (negative
position) or shipping. Positions can be reordered. **Angebot (PDF)** renders a quote in the same layout (not stored,
valid for a configurable number of days), **Kopieren** duplicates an order. Customers of earlier orders are suggested
when typing the name. **Rechnungen** has a year filter, overdue marking and a CSV export (semicolon, decimal comma).

The full user manual (German) is in [docs/handbuch.md](docs/handbuch.md) and under *Hilfe* in the web UI.

Company data, bank details, texts and the logo are set under **Einstellungen → Firma & Rechnung**. The logo can be a
PNG, JPG or SVG; the browser converts it to PNG (optionally grayscale). An icon without the company name works best,
since the name is printed next to it.

## Installation (Debian / Ubuntu)

Install from the MirraNET APT repository (`apt.mirranet.de`, Debian 12+, Ubuntu 22.04+, x86_64 and ARM64). Import the
signing key, add the repository, then install; later releases arrive with `sudo apt upgrade`:

```bash
sudo install -d /etc/apt/keyrings
sudo curl -fsSL https://apt.mirranet.de/mirranet.gpg -o /etc/apt/keyrings/mirranet.gpg
echo "deb [signed-by=/etc/apt/keyrings/mirranet.gpg] https://apt.mirranet.de stable main" \
    | sudo tee /etc/apt/sources.list.d/mirranet.list
sudo apt update && sudo apt install layra
sudo nano /etc/layra/config.yml      # MQTT broker
sudo systemctl restart layra
```

Entries added in newer versions are written into an existing config.yml by the package on every update
(`layra --config FILE --update-config`; values and comments stay, `postgres` is left to the package).

The `.deb` packages are also attached to every [release](https://github.com/LinzN/Layra/releases)
(`sudo apt install ./layra_<version>-1_amd64.deb`). Development builds of `main` are in the `dev` suite, see
[packaging/apt/README.md](packaging/apt/README.md).

Open `http://<server>:8090`.

The package pulls in PostgreSQL, creates the role and database `layra` (peer login of the system user `layra` over
the local socket, no password) and adds `postgres: "host=/var/run/postgresql user=layra dbname=layra"` to
`/etc/layra/config.yml`. On an upgrade from a SQLite installation, Layra copies `/var/lib/layra/layra.db` into the
empty PostgreSQL database on its next start and renames the file to `layra.db.imported`. Comment the `postgres:` line
out to stay on SQLite (the package then leaves it alone).

| Path                       | Content                                  |
|----------------------------|------------------------------------------|
| `/etc/layra/config.yml`    | configuration (kept on updates)          |
| PostgreSQL database `layra`| data (or `/var/lib/layra/layra.db` with SQLite) |
| `/var/lib/layra/backups`   | automatic backups (ZIP)                  |
| `journalctl -u layra -f`   | log                                      |

The service runs as the system user `layra`.

### Configuration

```yaml
web:
  bind: 0.0.0.0             # 127.0.0.1 if only this machine (shop, reverse proxy) needs it
  port: 8090
  trustedProxies: []        # reverse proxies with a public address (own network: recognised without this)
  username: admin
  password: ''              # only read once: becomes the first user (users are managed in the web UI)
mqtt:
  host: 127.0.0.1           # the broker snapmaker2mqtt publishes to
  port: 1883
  username: ''
  password: ''
  clientId: layra
  baseTopic: snapmaker2mqtt # must match mqtt.baseTopic of snapmaker2mqtt
database: /var/lib/layra/layra.db   # SQLite file; with postgres set only read once for the import
postgres: "host=/var/run/postgresql user=layra dbname=layra"   # empty = SQLite
```

`postgres` takes a libpq-style string or a URL (`postgres://layra:secret@db.example/layra`); TLS is not supported,
so use the local socket or a trusted network. PostgreSQL needs ICU support (Debian/Ubuntu packages and the official
Docker image have it): Layra creates a case-insensitive collation `nocase` in its schema.

Everything cost-related (electricity price, printer power, printer price, lifetime, maintenance, margin, …) is set in
the web UI under *Einstellungen*. Printers appear automatically as soon as snapmaker2mqtt publishes their state; each
printer can get a display name and its own power value there.

### Other platforms

```bash
layra --config config.yml   # creates a default config.yml if missing
```

A Windows binary is attached to every release as well.

---

## Build

Requires a current stable Rust toolchain.

```bash
cargo build --release   # target/release/layra
cargo test
LAYRA_TEST_PG="host=localhost user=postgres password=postgres dbname=postgres" cargo test   # same tests on PostgreSQL
cargo install cargo-deb && cargo deb   # target/debian/layra_<version>_amd64.deb
```

The web UI is a single file (`static/index.html`) compiled into the binary.

## Release

Actions › **Release** › *Run workflow*. Leave the version empty to release the version in `Cargo.toml` (or the next
patch version if it is already tagged), or enter `X.Y.Z`. The workflow sets the version, commits and tags it, and
starts the **Build** workflow for the tag, which publishes the GitHub release (`.deb` for amd64 and arm64, Linux
tarballs, Windows `.exe`) and the packages to the APT repository (`stable` suite). Every push to `main` is published
to the `dev` suite. Locally: `scripts/release.sh X.Y.Z`.

The APT job needs these repository secrets: `APT_HOST` (user@host), `APT_SSH_KEY`, `APT_KNOWN_HOSTS`, `APT_REPO`
(reprepro directory) and optionally `APT_PORT`. Without them the job is skipped.

---

## API

All data is available as JSON under `/api` (same login as the web UI):

| Method & path                      | Description                                          |
|------------------------------------|------------------------------------------------------|
| `GET /api/health`                  | public, no login: `{status:"ok", app, version}` (monitoring; `version` only in the own network) |
| `GET /api/status`                  | header status: `{version, started, systems:[{key, name, level: ok/warn/bad/off, text, detail}]}` for MQTT, shop (asks `<shop url>/health.php`), eBay (refresh token valid, last sync) and backup (age of the last backup, WebDAV copy); `?fresh=1` checks again |
| `GET /api/overview`                | printers, live state, toolheads with spools          |
| `GET/POST /api/spools`             | inventory incl. summary / add spools (`count`)       |
| `PUT/DELETE /api/spools/{id}`      | edit / delete a spool                                |
| `POST /api/spools/{id}/remaining`  | `{"remaining_g": 420}` or `{"gross_g": 580}`         |
| `GET/PUT /api/ebay-settings`       | eBay keys, policies, category, automation (no secrets returned) |
| `GET /api/ebay/consent`, `POST /api/ebay/connect` | eBay consent URL / exchange the code (`{"code": "<url or code>"}`) |
| `GET /api/ebay/policies`           | business policies of the connected seller            |
| `GET /api/ebay/categories?q=`      | categories eBay suggests for a name: `{categories: [{id, name, path}], sandbox, error}` |
| `POST /api/ebay/specifics`         | item specifics of a category: `{category_id (empty = settings), text, filaments, varies}` → `{category, specifics: [{name, required, recommended, required_from, multi, fixed, max_len, varies, values}], known, general, sandbox, error}` |
| `GET/POST /api/orders/{id}/ebay`   | listing of an order (`?refresh=1` asks eBay) / list it |
| `POST /api/orders/{id}/ebay/end`   | end the listing                                      |
| `GET /api/inventory`               | articles with stock/location/value, totals and the latest stock changes (`?product=` one article) |
| `POST /api/products/{id}/stock`    | change the stock: `{delta, reason: druck/auftrag/manuell, note, job_id or job_ids, order_id}`; eBay follows |
| `PUT/POST /api/products/{id}/ebay` | eBay settings of an article and sync / sync now      |
| `POST /api/products/{id}/images`, `GET/DELETE /api/product-images/{id}` | article pictures for eBay |
| `PUT /api/products/{id}/images/order` | picture order `{ids: [...]}` (first = title picture), pushed to eBay |
| `GET/POST/DELETE /api/products/{id}/model`, `GET /api/products/{id}/model/preview` | 3D model of an article (multipart, STL/3MF/OBJ/AMF); its rendered PNG preview is the article picture while it has no own pictures |
| `GET /api/files/{id}/preview` | PNG preview of an order file that is a 3D model |
| `POST /api/products/ebay/refresh`  | read sales / stock back from eBay                    |
| `POST /api/ebay/orders/sync`       | fetch eBay orders now                                |
| `POST /api/orders/{id}/ebay/ship`  | `{"carrier":"DHL","tracking":"…"}` report shipping to eBay |
| `GET/PUT /api/etsy-settings`       | Etsy keys, shop, defaults and fees (no secrets returned) |
| `GET /api/etsy/consent`, `POST /api/etsy/connect` | Etsy consent URL (stores the PKCE verifier) / exchange the code (`{"code": "<callback url or code>"}`); `GET /etsy/callback` finishes it when the callback URL points at Layra |
| `GET /api/etsy/shop-data`          | shipping profiles, return policies, processing profiles of the shop |
| `GET /api/etsy/taxonomy?q=`        | search Etsy's seller categories                      |
| `PUT/POST /api/products/{id}/etsy` | Etsy settings of an article and sync / sync now      |
| `POST /api/etsy/orders/sync`       | fetch Etsy orders now and sync the articles          |
| `POST /api/orders/{id}/etsy/ship`  | `{"carrier":"DHL","tracking":"…"}` report shipping to Etsy |
| `POST /api/auth/login`, `/logout`, `GET /api/auth/me` | session login (cookie): `{username, password, code?}` → `{ok, notice}`, or 401 `{error, code}` (`code: true` = the password is right, the code from the app or a recovery code is missing or wrong) |
| `GET/POST /api/auth/confirm`       | password again: requests that need it answer 428 until `{password, code?}` was sent here (counts for 15 minutes); GET asks whether it still counts |
| `GET/POST/DELETE /api/auth/2fa`, `POST /api/auth/2fa/codes` | two-factor authentication: new secret `{secret, link, qr}` / switch on `{secret, code}` → recovery codes / switch off; new recovery codes |
| `GET /api/auth/devices`, `DELETE /api/auth/devices/{id}` | where the user is logged in / log out there |
| `GET/POST /api/users`, `PUT /api/users/{id}/password`, `DELETE /api/users/{id}` | user accounts |
| `GET/POST /api/tokens`, `DELETE /api/tokens/{id}` | API tokens (`{"name","scope":"shop"|"admin"}`, the token is returned once) |
| `GET/POST /api/filament-types`     | filament types (templates) with stock / add one      |
| `PUT/DELETE /api/filament-types/{id}` | edit / delete a filament type (spools stay)       |
| `POST /api/assign`                 | `{"printer":"u1","toolhead":0,"spool_id":3}`         |
| `GET /api/jobs?limit=200`          | prints with usage and costs                          |
| `POST /api/jobs/manual`            | enter a print by hand (`name`, `printer`, `date`, `hours`, `filaments`, optional `order_id`) |
| `PUT/DELETE /api/jobs/{id}`        | note / delete (credits the filament back)            |
| `PUT /api/usages/{id}`             | `{"spool_id": 3}` – move usage to another spool      |
| `GET/PUT /api/settings`            | cost settings                                        |
| `GET/PUT /api/materials`           | materials and densities                              |
| `PUT/DELETE /api/printers/{name}`  | display name, power, chamber heater power            |
| `POST /api/calculate`              | quote calculator                                     |
| `GET/POST /api/orders`             | orders / create an order                             |
| `GET/PUT/DELETE /api/orders/{id}`  | order with positions and invoices                    |
| `POST /api/orders/{id}/items`      | `{"job_id": 7}` or `{"description":…,"unit_price":…}` |
| `PUT/DELETE /api/items/{id}`       | edit / remove a position                             |
| `POST /api/items/{id}/move`        | `{"dir": -1}` / `{"dir": 1}` – reorder               |
| `POST /api/orders/{id}/products`   | `{"product_id": 3, "quantity": 2}`                   |
| `POST /api/orders/{id}/copy`       | copy an order                                        |
| `GET /api/orders/{id}/quote`       | quote as PDF                                         |
| `GET /api/orders/{id}/delivery-note` | delivery note as PDF: the goods without prices, manufacturer, model numbers |
| `GET /api/todo`                    | what waits for the owner, most urgent first: `{todo:[{order_id, number, name, customer, source, key, title, hint, warn, state, due, days, tick, product_id, job_id}]}`; entries of articles have `order_id` 0, `tick` is the label of the button for steps that only need a tick |
| `POST /api/orders/{id}/steps`      | tick a step of the flow off: `{"step":"packen","done":true}`; `bestand` with `book:true` puts the pieces back on stock, `nachdruck` (optional `item_id`) prints again |
| `POST /api/orders/{id}/reopen`     | take up a cancelled order again where it stood (not those bought on eBay or Etsy) |
| `PUT /api/jobs/{id}/order`         | `{"order_id": 7}` links a print to an order without a position, `null` takes the link away |
| `PUT /api/jobs/{id}/stock`         | `{"skip": true}`: the print of an article does not go on stock |
| `POST /api/slice/read`             | what sliced files (multipart) say about an article: `{name, details, print_pieces, mode, names:[{file, name}], variants, shortage, calc, parts}`, `calc` is `null` without values of a slicer; `parts` are the sizes `{mm, count}` in the 3D models among the files; `?mode=teile\|varianten\|einzeln` for several files |
| `POST /api/slice/calc`             | calculates a print again (cost, price, fees); nothing is stored |
| `POST /api/parcel`                 | parcel of one piece of an article `{calc?, parts?, product_id?}` → `{parcel, known, suggested, postage, unfit}`: weight and size as text, whether both are known, the cheapest shipping method that fits, else postage of DHL, reasons by the id of the methods that do not fit |
| `GET/POST /api/shipping-methods`, `PUT/DELETE /api/shipping-methods/{id}` | shipping methods `{name, price, cost, max_g, max_size:[l,w,h], service, …}`; the list adds `limits` (own or known by the name) and the `postage` of DHL |
| `POST /api/orders/{id}/slice`      | read print time and filament from sliced files of the order: `{files:[id], item_id?, pieces?}` |
| `POST /api/orders/{id}/send-quote` | quote with one click `{ebay, shipping_id?}`: eBay listing, PDF and mail |
| `GET/POST /api/orders/{id}/message` | suggested mail `?kind=angebot\|rueckfrage\|absage` / send a question or refusal `{kind, mail, to, subject, body}` |
| `GET/PUT /api/automation`          | `{link_prints, stock_prints, quote_within, ship_within, remind_after, end_quotes, delete_requests_after}` |
| `PUT /api/orders/{id}/discount`    | `{"code":"DENNIS10"}` uses a discount code (empty removes it) |
| `GET/POST /api/discount-codes`, `PUT/DELETE /api/discount-codes/{id}` | discount codes `{code, kind:"prozent"\|"betrag", value, min_total, valid_from, valid_until, max_uses, active, note, ebay}`; list adds `uses`, `given`, `revenue`, `ebay_promotion_id`, `ebay_status`, `ebay_error`. `ebay:true` keeps an eBay coded coupon (Marketing API, private, all listings) in line |
| `POST /api/discount-codes/ebay-sync` | sync all eBay coupons now (else every 10 minutes) |
| `GET /api/customers`               | customers of earlier orders                          |
| `GET/POST /api/products`, `PUT/DELETE /api/products/{id}` | catalog articles              |
| `GET /api/invoices/export.csv?year=2026` | invoices as CSV                                |
| `GET /api/handbook`                | user manual (Markdown)                               |
| `GET/PUT /api/mail-settings`, `POST /api/mail-test` | SMTP account, notices and reminder of the owner |
| `POST /api/reminder`               | mail the owner now what is open, returns the number of `points` |
| `GET/PUT /api/shop-settings`       | qualities, estimate parameters           |
| `GET/PUT /api/backup-settings`     | backup interval, retention, folder, WebDAV (password never returned; empty keeps, `-` deletes); GET also returns `state` and `files` |
| `POST /api/backups`                | make a backup now                        |
| `GET/DELETE /api/backups/{name}`   | download / delete a backup ZIP           |
| `POST /api/backups/{name}/restore` | restore a backup from the list (current state is backed up first) |
| `POST /api/backups/restore`        | restore an uploaded backup ZIP (raw body) |
| `GET /api/reset`                   | areas that can be reset (`key, label, hint, on, count`) and running eBay/Etsy offers |
| `POST /api/reset`                  | `{areas, confirm: "zurücksetzen", force}`: end the offers, make a backup, empty the areas; settings stay |
| `POST /api/backup-webdav-test`     | write and delete a test file in the WebDAV folder |
| `POST /api/orders/{id}/files`, `GET/DELETE /api/files/{id}` | files of an order (multipart upload) |
| `POST /api/orders/{id}/mail-quote`, `POST /api/invoices/{id}/mail` | send quote / invoice as PDF `{to, subject, body}` |

### Shop API

For the shop, with `Authorization: Bearer <token>` (API token with scope `shop` or `admin`, Einstellungen → API-Tokens):

| Method & path | Description |
|---|---|
| `GET /api/shop/ping` | `{status:"ok", app, version}`: Layra reachable and token valid (shop status line) |
| `GET /api/shop/listings` | `{sandbox, items:[{listing_id, product_id, url}], custom:[listing_id]}`: eBay listings of articles Layra keeps online (`custom` = item numbers of custom-order offers, the shop hides them); the shop loads them by item number because eBay's search misses them (always in the sandbox) |
| `GET /api/shop/etsy` | `{connected, shop_name, shop_url, items:[{product_id, listing_id, url, title, description, price, currency, stock, attrs:[name], variants:[{values, price, stock, image}], images:[key]}]}`: articles Layra keeps online on Etsy, newest first; `description` with `## ` headings and `- ` lists; the website shows them and links to Etsy for buying |
| `GET /api/shop/etsy/images/{product_id}/{key}` | a picture of such an article (key from `images`/`variants[].image`), 404 when the article is not on Etsy |
| `GET /api/shop/options` | `{materials:[{name, density, colors:[{name, hex, available_g}]}], qualities:[{key, name, name_en, layer_mm, infill_pct}], max_size_mm, min_price, currency, small_business}` |
| `POST /api/shop/estimate` | `{volume_mm3, area_mm2, size_mm:[x,y,z], material, color, colors?, quality, quantity}` → `{grams, hours, price_per_piece, price, low, high, cost_per_piece, fits, available, binding:false}` (per piece: grams, hours; total: price, low, high). `colors` is for multicolor prints: the color names, `""` for one that is not decided yet; every color after the first adds the surcharge from the settings; `color` is then only the text shown in the order and the mails |
| `POST /api/shop/discount` | `{code, subtotal?}` → `{valid:true, code, kind:"prozent"\|"betrag", value, min_total, label, amount}` or `{valid:false, code, reason:"unknown"\|"inactive"\|"not_yet"\|"expired"\|"used_up"\|"min_total", message, min_total}` |
| `POST /api/shop/requests` | multipart: `data` (JSON `{reference, language, customer:{name, email, phone, address}, message, discount_code?, item:{file_name, color_slots?, …estimate fields}}`) and file `stl` (≤ 64 MB) → `{order_id, number, status, estimate, mail:{customer, owner}, discount, discount_error}` (a code that does not fit is noted in the order, the request still goes through) |
| `GET /api/shop/requests/{number}?email=…` | `{number, status, status_text, status_text_en, ebay_url, steps:[{key:"request"\|"quote"\|"purchase"\|"print"\|"shipping", state:"done"\|"current"\|"open", date, note:""\|"question"\|"payment"\|"printing"}], quote:{total, shipping, valid_until}, tracking:{carrier, number}, closed:""\|"expired"\|"declined"\|"cancelled"}` (`ebay_url` and `quote` while a listing is online, `steps` empty when closed, days as `YYYY-MM-DD`), 404 for unknown number or e-mail |
| `POST /api/shop/preview` | multipart: one 3D file (STL, 3MF, OBJ, AMF, ≤ 64 MB) → PNG 1000×1000, drawn in the colors of the file (3MF materials, Bambu/Orca/PrusaSlicer filament colors and painted faces) |
| `POST /api/orders/{id}/invoice`    | create an invoice `{"date","service_date","note"}`   |
| `GET /api/invoices`                | all invoices                                         |
| `PUT /api/invoices/{id}`           | `{"status":"bezahlt","paid_date":"2026-12-05"}`      |
| `GET /api/invoices/{id}/pdf`       | invoice as PDF                                       |
| `GET/PUT /api/company`             | company data for invoices                            |
| `GET/PUT/DELETE /api/company/logo` | logo (PUT the raw PNG bytes)                         |
| `GET/PUT /api/labels`              | label sheets and design                              |
| `PUT /api/labels/ship-used`        | `{used:[1,2]}` printed places of the sheet with shipping labels |
| `POST /api/labels/preview`         | `{sheet, design}` → one label as SVG elements        |
| `GET /api/labels/pdf?job=…`        | label sheets as PDF, `job` = JSON `{sheet, design, start, count, outline}` |

---

## Project structure

```
src/
├── main.rs      # entry point, CLI, startup
├── config.rs    # config.yml
├── tracker.rs   # MQTT client, print tracking, automatic spool assignment
├── db.rs        # schema and queries
├── calc.rs      # cost model
├── orders.rs    # orders, positions, invoices, company data
├── workflow.rs  # steps of an order, to-do list, prints find their order
├── article_prints.rs # prints of articles: which article, pieces on stock, calculation of a print
├── quotes.rs    # quotes, questions, refusals, reminder and end of a quote
├── slicer.rs    # print time and filament from G-code and sliced 3MF files
├── invoice.rs   # invoice layout
├── labels.rs    # label sheets with logo and QR code
├── pdf/         # minimal PDF writer (core fonts, PNG images)
├── auth.rs      # users, sessions, API tokens
├── two_factor.rs # codes of an authenticator app, recovery codes
├── guard.rs     # visitor address behind proxies, requests of other websites, security headers
├── ebay.rs      # eBay connection and custom-order listings (Sell Inventory API)
├── ebay_products.rs # catalog articles on eBay
├── taxonomy.rs  # eBay categories and item specifics, what Layra fills in itself
├── ebay_orders.rs   # eBay orders (Fulfillment API)
├── filament_types.rs # filament types (spool templates)
├── shop.rs      # shop API: options, price estimate
├── mail.rs      # SMTP mails (request confirmation, quote, invoice)
├── sql.rs       # database layer: SQLite or PostgreSQL behind one API (SQL translation, value mapping, copy)
├── backup.rs    # automatic backups, pruning, WebDAV copy, restore
├── reset.rs     # resetting the data by area (settings stay)
├── zip.rs       # minimal ZIP writer/reader (deflate)
└── web.rs       # HTTP API and embedded UI
static/index.html  # web UI
packaging/         # systemd unit, default config, Debian maintainer script
```

## Related projects

- [snapmaker2mqtt](https://github.com/LinzN/snapmaker2mqtt) – the bridge Layra reads from

## Author

**LinzN** – [GitHub](https://github.com/LinzN)
