# HTTP API

All data is available as JSON under `/api`. API clients send an API token (*Einstellungen → API-Tokens*) as
`Authorization: Bearer <token>`. Basic auth with a Layra user also works, as long as that user has no two-factor
authentication.

A token has one of two scopes:

| Scope | Access |
|---|---|
| `shop` | only `/api/shop/` |
| `admin` | the whole API except users, tokens and restoring backups |

## System, login and users

| Method and path | Description |
|---|---|
| `GET /api/health` | public, no login: `{status:"ok", app, version}` (monitoring; `version` only in the own network) |
| `GET /api/status` | header status: `{version, started, systems:[{key, name, level: ok/warn/bad/off, text, detail}]}` for MQTT, shop (asks `<shop url>/health.php`), eBay (refresh token valid, last sync) and backup (age of the last backup, WebDAV copy); `?fresh=1` checks again |
| `POST /api/auth/login`, `/logout`, `GET /api/auth/me` | session login (cookie): `{username, password, code?}` → `{ok, notice}`, or 401 `{error, code}` (`code: true` = the password is right, the code from the app or a recovery code is missing or wrong) |
| `GET/POST /api/auth/confirm` | password again: requests that need it answer 428 until `{password, code?}` was sent here (counts for 15 minutes); GET asks whether it still counts |
| `GET/POST/DELETE /api/auth/2fa`, `POST /api/auth/2fa/codes` | two-factor authentication: new secret `{secret, link, qr}` / switch on `{secret, code}` → recovery codes / switch off; new recovery codes |
| `GET /api/auth/devices`, `DELETE /api/auth/devices/{id}` | where the user is logged in / log out there |
| `GET/POST /api/users`, `PUT /api/users/{id}/password`, `DELETE /api/users/{id}` | user accounts |
| `GET/POST /api/tokens`, `DELETE /api/tokens/{id}` | API tokens (`{"name","scope":"shop"\|"admin"}`, the token is returned once) |
| `GET /api/todo` | what waits for the owner, most urgent first: `{todo:[{order_id, number, name, customer, source, key, title, hint, warn, state, due, days, tick, product_id, job_id}]}`; entries of articles, packaging material (`packaging_id`) and settings (`material`) have `order_id` 0, `tick` is the label of the button for steps that only need a tick; `version` is the running one |
| `GET/PUT /api/automation` | `{link_prints, stock_prints, quote_within, ship_within, holidays, remind_after, end_quotes, delete_requests_after}`, `holidays` = state whose public holidays are no working days (`"SL"`, `""` = only the nationwide ones) |
| `GET /api/handbook` | user manual (Markdown) |
| `GET/PUT /api/mail-settings`, `POST /api/mail-test` | SMTP and IMAP account, mails to customers, notices and reminder of the owner |
| `GET /api/inbox`, `POST /api/inbox/fetch` | mails that came in `{on, unread, status, keep_days, mails:[{id, order_id, order_number, kind: "mail"\|"auto"\|"fehler", from_name, from_email, reply_to, subject, text, full, sent, seen, answered, files}]}` / look for new ones now → `{found}` |
| `PUT/DELETE /api/inbox/{id}`, `PUT /api/inbox/{id}/order` | `{"seen":true}` / delete in Layra only / `{"order_id":2026122548213}` puts it to an order, `null` takes it away |
| `GET/POST /api/inbox/{id}/answer` | suggested answer / send it `{to, subject, body}` |
| `GET /api/inbox-files/{id}`, `POST /api/inbox-files/{id}/order` | download an attachment / copy it to the files of the order |
| `POST /api/reminder` | mail the owner now what is open, returns the number of `points` |

## Spools, printers and prints

| Method and path | Description |
|---|---|
| `GET /api/finance?period=2027-01` | revenue, costs and profit of a month or a year (`2027`), with the entries behind every amount; `stock` is the value of filament, finished pieces and packaging right now |
| `PUT /api/finance-settings` | `{"packaging": 0.8}`: packaging per parcel without material from the stock |
| `GET/POST /api/packaging`, `PUT/DELETE /api/packaging/{id}` | packaging material `{name, kind: "karton"\|"tasche"\|"produkt"\|"polster"\|"klebeband"\|"sonstiges", size:[l,w,h], unit, stock, price, per_parcel, min_stock, location, note, archived}`, `price` is for one unit |
| `POST /api/packaging/{id}/restock` | `{"amount": 25, "total": 14.9}`: more was bought, the price becomes the average |
| `POST /api/expenses`, `PUT/DELETE /api/expenses/{id}` | own costs `{name, amount, every: "einmalig"\|"monatlich"\|"jaehrlich", start, until, note}`; the list is in `GET /api/finance` |
| `GET /api/overview` | printers, live state, toolheads with spools; `month: {prints, cost}` since the first of the month without private prints |
| `GET/POST /api/spools` | inventory incl. summary / add spools (`count`, `sealed`: default true, `remaining_g` of an opened spool) |
| `PUT/DELETE /api/spools/{id}` | edit / delete a spool (`sealed`, `remaining_g` left out = unchanged) |
| `POST /api/spools/{id}/remaining` | `{"remaining_g": 420}` or `{"gross_g": 580}`, optional `empty_spool_g` |
| `POST /api/spools/{id}/full-weight` | `{"initial_g": 1000}`: correct the weight of the full spool, the rest stays |
| `GET/POST /api/filament-types` | filament types (templates) with stock / add one, without `color_name` for all colors, `price` 0 = entered for each spool |
| `PUT/DELETE /api/filament-types/{id}` | edit / delete a filament type (spools stay) |
| `GET/POST /api/shop-colors`, `PUT/DELETE /api/shop-colors/{id}` | colors customers can choose for their own models `{material, name, hex}`; `GET` returns `{colors, suggestions}` with the stock of each color and the colors in stock that are not listed yet |
| `POST /api/assign` | `{"printer":"u1","toolhead":0,"spool_id":3}`, opens a sealed spool |
| `GET /api/jobs?limit=200` | prints with usage and costs, archived ones included; `archived=true` or `false` gives only those, `model=5` the prints of a model, `free=true` those that can still go into an order |
| `PUT /api/jobs/archive` | `{"ids": [3, 4], "archived": true}` moves prints to the archive, `false` brings them back |
| `PUT /api/jobs/private` | `{"ids": [3], "private": true}` marks prints as private: not part of costs, orders and stock, but filament and learned values still count them |
| `POST /api/jobs/manual` | enter a print by hand (`name`, `printer`, `date`, `hours`, `filaments`, optional `order_id` or `private`) |
| `PUT/DELETE /api/jobs/{id}` | `{"note": "…", "cover": true, "layer_mm": 0.2}`, all but the note optional (`layer_mm: 0` = not known) / delete (credits the filament back) |
| `PUT /api/usages/{id}` | `{"spool_id": 3}`: move usage to another spool |
| `GET/PUT /api/settings` | cost settings |
| `GET /api/filament-colors` | colors to choose from, common ones and those of Bambu Lab: `[{vendor, material, subtype, colors:[{name, hex, family}]}]` |
| `GET/PUT /api/materials` | materials: `{name, density, heater}`, `heater` = needs a heated chamber (left out in a PUT = unchanged) |
| `PUT/DELETE /api/printers/{name}` | display name, power, chamber heater power |
| `POST /api/calculate` | quote calculator |
| `PUT /api/jobs/{id}/order` | `{"order_id": 7}` links a print to an order without a position, `null` takes the link away |
| `PUT /api/jobs/{id}/part` | `{"item_id": 12}` says which part of its order a linked print is for, `0` = several parts together, `null` = by its name |
| `PUT /api/jobs/{id}/stock` | `{"skip": true}`: the print of an article does not go on stock |

## eBay and Etsy

| Method and path | Description |
|---|---|
| `GET/PUT /api/ebay-settings` | eBay keys, policies, category, automation (no secrets returned); GET also returns `deletion:{url, token, checked, received}`, address and token for eBay's account deletion notices |
| `GET /api/ebay/consent`, `POST /api/ebay/connect` | eBay consent URL / exchange the code (`{"code": "<url or code>"}`) |
| `GET /api/ebay/policies` | business policies of the connected seller with what they say |
| `PUT /api/ebay/policies/{payment\|return}/{id}` | change a policy on eBay: `immediate`, or `days` and `payer` |
| `GET /api/shipping-methods/ebay-check` | Layra and eBay side by side: shipping, policies, listings, categories |
| `POST /api/shipping-methods/ebay-check` | carry out what the owner decided |
| `GET /api/ebay/categories?q=` | categories eBay suggests for a name: `{categories: [{id, name, path}], sandbox, error}` |
| `POST /api/ebay/specifics` | item specifics of a category: `{category_id (empty = settings), text, filaments, varies}` → `{category, specifics: [{name, required, recommended, required_from, multi, fixed, max_len, varies, values}], known, general, sandbox, error}` |
| `GET/POST /api/orders/{id}/ebay` | listing of an order (`?refresh=1` asks eBay) / list it |
| `POST /api/orders/{id}/ebay/end` | end the listing |
| `PUT/POST /api/products/{id}/ebay` | eBay settings of an article and sync / sync now. A new listing in place of an ended or running one needs `restart: true`, it may cost a fee |
| `POST /api/products/{id}/ebay/activate` | publish the eBay draft of an article (`draft: true` in the settings above) |
| `POST /api/products/ebay/refresh` | read sales / stock back from eBay |
| `POST /api/ebay/orders/sync` | fetch eBay orders now |
| `POST /api/orders/{id}/ebay/ship` | `{"carrier":"DHL","tracking":"…"}` report shipping to eBay |
| `GET/PUT /api/etsy-settings` | Etsy keys, shop, defaults and fees (no secrets returned) |
| `GET /api/etsy/consent`, `POST /api/etsy/connect` | Etsy consent URL (stores the PKCE verifier) / exchange the code (`{"code": "<callback url or code>"}`); `GET /etsy/callback` finishes it when the callback URL points at Layra |
| `GET /api/etsy/shop-data` | shipping profiles, return policies, processing profiles of the shop |
| `GET /api/etsy/taxonomy?q=` | search Etsy's seller categories |
| `PUT/POST /api/products/{id}/etsy` | Etsy settings of an article and sync / sync now |
| `POST /api/etsy/orders/sync` | fetch Etsy orders now and sync the articles |
| `POST /api/orders/{id}/etsy/ship` | `{"carrier":"DHL","tracking":"…"}` report shipping to Etsy |

## Orders, customers and invoices

| Method and path | Description |
|---|---|
| `GET /api/files/{id}/preview` | PNG preview of an order file that is a 3D model |
| `GET/POST /api/orders` | orders / create an order |
| `GET/PUT/DELETE /api/orders/{id}` | order with positions and invoices |
| `POST /api/orders/{id}/items` | `{"job_id": 7}` or `{"description":…,"unit_price":…}` |
| `PUT/DELETE /api/items/{id}` | edit / remove a position |
| `POST /api/items/{id}/move` | `{"dir": -1}` / `{"dir": 1}`: reorder |
| `POST /api/orders/print-price` | `{"job_ids": [3, 4], "order_id"?}` → `{cost, price, with_fees}`: what prints would be as positions, nothing is stored |
| `POST /api/orders/{id}/prints` | several prints at once: `{"job_ids": [3, 4], "how": "link"}` only links them, `items` makes each a position, `one` makes one position of all (`description`) |
| `POST /api/orders/{id}/products` | `{"product_id": 3, "quantity": 2}` |
| `POST /api/orders/{id}/copy` | copy an order |
| `GET /api/orders/{id}/quote` | quote as PDF |
| `GET /api/orders/{id}/delivery-note` | delivery note as PDF: the goods without prices, manufacturer, model numbers |
| `GET /api/orders/{id}/papers` | delivery note and, once there are some, the invoice and the letter in one PDF |
| `GET/PUT/POST /api/orders/{id}/letter` | letter in the parcel: `{text, standard, greeting, closing, ai_ready}` / save `{text}`, an empty one takes it out / have the AI write one `{hint}` → `{text}`, not saved yet |
| `POST /api/orders/{id}/steps` | tick a step of the flow off: `{"step":"packen","done":true}`; `bestand` with `book:true` puts the pieces back on stock, `nachdruck` (optional `item_id`) prints again, `zahlung` marks the invoice as paid, with `spaeter` the work goes on before that |
| `POST /api/orders/{id}/reopen` | take up a cancelled order again where it stood (not those bought on eBay or Etsy) |
| `POST /api/parcel` | parcel of one piece of an article `{calc?, parts?, product_id?}` → `{parcel, known, suggested, postage, unfit}`: weight and size as text, whether both are known, the cheapest shipping method that fits, else postage of DHL, reasons by the id of the methods that do not fit |
| `GET/POST /api/shipping-methods`, `PUT/DELETE /api/shipping-methods/{id}` | shipping methods `{name, price, cost, max_g, max_size:[l,w,h], service, …}`; the list adds `limits` (own or known by the name) and the `postage` of DHL |
| `POST /api/orders/{id}/slice` | read print time and filament from sliced files of the order: `{files:[id], item_id?, pieces?}` |
| `POST /api/orders/{id}/send-quote` | quote with one click `{ebay, shipping_id?}`: eBay listing, PDF and mail |
| `GET/POST /api/orders/{id}/message` | suggested mail `?kind=angebot\|rueckfrage\|absage` / send a question or refusal `{kind, mail, to, subject, body}` |
| `POST /api/orders/{id}/direct-sale` | the customer does not buy on eBay: `{payment:"ueberweisung"\|"paypal"\|"bar", paid, invoice, mail, address, email, shipping_id?}` ends the listing and writes the invoice (`shipping_id` 0 = picked up) |
| `PUT /api/orders/{id}/parcel` | `{"carrier":"DHL","tracking":"…"}` of a parcel that was not sold on eBay or Etsy |
| `PUT /api/orders/{id}/packaging` | `[{"id": 3, "amount": 1}]`: everything the order was packed with; the stock follows the difference. `GET /api/orders/{id}` has it in `packing`, with the carton that fits; `pieces` is the packaging the pieces from the stock already have, `add` what the others need |
| `PUT /api/orders/{id}/customer-mail` | send a waiting mail about the progress now or not at all: `{kind, send}`, `kind` from `flow.mail` of the order |
| `PUT /api/orders/{id}/discount` | `{"code":"DENNIS10"}` uses a discount code (empty removes it) |
| `GET/POST /api/discount-codes`, `PUT/DELETE /api/discount-codes/{id}` | discount codes `{code, kind:"prozent"\|"betrag", value, min_total, valid_from, valid_until, max_uses, active, note, ebay}`; list adds `uses`, `given`, `revenue`, `ebay_promotion_id`, `ebay_status`, `ebay_error`. `ebay:true` keeps an eBay coded coupon (Marketing API, private, all listings) in line |
| `POST /api/discount-codes/ebay-sync` | sync all eBay coupons now (else every 10 minutes) |
| `GET /api/customers` | customers of earlier orders |
| `GET /api/invoices/export.csv?year=2026` | invoices as CSV |
| `POST /api/orders/{id}/files`, `GET/DELETE /api/files/{id}` | files of an order (multipart upload) |
| `POST /api/orders/{id}/mail-quote`, `GET/POST /api/invoices/{id}/mail` | send quote / invoice as PDF `{to, subject, body}`, GET suggests the mail with the invoice |
| `POST /api/orders/{id}/invoice` | write an invoice `{date, service_date, note, payment, paid, mail, again}`, `mail` sends it to the customer; a second one for the same order needs `again: true` |
| `GET /api/invoices` | all invoices |
| `PUT /api/invoices/{id}` | `{"status":"bezahlt","paid_date":"2026-12-05"}` |
| `GET /api/invoices/{id}/pdf` | invoice as PDF |
| `GET/PUT /api/company` | company data for invoices |
| `GET/PUT/DELETE /api/company/logo` | logo (PUT the raw PNG bytes) |
| `GET/PUT /api/labels` | label sheets and design |
| `PUT /api/labels/ship-used` | `{used:[1,2]}` printed places of the sheet with shipping labels |
| `PUT /api/labels/product` | `{sheet, used, design}` sheet, printed places and design of the product labels |
| `GET /api/labels/product/rows?jobs=1,2&products=3&order=4` | suggested product labels `{name, filament, number, count}` |
| `POST /api/labels/product/preview` | `{sheet, design, rows}` → one label per row as SVG elements |
| `GET /api/labels/product/pdf?job=…` | product labels as PDF, `job` = JSON `{sheet, design, rows, start, used, outline}` |
| `POST /api/labels/preview` | `{sheet, design}` → one label as SVG elements |
| `GET /api/labels/pdf?job=…` | label sheets as PDF, `job` = JSON `{sheet, design, start, count, outline}` |

## Articles and stock

| Method and path | Description |
|---|---|
| `GET /api/inventory` | articles with stock/location/value, totals and the latest stock changes (`?product=` one article) |
| `POST /api/products/{id}/stock` | change the stock: `{delta, reason: druck/auftrag/manuell, note, job_id or job_ids, order_id, packaging: [{id, amount}], remember, packaging_back}`; eBay follows. `packaging` is what one piece is packed in (default: as set for the article), `remember` sets it for the article, `packaging_back` returns the material of pieces taken out |
| `PUT /api/products/{id}/packaging` | `{"items": [{"id": 3, "amount": 1}], "variant_id": null, "stock": true}`: what one piece is packed in, `stock` also packs the pieces that are there. Articles have it in `pack` |
| `GET/POST /api/jobs/{id}/split` | divide a print among several articles: `{parts:[{product_id, variant_id?, pieces, share?}], preview?}`, `share` in percent, left out it is worked out; without `product_id` a new article `{name, price, location}`. The pieces replace what was on stock from the print, no parts take it back. `preview` only returns share, grams, time and cost of each part. GET is the split so far or a proposal |
| `POST /api/products/{id}/images`, `GET/DELETE /api/product-images/{id}` | article pictures for eBay |
| `POST /api/text-images`, `GET /api/text-images/{id}` | picture for a description, which refers to it as `![](bild:{id})`. Unused ones are deleted after 2 days |
| `POST /api/description/preview` | `{text, title}` → `{html}`, the description as eBay gets it |
| `PUT /api/products/{id}/images/order` | picture order `{ids: [...]}` (first = title picture), pushed to eBay. With `?later=true` eBay gets it with the next change |
| `GET/POST/DELETE /api/products/{id}/model`, `GET /api/products/{id}/model/preview` | 3D model of an article (multipart, STL/3MF/OBJ/AMF); its rendered PNG preview is the article picture while it has no own pictures |
| `GET /api/products/{id}/model/cutout`, `GET /api/models/{id}/cutout`, `POST /api/pictures/model` (multipart) | 3D model without background, `?turn=30&down=25&side=0&colors=0:2f7f6d,1:ffffff` → `{png, size_mm, parts:[{name, filament, color, known}]}`: base64 PNG with the model on top and its shadow in the lower half; `colors` by index in `parts` |
| `POST /api/pictures/mask` | finds the object in a photo: raw PNG, 320 × 320 px → grey PNG, white on the object |
| `POST /api/pictures/background`, `GET /api/pictures/background/{id}` | background from OpenAI `{text, down, size_mm}` → `{id}`; the picture, 202 while it is being made |
| `POST /api/pictures/realistic` | has OpenAI rework a finished picture into a photo `{picture: data URL, finish: matt/seidig/glaenzend, photo, wish}` → `{id}`, fetched like a background |
| `POST /api/slice/read` | what sliced files (multipart) say about an article: `{name, details, print_pieces, mode, names:[{file, name}], variants, shortage, calc, parts}`, `calc` is `null` without values of a slicer; `parts` are the sizes `{mm, count}` in the 3D models among the files; `?mode=teile\|varianten\|einzeln` for several files |
| `POST /api/slice/calc` | calculates a print again (cost, price, fees); nothing is stored |
| `POST /api/model-measure` (multipart), `GET /api/models/{id}/measure`, `GET /api/products/{id}/model/measure` | `{volume_mm3, area_mm2, size_mm:[x,y,z]}` of a 3D model |
| `GET /api/model-estimate` | materials and qualities to choose from `{materials, material, qualities:[{key, name}], quality}` |
| `POST /api/model-estimate` | `{volume_mm3, area_mm2, size_mm, material, quality, color?, quantity?, channel?, shipping?}` → `{calc, fits}`: cost and price of an article before it is sliced, `quantity` are the pieces of one print; nothing is stored |
| `PUT /api/products/{id}/variants` | `{attrs:"Farbe, Größe", variants:[{id?, values, price, stock, image_id, model_id, cost, calc, base?, pieces?}]}` replaces the variants; `base` (place in the list, from 0) and `pieces` make it a set of another one, whose stock and cost it shares; `model_id` is a model of the library if the variant is another part than the article, `cost` and `calc` count only with it |
| `GET/POST /api/products`, `PUT/DELETE /api/products/{id}` | catalog articles; `stock: null` leaves the stock as it is; `?later=true` on `PUT` (also for the pictures and the model) if more changes follow: eBay gets all of them with the last one; with `on_request: true` the shop offers the article only on request (needs `shipping_id`) |
| `GET /api/article-requests` | requests from the shop for articles on request: `{waiting:[…], answered:[…], mail_ready, ebay_ready}`, answered ones for 28 days |
| `POST /api/article-requests/{id}/confirm` | puts the article on eBay for up to 28 days, or keeps its listing, and mails the link to the customer → `{url}` |
| `GET/POST /api/article-requests/{id}/message` | question or refusal: `GET ?kind=rueckfrage\|absage` suggests `{to, subject, body}`, `POST {kind, mail, to, subject, body}` sends it (`mail: false` with `absage`: no mail) |
| `PUT /api/products/{id}/favorite` | `{"favorite": true}`: the shop shows the article first on its start page |

## Shop settings, backups and reset

| Method and path | Description |
|---|---|
| `GET/PUT /api/shop-settings` | qualities (`surcharge_pct` = percent on top of the price, negative for a discount), estimate parameters |
| `GET /api/throughput` | print speed the shop estimate uses: `{materials:[{material, qualities:{key:{g_h, prints, exact}}}], prints, without_layer, min_prints}`; `prints: 0` = set by hand, `exact: false` = worked out from prints with another material or layer height |
| `GET/PUT /api/backup-settings` | backup interval, retention, folder, WebDAV (password never returned; empty keeps, `-` deletes); GET also returns `state` and `files` |
| `POST /api/backups` | make a backup now |
| `GET/DELETE /api/backups/{name}` | download / delete a backup ZIP |
| `POST /api/backups/{name}/restore` | restore a backup from the list (current state is backed up first) |
| `POST /api/backups/restore` | restore an uploaded backup ZIP (raw body) |
| `GET /api/reset` | areas that can be reset (`key, label, hint, on, count`) and running eBay/Etsy offers |
| `POST /api/reset` | `{areas, confirm: "zurücksetzen", force}`: end the offers, make a backup, empty the areas; settings stay |
| `POST /api/backup-webdav-test` | write and delete a test file in the WebDAV folder |

## Shop API

Used by the web shop, with a token of scope `shop` or `admin`.

| Method and path | Description |
|---|---|
| `GET /api/shop/ping` | `{status:"ok", app, version}`: Layra reachable and token valid (shop status line) |
| `GET /api/shop/listings` | `{sandbox, items:[{listing_id, product_id, url, favorite, attrs, values, variants:[{values, image}]}], custom:[listing_id]}`: eBay listings of articles Layra keeps online (`attrs` = names the variants differ in, `values` = what can be chosen for each of them, in the order of Layra, `variants` = the picture of every variant at eBay or null, `custom` = item numbers of custom-order offers, the shop hides them); the shop loads them by item number because eBay's search misses them (always in the sandbox) |
| `GET /api/shop/etsy` | `{connected, shop_name, shop_url, items:[{product_id, listing_id, url, title, description, price, currency, stock, attrs:[name], variants:[{values, price, stock, image}], images:[key], favorite}]}`: articles Layra keeps online on Etsy, newest first; `description` with `## ` headings and `- ` lists; the website shows them and links to Etsy for buying |
| `GET /api/shop/etsy/images/{product_id}/{key}` | a picture of such an article (key from `images`/`variants[].image`), 404 when the article is not on Etsy |
| `GET /api/shop/articles` | `{items:[{product_id, title, description, price, currency, shipping, attrs:[name], variants:[{id, values, price, image}], images:[key], favorite, custom_color, max_quantity, ebay_url, ebay_ends}]}`: articles that are only offered on request, newest first; `ebay_url` and `ebay_ends` (UTC) are `null` unless the article is on eBay right now; `custom_color` is the name of the property customers can ask for another color of, or `null` |
| `GET /api/shop/articles/images/{product_id}/{key}` | a picture of such an article, 404 when it is not offered on request |
| `POST /api/shop/article-requests` | `{product_id, variant_id, custom_color, quantity, name, email, message, language, reference}` → `{ok, mail:{customer, owner}}`: a request for such an article, `name` may be empty; with `custom_color: true` the message has to name the color; no order is created, and nothing goes to eBay before the owner confirms it |
| `GET /api/shop/options` | `{materials:[{name, density, colors:[{name, hex, available_g, in_stock}]}], fixed_colors, qualities:[{key, name, name_en, layer_mm, infill_pct}], max_size_mm, min_price, max_quantity, currency, small_business}`: the colors set for the shop (`fixed_colors: true`, `in_stock: false` = has to be bought first), without any everything in stock |
| `POST /api/shop/estimate` | `{volume_mm3, area_mm2, size_mm:[x,y,z], material, color, colors?, quality, quantity}` → `{grams, hours, price_per_piece, price, low, high, shipping, cost_per_piece, fits, available, binding:false}` (per piece: grams, hours; total: price, low, high). `shipping` comes on top: the price of the cheapest shipping method the parcel fits, `null` if it fits none. `colors` is for multicolor prints: the color names, `""` for one that is not decided yet; every color after the first adds the surcharge from the settings; `color` is then only the text shown in the order and the mails. Several files sold together (up to `max_items` of the options, 2.101.0 or newer): `{items:[{…}, …]}` → `{price, low, high, shipping, fits, available, binding:false, items:[{grams, hours, price, price_per_piece, fits, available}]}`, work per request, lowest price, fixed fee and shipping count once |
| `POST /api/shop/discount` | `{code, subtotal?}` → `{valid:true, code, kind:"prozent"\|"betrag", value, min_total, label, amount}` or `{valid:false, code, reason:"unknown"\|"inactive"\|"not_yet"\|"expired"\|"used_up"\|"min_total", message, min_total}` |
| `POST /api/shop/requests` | multipart: `data` (JSON `{reference, language, customer:{name, email, phone, address}, message, discount_code?, confirmed?, item:{file_name, color_slots?, …estimate fields}}`) and file `stl`, or for several files `items:[…]` instead of `item` and one file for each of them in the same order (`file0`, `file1`, …; all together ≤ 128 MB) → `{order_id, number, status, estimate, mail:{customer, owner}, discount, discount_error}` (a code that does not fit is noted in the order, the request still goes through). The same `reference` and e-mail again make no second order, the answer has `known: true`. `confirmed: true`: handed over later, the shop has already written to the customer, so Layra does not |
| `GET /api/shop/requests/{number}?email=…` | for the number of the order or the shop's `reference`: `{number, status, status_text, status_text_en, ebay_url, steps:[{key:"request"\|"quote"\|"purchase"\|"print"\|"shipping", state:"done"\|"current"\|"open", date, note:""\|"question"\|"payment"\|"transfer"\|"printing"\|"direct"\|"pickup"\|"ready"}], quote:{total, shipping, valid_until}, tracking:{carrier, number}, closed:""\|"expired"\|"declined"\|"cancelled"}` (`ebay_url` and `quote` while a listing is online, `steps` empty when closed, days as `YYYY-MM-DD`), 404 for unknown number or e-mail |
| `GET /api/shop/ebay-deletion?challenge_code=…` | `{challengeResponse}`: answer to eBay's check of the address for account deletion notices |
| `POST /api/shop/ebay-deletion` | such a notice, body and header `X-Ebay-Signature` exactly as eBay sent them → 204; 412 if it is not from eBay, 503 if it can't be handled now (eBay sends it again) |
| `POST /api/shop/preview` | multipart: one 3D file (STL, 3MF, OBJ, AMF, ≤ 64 MB) → PNG 1000×1000, drawn in the colors of the file (3MF materials, Bambu/Orca/PrusaSlicer filament colors and painted faces) |
