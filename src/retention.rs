//! Deletes requests from the shop that never became an order, with files, mails and address. The
//! privacy policy of the shop promises that.

use crate::db::{Db, DbResult};
use crate::orders::{order_number, Order};
use chrono::{DateTime, Duration, Utc};
use std::sync::Arc;

/// Fewest days a request is kept.
pub const MIN_DAYS: u32 = 30;

/// Requests older than `days` that were not bought and can't be bought any more.
fn outdated(db: &Db, days: u32, now: DateTime<Utc>) -> DbResult<Vec<Order>> {
    let before = (now - Duration::days(days as i64)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let invoiced: Vec<i64> = db.invoices()?.into_iter().filter_map(|i| i.order_id).collect();
    let mut list = Vec::new();
    for o in db.orders()? {
        if o.source != "shop" || !matches!(o.status.as_str(), "anfrage" | "angebot" | "storniert") || o.created >= before || invoiced.contains(&o.id) {
            continue;
        }
        let listing = db.ebay_listing(o.id);
        if db.bought_on_ebay(o.id)? || db.etsy_order_for(o.id).is_some() || listing.as_ref().is_some_and(|l| matches!(l.status.as_str(), "aktiv" | "verkauft")) {
            continue;
        }
        let mails = db.mail_log(o.id)?;
        let valid = crate::quotes::sent_at(&mails, listing.as_ref()).and_then(|t| crate::quotes::period(db, t, listing.as_ref())).is_some_and(|(_, until)| until >= now.date_naive());
        if !(valid && o.status == "angebot") {
            list.push(o);
        }
    }
    Ok(list)
}

/// Deletes what is due. Returns how many requests that were.
fn clean_up(db: &Db, now: DateTime<Utc>) -> DbResult<usize> {
    let days = db.automation().delete_requests_after;
    if days == 0 {
        return Ok(0);
    }
    let list = outdated(db, days.max(MIN_DAYS), now)?;
    for o in &list {
        db.delete_order(o.id)?;
        tracing::info!("Anfrage {} vom {} gelöscht, sie ist älter als {days} Tage", order_number(o.id), o.created.get(..10).unwrap_or(""));
    }
    Ok(list.len())
}

/// Once a day.
pub async fn run(db: Arc<Db>) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
        if let Err(e) = clean_up(&db, Utc::now()) {
            tracing::warn!("Alte Anfragen löschen: {e}");
        }
        if let Err(e) = crate::article_requests::clean_up(&db, Utc::now()) {
            tracing::warn!("Alte Artikelanfragen löschen: {e}");
        }
        if let Err(e) = crate::ebay_deletion::clean_up(&db, Utc::now()) {
            tracing::warn!("Daten gelöschter eBay-Konten: {e}");
        }
        if let Err(e) = crate::description::clean_up(&db, Utc::now()) {
            tracing::warn!("Alte Bilder aus Beschreibungen: {e}");
        }
        tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ebay::Listing;
    use crate::orders::{InvoiceInput, ItemInput, OrderInput};
    use crate::workflow::Automation;

    #[test]
    fn only_old_requests_without_a_purchase_go() {
        let db = Db::open_memory();
        let now = Utc::now();
        let order = |source: &str, reference: &str, status: &str| {
            let input = OrderInput { title: reference.into(), customer_name: "Max Muster".into(), customer_email: "max@example.org".into(), ..Default::default() };
            let id = db.create_request(&input, source, reference, "", "de").unwrap();
            db.add_item(id, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(1.0), unit_price: 15.0, ..Default::default() }).unwrap();
            db.add_file(id, "halter.stl", "model/stl", b"solid").unwrap();
            db.log_mail(Some(id), "bestaetigung", "max@example.org", "Deine Anfrage", None);
            db.set_order_status(id, status).unwrap();
            id
        };
        let listing = |id: i64, status: &str| Listing {
            order_id: id, sku: "x".into(), offer_id: "O".into(), listing_id: "1".into(), url: String::new(), price: 15.0,
            status: status.into(), error: String::new(), checked: String::new(), created: "2020-01-01T08:00:00Z".into(),
        };
        let gone = [order("shop", "r1", "storniert"), order("shop", "r2", "anfrage"), order("shop", "r3", "angebot")];
        db.save_listing(&listing(gone[0], "beendet")).unwrap();
        let sold = order("shop", "r4", "abgerechnet");
        let own = order("", "", "storniert");
        let online = order("shop", "r5", "angebot");
        db.save_listing(&listing(online, "aktiv")).unwrap();
        let invoiced = order("shop", "r6", "offen");
        db.create_invoice(invoiced, &InvoiceInput::default()).unwrap();
        db.set_order_status(invoiced, "storniert").unwrap();
        // the purchase was cancelled and nobody took the second quote
        let bought = order("shop", "r8", "storniert");
        let purchase = serde_json::json!({
            "orderId": "1-1", "orderPaymentStatus": "PAID", "orderFulfillmentStatus": "NOT_STARTED", "cancelStatus": { "cancelState": "CANCELED" },
            "pricingSummary": { "total": { "value": "15.00" } }, "lineItems": [{ "sku": format!("LAYRA-A{bought}-1"), "quantity": 1 }],
        });
        crate::ebay_orders::import(&db, &purchase).unwrap();
        crate::workflow::reopen(&db, bought).unwrap();
        db.set_order_status(bought, "storniert").unwrap();
        assert!(db.ebay_order_for(bought).is_none());

        assert_eq!(clean_up(&db, now).unwrap(), 0, "all are from today");
        // a quote from yesterday is still good
        let later = now + Duration::days(181);
        assert_eq!(clean_up(&db, later).unwrap(), 3);
        let left: Vec<i64> = db.orders().unwrap().iter().map(|o| o.id).collect();
        assert!(gone.iter().all(|id| !left.contains(id)) && [sold, own, online, invoiced, bought].iter().all(|id| left.contains(id)));
        for id in gone {
            assert!(db.files(id).unwrap().is_empty() && db.mail_log(id).unwrap().is_empty() && db.ebay_listing(id).is_none());
        }
        assert_eq!(db.mail_log(sold).unwrap().len(), 1);

        db.save_automation(&Automation { delete_requests_after: 0, ..Default::default() }).unwrap();
        order("shop", "r7", "storniert");
        assert_eq!(clean_up(&db, later).unwrap(), 0, "switched off");
    }

    #[test]
    fn a_quote_that_can_still_be_taken_stays() {
        let db = Db::open_memory();
        let id = db.create_request(&OrderInput { title: "x".into(), customer_name: "Max".into(), ..Default::default() }, "shop", "r1", "", "de").unwrap();
        db.set_order_status(id, "angebot").unwrap();
        db.c().execute("UPDATE orders SET created = '2020-01-01T08:00:00Z'", crate::sql::params![]).unwrap();
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        assert_eq!(clean_up(&db, Utc::now()).unwrap(), 0);
        assert_eq!(clean_up(&db, Utc::now() + Duration::days(60)).unwrap(), 1);
    }
}
