# Printers and MQTT

How Layra reads the printers, chamber heaters, filament dryers and power meters, and how it books filament and energy.

## How consumption is measured

snapmaker2mqtt publishes `filamentUsed` (mm of filament used by the current job) and `activeToolhead` in every state
message. Layra books the growth of `filamentUsed` since the previous message on the toolhead that was active, and
through the toolhead's assignment on that spool. The final value from `print_finished` / `print_cancelled` /
`print_failed` closes the job.

Millimetres are converted to grams with the spool's diameter and the material density
(`g = mm × π × (d/2)² / 1000 × density`). Densities can be edited under *Einstellungen → Materialien*.

The split between toolheads is as exact as the state interval of the bridge (`publishInterval`, default 1 s).

## Chamber heater (optional)

A chamber heater such as the Panda Breath is included in the energy costs when the printer's state message contains
one of these keys. snapmaker2mqtt adds `chamberHeaterOn`, `chamberHeaterTemperature` and `chamberHeaterTarget` for a
Panda Breath configured under `chamberHeaters:` in its config.yml. Its own topics (`<base>/<heater>/…`) are ignored by
Layra.

| Key                        | Type   | Use                                                                    |
|----------------------------|--------|------------------------------------------------------------------------|
| `chamberHeaterPower`       | number | current power in W, preferred, integrated over time                   |
| `chamberHeaterOn`          | bool   | heater on/off, the rated power set per printer in the UI is used      |
| `chamberHeaterTemperature` | number | shown on the printers page (optional)                                       |
| `chamberHeaterTarget`      | number | shown on the printers page (optional)                                       |

The Panda Breath does not report its power, and snapmaker2mqtt only knows whether it is switched to heating (auto
mode: while the bed target is at or above the heater threshold). Layra then counts the rated power you enter per
printer for that whole time, which is an upper bound because the heater cycles once the chamber is warm. For exact
values put the Panda Breath on a power meter plug and tick *inkl. Heizung* (same plug as the printer).

While a job runs, the heater power is integrated between state messages (gaps longer than 120 s are capped) and
stored with the job. Its energy is added to the electricity costs and shown separately. The quote calculator has an
optional average heater power as well.

## Filament dryers (optional)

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

## Power meter (optional)

Instead of the estimated printer power, Layra can use the real consumption from a power meter / smart plug that
publishes to MQTT (Tasmota, Shelly, Zigbee2MQTT, …). Set it per printer under *Einstellungen → Strommessgeräte*:

| Field          | Meaning                                                                                  |
|----------------|------------------------------------------------------------------------------------------|
| Topic          | MQTT topic of the meter (no wildcards)                                                   |
| Feld Leistung  | JSON path of the current power in W, e.g. `ENERGY.Power`; empty = the payload is the number |
| Feld Zähler    | optional JSON path of an energy counter, e.g. `ENERGY.Total`, preferred when set        |
| Einheit        | unit of the counter (`kWh` or `Wh`)                                                      |
| inkl. Heizung  | the chamber heater is on the same plug, so its energy is not added a second time         |

Templates for the common firmwares:

| Template     | Topic                          | Power          | Counter              |
|--------------|--------------------------------|----------------|----------------------|
| Tasmota      | `tele/<device>/SENSOR`         | `ENERGY.Power` | `ENERGY.Total` (kWh) |
| Shelly Gen2+ | `<device>/status/switch:0`     | `apower`       | `aenergy.total` (Wh) |
| Shelly Gen1  | `shellies/<device>/relay/0/power` | *(empty)*   | -                    |
| Zigbee2MQTT  | `zigbee2mqtt/<device>`         | `power`        | `energy` (kWh)       |

Only energy while a job of that printer runs is booked. With a counter, the difference between two messages is used
(resets are ignored); with power only, the last power value is integrated over time (gaps capped at 15 minutes; with
Tasmota a counter is recommended, its default telemetry interval is 5 minutes). Prints with meter data show the
measured kWh and the average printer power in the print history; the printers page shows the current power.

## AnkerMake / eufyMake printers (eufymake2mqtt)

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

- The printers have one toolhead and no RFID: choose the loaded spool on the printers page once. It stays assigned, and
  when a print starts without an assignment Layra takes the spool last used on that printer again.
- Filament comes from `filamentUsed` (with `filamentUnit`) of the 1001 message. A value that stays constant during the
  print is treated as the total of the file and booked along the progress; a growing value is booked as it is. If your
  firmware sends no filament value, the print is tracked with time and energy only and the filament stays at 0 g.
- A switched-off printer sends nothing. It is shown as off after 10 minutes without messages, and a print that has not
  reported for 20 minutes is closed (as finished if it was at ≥ 99 %, else as interrupted). A power meter plug works
  for these printers as well.
