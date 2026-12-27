<p align="center">
  <img src="docs/images/logo.svg" width="96" alt="Layra logo">
</p>

<h1 align="center">Layra</h1>

<p align="center">
  Self-hosted management for 3D printing businesses:<br>
  print costs, filament inventory, orders, invoices and eBay integration.
</p>

<p align="center">
  <a href="https://github.com/LinzN/Layra/actions/workflows/build.yml"><img src="https://github.com/LinzN/Layra/actions/workflows/build.yml/badge.svg?branch=main" alt="Build"></a>
  <img src="https://img.shields.io/badge/Debian-12%2B-1d4ed8" alt="Debian 12+">
  <img src="https://img.shields.io/badge/Ubuntu-22.04%2B-1d4ed8" alt="Ubuntu 22.04+">
  <img src="https://img.shields.io/badge/arch-amd64%20%7C%20arm64-1d4ed8" alt="amd64 and arm64">
</p>

<p align="center">
  <a href="#installation">Installation</a> ·
  <a href="#configuration">Configuration</a> ·
  <a href="docs/handbuch.md">Manual (German)</a> ·
  <a href="docs/api.md">API</a> ·
  <a href="docs/development.md">Development</a>
</p>

![Open tasks, printers and loaded spools](docs/images/overview.webp)

Layra follows your printers over MQTT, books the filament of every print on the right spool and works out what the
print really cost. From there it covers the rest of the job: quote, order, eBay listing, shipping and invoice.

It is developed for and used at [Mirra's PrintLab](https://www.mirras-printlab.de). The web interface is in German.

## Features

**Prints and costs**

- Records every print with file, duration, status and filament per toolhead, including multi-color and cancelled prints
- Calculates filament, electricity, machine wear and a suggested selling price
- Uses measured consumption from a smart plug (Tasmota, Shelly, Zigbee2MQTT) if there is one
- Calculator for planned prints, reads print time and filament from sliced files

**Inventory**

- Spools with remaining weight, value, storage place and low stock warning
- Recognises loaded spools by the RFID data of the Snapmaker U1
- Stock of finished articles, filled up by finished prints
- Filament dryers with their energy costs
- Cartons and other packaging, deducted when an order is packed

**Orders and invoices**

- Every order shows its steps from the request to the parcel, open tasks are collected in one list
- Quotes, invoices and delivery notes as PDF, sent by e-mail if you like
- Answers of customers from your mailbox (IMAP), shown with their order
- Letter for the parcel with material, care and contact, written by AI or from a template
- Tells customers by e-mail when their order is paid, printed and shipped
- Discount codes, shipping methods by size and weight, label printing
- CSV export of the invoices per year
- Revenue, costs and profit per month and year, including marketplace fees and your own running costs
- Current value of the stock: filament, finished parts and packaging

**Selling**

- Lists articles on eBay and Etsy and keeps price, texts, pictures and stock up to date
- Imports paid orders, reports tracking numbers back and deducts the fees from the profit
- Private eBay listings for custom orders
- API for a web shop with price estimates and print requests
- Article pictures from a photo or the 3D model in front of an AI background, the object stays untouched

**Operation**

- User accounts with two-factor authentication, API tokens
- Daily backups with restore, optional copy to WebDAV
- PostgreSQL or SQLite
- Runs on the phone as a home screen app

<table>
  <tr>
    <td width="50%"><img src="docs/images/inventory.webp" alt="Filament inventory"></td>
    <td width="50%"><img src="docs/images/calculator.webp" alt="Price calculator"></td>
  </tr>
  <tr>
    <td align="center">Filament inventory</td>
    <td align="center">Price calculator</td>
  </tr>
</table>

<details>
<summary>Order with its steps, positions and profit</summary>
<br>

![Order](docs/images/order.webp)

</details>

## Supported printers

| Printer | Connection |
|---|---|
| Snapmaker U1 | [snapmaker2mqtt](https://github.com/LinzN/snapmaker2mqtt) |
| AnkerMake M5 / M5C | [eufymake2mqtt](https://github.com/LinzN/eufymake2mqtt) |
| All others | prints are entered by hand |

```
printer ──► snapmaker2mqtt / eufymake2mqtt ──► MQTT broker ──► Layra ──► browser
```

How filament and energy are measured, and how to connect chamber heaters, dryers and power meters, is described in
[Printers and MQTT](docs/printers.md).

## Installation

You need an MQTT broker (e.g. Mosquitto) and one of the bridges above. Packages for Debian and Ubuntu come from the
MirraNET APT repository:

```bash
sudo install -d /etc/apt/keyrings
sudo curl -fsSL https://apt.mirranet.de/mirranet.gpg -o /etc/apt/keyrings/mirranet.gpg
echo "deb [signed-by=/etc/apt/keyrings/mirranet.gpg] https://apt.mirranet.de stable main" \
    | sudo tee /etc/apt/sources.list.d/mirranet.list
sudo apt update && sudo apt install layra
```

The `stable` suite contains the releases. The current state of `main` is in the
[`dev` suite](packaging/apt/README.md#installing-development-builds) and can be ahead of the latest release by many
features.

Enter your MQTT broker in the configuration and restart the service:

```bash
sudo nano /etc/layra/config.yml
sudo systemctl restart layra
```

Then open `http://<server>:8090` and create the first account. Printers appear on their own as soon as the bridge
publishes their state.

`.deb` packages, Linux archives and a Windows binary are also attached to every
[release](https://github.com/LinzN/Layra/releases). Without the package, start Layra with
`layra --config config.yml`; a missing file is created with the defaults.

## Configuration

`/etc/layra/config.yml` holds the connection settings only. Prices, printers, company data and marketplaces are set up
in the web interface under *Einstellungen*.

```yaml
web:
  bind: 0.0.0.0             # 127.0.0.1 if only this machine needs access
  port: 8090
  trustedProxies: []        # reverse proxies with a public address
  username: admin
  password: ''              # optional, creates the first user on the first start
mqtt:
  host: 127.0.0.1
  port: 1883
  username: ''
  password: ''
  clientId: layra
  baseTopic: snapmaker2mqtt # must match mqtt.baseTopic of snapmaker2mqtt
eufymake:
  enabled: true
  topic: eufymake2mqtt/printers/{serial}/data
database: /var/lib/layra/layra.db   # SQLite file
postgres: "host=/var/run/postgresql user=layra dbname=layra"   # empty = SQLite
```

The Debian package sets up PostgreSQL with a local database `layra` and imports an existing SQLite file on the next
start. To stay on SQLite, comment out the `postgres` line. New settings are added to the file on updates, your values
and comments are kept.

`postgres` also takes a URL (`postgres://layra:secret@db.example/layra`). TLS is not supported, so use the local socket
or a trusted network. The server needs ICU support, which the Debian and Ubuntu packages and the official Docker image
have.

| Path | Content |
|---|---|
| `/etc/layra/config.yml` | configuration |
| `/var/lib/layra/backups` | automatic backups |
| `journalctl -u layra -f` | log |

If you lose access to an account:

```bash
sudo -u layra layra --config /etc/layra/config.yml --set-password USER   # new password on stdin
sudo -u layra layra --config /etc/layra/config.yml --reset-2fa USER      # switches two-factor off
```

## Documentation

- [Manual](docs/handbuch.md) (German), also under *Hilfe* in the web interface
- [Printers and MQTT](docs/printers.md)
- [HTTP API](docs/api.md)
- [Development and releases](docs/development.md)

## Author

[LinzN](https://github.com/LinzN)
