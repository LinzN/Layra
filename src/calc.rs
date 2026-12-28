//! Pure cost model. No I/O, fully unit-tested.

use serde::{Deserialize, Serialize};

/// Global settings that apply to every print (editable in the web UI).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Electricity price in EUR per kWh.
    pub electricity_price_kwh: f64,
    /// Average printer power draw in watts, used when a printer has no own value.
    pub default_power_w: f64,
    /// Purchase price of one printer in EUR.
    pub printer_price: f64,
    /// Expected printer lifetime in print hours.
    pub lifetime_hours: f64,
    /// Maintenance / spare parts in EUR per print hour.
    pub maintenance_per_hour: f64,
    /// Hourly rate for manual work in EUR.
    pub hourly_rate: f64,
    /// Failure surcharge in percent on production costs (calculator only).
    pub failure_rate_pct: f64,
    /// Profit margin in percent.
    pub margin_pct: f64,
    /// Spools below this remaining weight (grams) are flagged as low.
    pub low_stock_g: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            electricity_price_kwh: 0.35,
            default_power_w: 150.0,
            printer_price: 1000.0,
            lifetime_hours: 5000.0,
            maintenance_per_hour: 0.05,
            hourly_rate: 20.0,
            failure_rate_pct: 10.0,
            margin_pct: 30.0,
            low_stock_g: 150.0,
        }
    }
}

impl Settings {
    /// Machine wear (depreciation + maintenance) per print hour.
    pub fn wear_per_hour(&self) -> f64 {
        let depreciation = if self.lifetime_hours > 0.0 {
            self.printer_price / self.lifetime_hours
        } else {
            0.0
        };
        depreciation + self.maintenance_per_hour
    }
}

/// Grams of filament for a given length.
///
/// `mm` filament length, `diameter_mm` filament diameter, `density` in g/cm³.
pub fn mm_to_grams(mm: f64, diameter_mm: f64, density: f64) -> f64 {
    let radius = diameter_mm / 2.0;
    let volume_cm3 = mm * std::f64::consts::PI * radius * radius / 1000.0;
    volume_cm3 * density
}

/// Costs of a tracked print, derived from its actual duration and filament.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct JobCost {
    pub filament: f64,
    /// Total energy (printer + chamber heater).
    pub energy_kwh: f64,
    /// Share of the chamber heater in `energy_kwh`.
    pub heater_kwh: f64,
    /// `true` if the printer's energy comes from a power meter instead of the estimate.
    pub measured: bool,
    /// Average printer power during the print (measured or configured), in W.
    pub avg_power_w: f64,
    pub electricity: f64,
    pub wear: f64,
    pub total: f64,
    /// Total incl. margin – suggested selling price.
    pub suggested_price: f64,
}

/// Measured energy of a print from a power meter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metered {
    /// Energy measured during the print in Wh.
    pub wh: f64,
    /// The meter also powers the chamber heater (its energy is already contained).
    pub includes_heater: bool,
}

/// Cost of a finished (or running) print.
///
/// `power_w` is the estimated printer power, used when no meter reading exists.
/// `heater_wh` is the energy of an optional chamber heater, `metered` the reading
/// of an optional power meter.
pub fn job_cost(
    filament_cost: f64,
    print_seconds: f64,
    power_w: f64,
    heater_wh: f64,
    metered: Option<Metered>,
    s: &Settings,
) -> JobCost {
    let hours = print_seconds.max(0.0) / 3600.0;
    let heater_kwh = heater_wh.max(0.0) / 1000.0;
    let (printer_kwh, energy_kwh) = match metered {
        Some(m) if m.includes_heater => {
            let total = m.wh.max(0.0) / 1000.0;
            ((total - heater_kwh).max(0.0), total.max(heater_kwh))
        }
        Some(m) => (m.wh.max(0.0) / 1000.0, m.wh.max(0.0) / 1000.0 + heater_kwh),
        None => (power_w / 1000.0 * hours, power_w / 1000.0 * hours + heater_kwh),
    };
    let electricity = energy_kwh * s.electricity_price_kwh;
    let wear = s.wear_per_hour() * hours;
    let total = filament_cost + electricity + wear;
    JobCost {
        filament: filament_cost,
        energy_kwh,
        heater_kwh,
        measured: metered.is_some(),
        avg_power_w: if hours > 0.0 { printer_kwh * 1000.0 / hours } else { 0.0 },
        electricity,
        wear,
        total,
        suggested_price: total * (1.0 + s.margin_pct / 100.0),
    }
}

/// Fees of a sales channel (eBay, Etsy) per order: total × `rate` + `fixed`, or `fixed_high`
/// above `limit`. The total is what the buyer pays, shipping included.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChannelFees {
    pub rate: f64,
    pub fixed: f64,
    pub fixed_high: f64,
    pub limit: f64,
}

impl ChannelFees {
    pub fn fee(&self, total: f64) -> f64 {
        if !total.is_finite() || total <= 0.0 {
            return 0.0;
        }
        total * self.rate + if total > self.limit { self.fixed_high } else { self.fixed }
    }

    /// Lowest price (full cents) of something that is added to an order of `before` (shipping
    /// included) and leaves `net`: the order pays its fixed fee already.
    pub fn add_up(&self, net: f64, before: f64) -> f64 {
        if net <= 0.0 || self.rate >= 1.0 {
            return net.max(0.0);
        }
        let mut p = net / (1.0 - self.rate);
        if before <= self.limit && before + p > self.limit {
            p = (net + self.fixed_high - self.fixed) / (1.0 - self.rate);
        }
        (p * 100.0 - 1e-6).ceil() / 100.0
    }

    /// Lowest price (full cents) that leaves `net` after the fees on price + `shipping`.
    pub fn gross_up(&self, net: f64, shipping: f64) -> f64 {
        if net <= 0.0 || self.rate >= 1.0 {
            return net.max(0.0);
        }
        let solve = |fixed: f64| (net + shipping * self.rate + fixed) / (1.0 - self.rate);
        let low = solve(self.fixed);
        let high = solve(self.fixed_high);
        let p = if low + shipping <= self.limit { low } else if high + shipping > self.limit { high } else { low.max(high) };
        let mut p = (p * 100.0 - 1e-6).ceil() / 100.0;
        // rounding and the step at the limit: make sure the rest really covers `net`
        while p + shipping - self.fee(p + shipping) < net - 1e-9 {
            p += 0.01;
        }
        p
    }
}

/// One filament line in a calculator request.
#[derive(Clone, Debug, Deserialize)]
pub struct CalcFilament {
    pub grams: f64,
    pub price_per_kg: f64,
}

/// Request of the manual quote calculator.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct CalcRequest {
    pub hours: f64,
    pub minutes: f64,
    pub filaments: Vec<CalcFilament>,
    pub labor_minutes: f64,
    pub extras: f64,
    pub quantity: u32,
    /// Printer power; falls back to the global default.
    pub power_w: Option<f64>,
    /// Average power of a chamber heater during the print (0 / none = no heater).
    pub heater_w: Option<f64>,
    /// Printer the print is planned on (for the learned power; empty = any).
    pub printer: Option<String>,
    /// Main material (for the learned power).
    pub material: Option<String>,
    /// Printed with the active cover (`None` = as the printer is set up).
    pub cover: Option<bool>,
    /// Heater power learned from earlier prints (else its rated power), used when `heater_w` is none.
    #[serde(skip)]
    pub learned_heater_w: Option<f64>,
    /// Sales channel: "direkt" (default), "ebay" or "etsy".
    pub channel: Option<String>,
    /// Shipping the buyer pays per sale; the channel's fees are charged on it, too.
    pub shipping: f64,
    /// Fees of `channel`, filled in from its settings.
    #[serde(skip)]
    pub fees: Option<ChannelFees>,
}

impl Default for CalcRequest {
    fn default() -> Self {
        Self {
            hours: 0.0,
            minutes: 0.0,
            filaments: Vec::new(),
            labor_minutes: 0.0,
            extras: 0.0,
            quantity: 1,
            power_w: None,
            heater_w: None,
            printer: None,
            material: None,
            cover: None,
            learned_heater_w: None,
            channel: None,
            shipping: 0.0,
            fees: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct CalcResult {
    pub filament_grams: f64,
    pub filament: f64,
    pub energy_kwh: f64,
    pub electricity: f64,
    pub wear: f64,
    pub failure: f64,
    pub labor: f64,
    pub extras: f64,
    pub total_cost: f64,
    pub margin: f64,
    pub price: f64,
    pub cost_per_piece: f64,
    pub price_per_piece: f64,
    /// Printer power used for the electricity, in W.
    pub printer_w: f64,
    /// Chamber heater power used, in W.
    pub heater_w: f64,
    /// Where the printer power comes from (empty = settings, else learned basis).
    pub printer_basis: String,
    pub heater_basis: String,
    /// The material needs the heater, but its power is not known: it is missing in the price.
    pub heater_missing: bool,
    /// Sales channel the price is for ("direkt", "ebay", "etsy").
    pub channel: String,
    /// Price per piece before the channel's fees (= selling directly).
    pub price_direct_per_piece: f64,
    /// Channel fees for selling one piece (on price + shipping), already in the price.
    pub fee_per_piece: f64,
    pub fee: f64,
    pub shipping: f64,
}

/// Quote calculator: like a tracked job plus labor, extras and failure surcharge.
pub fn calculate(req: &CalcRequest, s: &Settings) -> CalcResult {
    let hours = req.hours.max(0.0) + req.minutes.max(0.0) / 60.0;
    let (filament_grams, filament) = req.filaments.iter().fold((0.0, 0.0), |(g, c), f| {
        (g + f.grams, c + f.grams * f.price_per_kg / 1000.0)
    });
    let printer_w = req.power_w.unwrap_or(s.default_power_w).max(0.0);
    let heater_w = req.heater_w.or(req.learned_heater_w).unwrap_or(0.0).max(0.0);
    let power = printer_w + heater_w;
    let energy_kwh = power / 1000.0 * hours;
    let electricity = energy_kwh * s.electricity_price_kwh;
    let wear = s.wear_per_hour() * hours;
    let production = filament + electricity + wear;
    let failure = production * s.failure_rate_pct / 100.0;
    let labor = req.labor_minutes.max(0.0) / 60.0 * s.hourly_rate;
    let extras = req.extras.max(0.0);
    let total_cost = production + failure + labor + extras;
    let margin = total_cost * s.margin_pct / 100.0;
    let direct = total_cost + margin;
    let qty = req.quantity.max(1) as f64;
    // the channel's fees go on top, so the margin stays: each piece is one sale incl. shipping
    let shipping = req.shipping.max(0.0);
    let channel = req.channel.as_deref().filter(|c| matches!(*c, "ebay" | "etsy")).unwrap_or("direkt");
    let (price_per_piece, fee_per_piece) = match req.fees.filter(|_| channel != "direkt") {
        Some(f) if direct > 0.0 => {
            let p = f.gross_up(direct / qty, shipping);
            (p, f.fee(p + shipping))
        }
        _ => (direct / qty, 0.0),
    };
    let price = price_per_piece * qty;
    CalcResult {
        filament_grams,
        filament,
        energy_kwh,
        electricity,
        wear,
        failure,
        labor,
        extras,
        total_cost,
        margin,
        price,
        cost_per_piece: total_cost / qty,
        price_per_piece,
        printer_w,
        heater_w,
        printer_basis: String::new(),
        heater_basis: String::new(),
        heater_missing: false,
        channel: channel.to_string(),
        price_direct_per_piece: direct / qty,
        fee_per_piece,
        fee: fee_per_piece * qty,
        shipping,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }

    #[test]
    fn grams_from_length() {
        // 1 m of 1.75 mm PLA (1.24 g/cm³) ≈ 2.98 g
        approx((mm_to_grams(1000.0, 1.75, 1.24) * 100.0).round() / 100.0, 2.98);
    }

    #[test]
    fn job_cost_example() {
        let s = Settings {
            electricity_price_kwh: 0.30,
            printer_price: 1000.0,
            lifetime_hours: 5000.0,
            maintenance_per_hour: 0.10,
            margin_pct: 50.0,
            ..Settings::default()
        };
        let c = job_cost(3.0, 5.0 * 3600.0, 200.0, 0.0, None, &s);
        approx(c.energy_kwh, 1.0);
        approx(c.electricity, 0.30);
        approx(c.wear, 1.5);
        approx(c.total, 4.8);
        approx(c.suggested_price, 7.2);
    }

    #[test]
    fn calculator_example() {
        let s = Settings {
            electricity_price_kwh: 0.30,
            default_power_w: 200.0,
            printer_price: 1000.0,
            lifetime_hours: 5000.0,
            maintenance_per_hour: 0.10,
            hourly_rate: 30.0,
            failure_rate_pct: 10.0,
            margin_pct: 50.0,
            low_stock_g: 0.0,
        };
        let req = CalcRequest {
            hours: 5.0,
            minutes: 0.0,
            filaments: vec![
                CalcFilament { grams: 100.0, price_per_kg: 20.0 },
                CalcFilament { grams: 40.0, price_per_kg: 25.0 },
            ],
            labor_minutes: 30.0,
            extras: 1.0,
            quantity: 2,
            power_w: None,
            heater_w: None,
            ..CalcRequest::default()
        };
        let r = calculate(&req, &s);
        approx(r.filament, 3.0);
        approx(r.failure, 0.48);
        approx(r.total_cost, 4.8 + 0.48 + 15.0 + 1.0);
        approx(r.price_per_piece, r.total_cost * 1.5 / 2.0);
    }

    #[test]
    fn heater_energy_is_added() {
        let s = Settings { electricity_price_kwh: 0.30, ..Settings::default() };
        let c = job_cost(0.0, 3600.0, 200.0, 500.0, None, &s);
        approx(c.heater_kwh, 0.5);
        approx(c.energy_kwh, 0.7);
        approx(c.electricity, 0.21);
        let r = calculate(&CalcRequest { hours: 2.0, power_w: Some(100.0), heater_w: Some(250.0), ..CalcRequest::default() }, &s);
        approx(r.energy_kwh, 0.7);
    }

    #[test]
    fn meter_replaces_estimate() {
        let s = Settings { electricity_price_kwh: 0.30, ..Settings::default() };
        // 2 h, estimate would be 200 W = 0.4 kWh; the meter measured 0.3 kWh
        let c = job_cost(0.0, 7200.0, 200.0, 0.0, Some(Metered { wh: 300.0, includes_heater: false }), &s);
        assert!(c.measured);
        approx(c.energy_kwh, 0.3);
        approx(c.avg_power_w, 150.0);
        // separate heater is added on top
        let c = job_cost(0.0, 7200.0, 200.0, 500.0, Some(Metered { wh: 300.0, includes_heater: false }), &s);
        approx(c.energy_kwh, 0.8);
        approx(c.heater_kwh, 0.5);
        // heater behind the same meter is already contained
        let c = job_cost(0.0, 7200.0, 200.0, 500.0, Some(Metered { wh: 800.0, includes_heater: true }), &s);
        approx(c.energy_kwh, 0.8);
        approx(c.avg_power_w, 150.0);
        approx(c.electricity, 0.24);
    }

    #[test]
    fn channel_fees_go_on_top() {
        let s = Settings { margin_pct: 30.0, ..Settings::default() };
        // eBay business seller: 14 % + 0.35 € up to 10 €, 0.45 € above
        let ebay = ChannelFees { rate: 0.14, fixed: 0.35, fixed_high: 0.45, limit: 10.0 };
        let req = CalcRequest { extras: 10.0, channel: Some("ebay".into()), shipping: 4.0, fees: Some(ebay), ..CalcRequest::default() };
        let r = calculate(&req, &s);
        approx(r.price_direct_per_piece, 13.0);
        // what is left after the fees on price + shipping covers the direct price
        assert!(r.price_per_piece + 4.0 - ebay.fee(r.price_per_piece + 4.0) >= 13.0 + 4.0 - 1e-9);
        assert!(r.price_per_piece - 0.01 + 4.0 - ebay.fee(r.price_per_piece - 0.01 + 4.0) < 17.0, "lowest such price");
        approx(r.fee_per_piece, ebay.fee(r.price_per_piece + 4.0));
        approx(r.margin, 3.0);
        // two pieces: each piece is one sale
        let r2 = calculate(&CalcRequest { quantity: 2, extras: 20.0, ..req.clone() }, &s);
        approx(r2.price_per_piece, r.price_per_piece);
        approx(r2.fee, 2.0 * r.fee_per_piece);
        // small order below the limit uses the small fixed fee
        let p = ebay.gross_up(5.0, 0.0);
        approx(p, 6.23);
        // selling directly: no fees, even with fees given
        let d = calculate(&CalcRequest { channel: Some("direkt".into()), ..req }, &s);
        approx(d.price_per_piece, 13.0);
        approx(d.fee, 0.0);
    }

    #[test]
    fn zero_lifetime_is_safe() {
        let s = Settings { lifetime_hours: 0.0, maintenance_per_hour: 0.0, ..Settings::default() };
        approx(s.wear_per_hour(), 0.0);
    }
}
