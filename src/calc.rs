//! Pure cost model for a single 3D print job.
//!
//! Kept free of any GUI code so it can be unit-tested and reused
//! (e.g. from a CLI or a web service later on).

use serde::{Deserialize, Serialize};

/// A filament profile (material + spool data) that can be reused across jobs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FilamentProfile {
    pub name: String,
    /// Price of one spool in EUR.
    pub spool_price: f64,
    /// Net filament weight of one spool in grams.
    pub spool_weight_g: f64,
}

impl FilamentProfile {
    /// Price per gram in EUR.
    pub fn price_per_g(&self) -> f64 {
        if self.spool_weight_g > 0.0 {
            self.spool_price / self.spool_weight_g
        } else {
            0.0
        }
    }
}

/// One filament used in a job (multi-material prints have several).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FilamentUsage {
    /// Index into the profile list.
    pub profile: usize,
    /// Filament used in grams (as reported by the slicer).
    pub grams: f64,
}

/// Machine-related settings that rarely change.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MachineSettings {
    /// Average power draw while printing, in watts.
    pub avg_power_w: f64,
    /// Electricity price in EUR per kWh.
    pub electricity_price_kwh: f64,
    /// Purchase price of the printer in EUR.
    pub printer_price: f64,
    /// Expected printer lifetime in print hours.
    pub lifetime_hours: f64,
    /// Maintenance / spare parts (nozzles, belts, PEI sheets, ...) in EUR per print hour.
    pub maintenance_per_hour: f64,
}

impl Default for MachineSettings {
    fn default() -> Self {
        Self {
            avg_power_w: 150.0,
            electricity_price_kwh: 0.35,
            printer_price: 1000.0,
            lifetime_hours: 5000.0,
            maintenance_per_hour: 0.05,
        }
    }
}

/// Business settings: labor, failure risk, margin.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BusinessSettings {
    /// Hourly rate for manual work (prep, post-processing) in EUR.
    pub hourly_rate: f64,
    /// Failure rate in percent; added as surcharge on production costs.
    pub failure_rate_pct: f64,
    /// Profit margin in percent on top of total cost.
    pub margin_pct: f64,
}

impl Default for BusinessSettings {
    fn default() -> Self {
        Self {
            hourly_rate: 20.0,
            failure_rate_pct: 10.0,
            margin_pct: 30.0,
        }
    }
}

/// Everything specific to one print job.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Job {
    pub name: String,
    pub print_hours: u32,
    pub print_minutes: u32,
    pub filaments: Vec<FilamentUsage>,
    /// Manual work (slicing, removal, support removal, sanding, ...) in minutes.
    pub labor_minutes: f64,
    /// Fixed extras such as packaging, magnets, inserts, in EUR.
    pub extras: f64,
    /// Number of identical parts produced by this print (for per-piece price).
    pub quantity: u32,
}

impl Default for Job {
    fn default() -> Self {
        Self {
            name: String::new(),
            print_hours: 2,
            print_minutes: 0,
            filaments: vec![FilamentUsage { profile: 0, grams: 50.0 }],
            labor_minutes: 10.0,
            extras: 0.0,
            quantity: 1,
        }
    }
}

impl Job {
    pub fn duration_hours(&self) -> f64 {
        self.print_hours as f64 + self.print_minutes as f64 / 60.0
    }
}

/// Computed cost breakdown, all values in EUR unless noted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Breakdown {
    pub filament_grams: f64,
    pub filament: f64,
    pub energy_kwh: f64,
    pub electricity: f64,
    pub depreciation: f64,
    pub maintenance: f64,
    /// Surcharge for failed prints (applies to filament, electricity and machine costs).
    pub failure: f64,
    pub labor: f64,
    pub extras: f64,
    /// Sum of all costs (break-even price).
    pub total_cost: f64,
    pub margin: f64,
    /// Suggested selling price for the whole job.
    pub price: f64,
    pub cost_per_piece: f64,
    pub price_per_piece: f64,
}

/// Calculate the full cost breakdown for a job.
pub fn calculate(
    job: &Job,
    profiles: &[FilamentProfile],
    machine: &MachineSettings,
    business: &BusinessSettings,
) -> Breakdown {
    let hours = job.duration_hours();

    let (filament_grams, filament) = job
        .filaments
        .iter()
        .fold((0.0, 0.0), |(g, c), usage| {
            let per_g = profiles.get(usage.profile).map_or(0.0, |p| p.price_per_g());
            (g + usage.grams, c + usage.grams * per_g)
        });

    let energy_kwh = machine.avg_power_w / 1000.0 * hours;
    let electricity = energy_kwh * machine.electricity_price_kwh;

    let depreciation = if machine.lifetime_hours > 0.0 {
        machine.printer_price / machine.lifetime_hours * hours
    } else {
        0.0
    };
    let maintenance = machine.maintenance_per_hour * hours;

    let production = filament + electricity + depreciation + maintenance;
    let failure = production * business.failure_rate_pct / 100.0;

    let labor = job.labor_minutes / 60.0 * business.hourly_rate;
    let extras = job.extras;

    let total_cost = production + failure + labor + extras;
    let margin = total_cost * business.margin_pct / 100.0;
    let price = total_cost + margin;

    let qty = job.quantity.max(1) as f64;

    Breakdown {
        filament_grams,
        filament,
        energy_kwh,
        electricity,
        depreciation,
        maintenance,
        failure,
        labor,
        extras,
        total_cost,
        margin,
        price,
        cost_per_piece: total_cost / qty,
        price_per_piece: price / qty,
    }
}

/// Built-in starter profiles; the user can edit them in the GUI.
pub fn default_profiles() -> Vec<FilamentProfile> {
    vec![
        FilamentProfile { name: "PLA".into(), spool_price: 20.0, spool_weight_g: 1000.0 },
        FilamentProfile { name: "PETG".into(), spool_price: 22.0, spool_weight_g: 1000.0 },
        FilamentProfile { name: "TPU".into(), spool_price: 30.0, spool_weight_g: 1000.0 },
        FilamentProfile { name: "ABS/ASA".into(), spool_price: 25.0, spool_weight_g: 1000.0 },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    #[test]
    fn full_example() {
        let profiles = vec![
            FilamentProfile { name: "PLA".into(), spool_price: 20.0, spool_weight_g: 1000.0 },
            FilamentProfile { name: "PETG".into(), spool_price: 25.0, spool_weight_g: 1000.0 },
        ];
        let machine = MachineSettings {
            avg_power_w: 200.0,
            electricity_price_kwh: 0.30,
            printer_price: 1000.0,
            lifetime_hours: 5000.0,
            maintenance_per_hour: 0.10,
        };
        let business = BusinessSettings { hourly_rate: 30.0, failure_rate_pct: 10.0, margin_pct: 50.0 };
        let job = Job {
            name: "Test".into(),
            print_hours: 5,
            print_minutes: 0,
            filaments: vec![
                FilamentUsage { profile: 0, grams: 100.0 },
                FilamentUsage { profile: 1, grams: 40.0 },
            ],
            labor_minutes: 30.0,
            extras: 1.0,
            quantity: 2,
        };

        let b = calculate(&job, &profiles, &machine, &business);
        approx(b.filament_grams, 140.0);
        approx(b.filament, 2.0 + 1.0); // 100g*0.02 + 40g*0.025
        approx(b.energy_kwh, 1.0); // 200W * 5h
        approx(b.electricity, 0.30);
        approx(b.depreciation, 1.0); // 0.2 EUR/h * 5h
        approx(b.maintenance, 0.5);
        approx(b.failure, 0.48); // 10% of 4.80
        approx(b.labor, 15.0);
        approx(b.total_cost, 4.80 + 0.48 + 15.0 + 1.0);
        approx(b.price, b.total_cost * 1.5);
        approx(b.price_per_piece, b.price / 2.0);
    }

    #[test]
    fn zero_quantity_and_lifetime_are_safe() {
        let job = Job { quantity: 0, ..Job::default() };
        let machine = MachineSettings { lifetime_hours: 0.0, ..MachineSettings::default() };
        let b = calculate(&job, &default_profiles(), &machine, &BusinessSettings::default());
        assert!(b.price_per_piece.is_finite());
        approx(b.depreciation, 0.0);
    }

    #[test]
    fn missing_profile_counts_as_free() {
        let job = Job {
            filaments: vec![FilamentUsage { profile: 99, grams: 10.0 }],
            ..Job::default()
        };
        let b = calculate(&job, &default_profiles(), &MachineSettings::default(), &BusinessSettings::default());
        approx(b.filament, 0.0);
        approx(b.filament_grams, 10.0);
    }
}
