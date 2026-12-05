//! Layra – 3D print cost calculator with a native GUI (egui/eframe).
//!
//! All inputs are persisted automatically between sessions
//! (eframe persistence, stored in the OS app-data directory).

// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod calc;

use calc::{
    calculate, default_profiles, BusinessSettings, FilamentProfile, FilamentUsage, Job,
    MachineSettings,
};
use eframe::egui;
use serde::{Deserialize, Serialize};

const APP_NAME: &str = "Layra";
const STORAGE_KEY: &str = "layra_state";

/// Complete persisted application state.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct AppState {
    profiles: Vec<FilamentProfile>,
    machine: MachineSettings,
    business: BusinessSettings,
    job: Job,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            profiles: default_profiles(),
            machine: MachineSettings::default(),
            business: BusinessSettings::default(),
            job: Job::default(),
        }
    }
}

struct LayraApp {
    state: AppState,
    /// Short feedback message shown after copying, with expiry time.
    toast: Option<(String, f64)>,
}

impl LayraApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let state = cc
            .storage
            .and_then(|s| eframe::get_value::<AppState>(s, STORAGE_KEY))
            .unwrap_or_default();
        Self { state, toast: None }
    }
}

/// Format an amount in German style: "1.234,56 €".
fn eur(v: f64) -> String {
    format!("{} €", de_number(v, 2))
}

/// Format a number with German decimal comma and thousands separator.
fn de_number(v: f64, decimals: usize) -> String {
    let s = format!("{:.*}", decimals, v.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(c);
    }
    let sign = if v < 0.0 && s.chars().any(|c| c != '0' && c != '.') { "-" } else { "" };
    if frac.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped},{frac}")
    }
}

/// Format a value for an input field: German comma, trailing zeros trimmed, max 3 decimals.
fn de_input(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.replace('.', ",")
}

/// Parse user input that may use a German decimal comma (e.g. "0,35").
fn parse_de(text: &str) -> Option<f64> {
    let cleaned: String = text
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, ',' | '.' | '-'))
        .collect();
    cleaned.replace(',', ".").parse().ok()
}

/// Light / dark / system theme switch using plain text labels.
fn theme_selector(ui: &mut egui::Ui) {
    let current = ui.ctx().options(|o| o.theme_preference);
    // Right-to-left layout: add in reverse order.
    for (pref, label) in [
        (egui::ThemePreference::Dark, "Dunkel"),
        (egui::ThemePreference::Light, "Hell"),
        (egui::ThemePreference::System, "System"),
    ] {
        if ui.selectable_label(current == pref, label).clicked() {
            ui.ctx().set_theme(pref);
        }
    }
}

/// A labelled numeric input row inside a `Grid`.
fn num_row(ui: &mut egui::Ui, label: &str, value: &mut f64, speed: f64, suffix: &str, max: f64) {
    ui.label(label);
    ui.add(
        egui::DragValue::new(value)
            .speed(speed)
            .range(0.0..=max)
            .suffix(suffix)
            .custom_formatter(|n, _| de_input(n))
            .custom_parser(parse_de),
    );
    ui.end_row();
}

impl LayraApp {
    fn job_ui(&mut self, ui: &mut egui::Ui) {
        let job = &mut self.state.job;
        egui::Grid::new("job_grid").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
            ui.label("Bezeichnung");
            ui.add(egui::TextEdit::singleline(&mut job.name).hint_text("z. B. Halterung v2"));
            ui.end_row();

            ui.label("Druckdauer");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut job.print_hours).range(0..=999).suffix(" h"));
                ui.add(egui::DragValue::new(&mut job.print_minutes).range(0..=59).suffix(" min"));
            });
            ui.end_row();

            ui.label("Stückzahl pro Druck");
            ui.add(egui::DragValue::new(&mut job.quantity).range(1..=10_000).suffix(" Stk."));
            ui.end_row();

            num_row(ui, "Arbeitszeit (Vor-/Nacharbeit)", &mut job.labor_minutes, 1.0, " min", 10_000.0);
            num_row(ui, "Extras (Verpackung, Inserts …)", &mut job.extras, 0.1, " €", 100_000.0);
        });
    }

    fn filament_usage_ui(&mut self, ui: &mut egui::Ui) {
        let profiles = &self.state.profiles;
        let usages = &mut self.state.job.filaments;
        let mut remove = None;

        egui::Grid::new("usage_grid").num_columns(4).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.strong("Material");
            ui.strong("Menge");
            ui.strong("Kosten");
            ui.label("");
            ui.end_row();

            for (i, usage) in usages.iter_mut().enumerate() {
                let current = profiles.get(usage.profile).map_or("–", |p| p.name.as_str());
                egui::ComboBox::from_id_salt(("usage_profile", i))
                    .selected_text(current)
                    .width(130.0)
                    .show_ui(ui, |ui| {
                        for (pi, p) in profiles.iter().enumerate() {
                            ui.selectable_value(&mut usage.profile, pi, &p.name);
                        }
                    });
                ui.add(egui::DragValue::new(&mut usage.grams).speed(0.5).range(0.0..=100_000.0).suffix(" g").custom_formatter(|n, _| de_input(n)).custom_parser(parse_de));
                let cost = profiles.get(usage.profile).map_or(0.0, |p| p.price_per_g() * usage.grams);
                ui.label(eur(cost));
                if ui.small_button("Entfernen").on_hover_text("Entfernen").clicked() {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });

        if let Some(i) = remove {
            usages.remove(i);
        }
        if ui.button("+ Filament hinzufügen").clicked() {
            usages.push(FilamentUsage { profile: 0, grams: 0.0 });
        }
    }

    fn profiles_ui(&mut self, ui: &mut egui::Ui) {
        let mut remove = None;
        let can_remove = self.state.profiles.len() > 1;

        egui::Grid::new("profile_grid").num_columns(5).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.strong("Name");
            ui.strong("Spulenpreis");
            ui.strong("Spulengewicht");
            ui.strong("€/kg");
            ui.label("");
            ui.end_row();

            for (i, p) in self.state.profiles.iter_mut().enumerate() {
                ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(110.0));
                ui.add(egui::DragValue::new(&mut p.spool_price).speed(0.1).range(0.0..=10_000.0).suffix(" €").custom_formatter(|n, _| de_input(n)).custom_parser(parse_de));
                ui.add(egui::DragValue::new(&mut p.spool_weight_g).speed(5.0).range(1.0..=100_000.0).suffix(" g"));
                ui.label(de_number(p.price_per_g() * 1000.0, 2));
                if ui
                    .add_enabled(can_remove, egui::Button::new("Löschen").small())
                    .on_hover_text("Profil löschen")
                    .clicked()
                {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });

        if let Some(i) = remove {
            self.state.profiles.remove(i);
            // Keep job references valid after removing a profile.
            for u in &mut self.state.job.filaments {
                if u.profile == i {
                    u.profile = 0;
                } else if u.profile > i {
                    u.profile -= 1;
                }
            }
        }
        if ui.button("+ Profil hinzufügen").clicked() {
            self.state.profiles.push(FilamentProfile {
                name: format!("Filament {}", self.state.profiles.len() + 1),
                spool_price: 20.0,
                spool_weight_g: 1000.0,
            });
        }
    }

    fn machine_ui(&mut self, ui: &mut egui::Ui) {
        let m = &mut self.state.machine;
        egui::Grid::new("machine_grid").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
            num_row(ui, "Ø Stromverbrauch", &mut m.avg_power_w, 1.0, " W", 10_000.0);
            num_row(ui, "Strompreis", &mut m.electricity_price_kwh, 0.005, " €/kWh", 10.0);
            num_row(ui, "Anschaffungspreis Drucker", &mut m.printer_price, 5.0, " €", 1_000_000.0);
            num_row(ui, "Lebensdauer", &mut m.lifetime_hours, 50.0, " h", 1_000_000.0);
            num_row(ui, "Wartung/Verschleißteile", &mut m.maintenance_per_hour, 0.005, " €/h", 100.0);
        });
    }

    fn business_ui(&mut self, ui: &mut egui::Ui) {
        let b = &mut self.state.business;
        egui::Grid::new("business_grid").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
            num_row(ui, "Stundensatz Arbeit", &mut b.hourly_rate, 0.5, " €/h", 10_000.0);
            num_row(ui, "Fehldruckquote", &mut b.failure_rate_pct, 0.5, " %", 100.0);
            num_row(ui, "Gewinnmarge", &mut b.margin_pct, 1.0, " %", 1_000.0);
        });
    }

    /// Plain-text summary for the clipboard (e.g. for quotes or notes).
    fn summary_text(&self) -> String {
        let s = &self.state;
        let b = calculate(&s.job, &s.profiles, &s.machine, &s.business);
        let name = if s.job.name.trim().is_empty() { "3D-Druck" } else { s.job.name.trim() };
        let materials: Vec<String> = s
            .job
            .filaments
            .iter()
            .map(|u| {
                let n = s.profiles.get(u.profile).map_or("?", |p| p.name.as_str());
                format!("{n} {} g", de_number(u.grams, 1))
            })
            .collect();
        format!(
            "{name}\n\
             Druckdauer: {} h {} min | Material: {}\n\
             Filament:        {}\n\
             Strom:           {} ({} kWh)\n\
             Maschine:        {}\n\
             Fehldruck-Puffer:{}\n\
             Arbeit:          {}\n\
             Extras:          {}\n\
             Selbstkosten:    {}\n\
             Verkaufspreis:   {}  ({} Stk. → {} / Stk.)\n",
            s.job.print_hours,
            s.job.print_minutes,
            materials.join(", "),
            eur(b.filament),
            eur(b.electricity),
            de_number(b.energy_kwh, 3),
            eur(b.depreciation + b.maintenance),
            eur(b.failure),
            eur(b.labor),
            eur(b.extras),
            eur(b.total_cost),
            eur(b.price),
            s.job.quantity.max(1),
            eur(b.price_per_piece),
        )
    }

    fn result_ui(&mut self, ui: &mut egui::Ui) {
        let s = &self.state;
        let b = calculate(&s.job, &s.profiles, &s.machine, &s.business);

        ui.heading("Ergebnis");
        ui.add_space(6.0);

        egui::Grid::new("result_grid").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
            let mut row = |label: &str, value: String, hint: Option<String>| {
                ui.label(label);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let r = ui.label(value);
                    if let Some(h) = hint {
                        r.on_hover_text(h);
                    }
                });
                ui.end_row();
            };
            row("Filament", eur(b.filament), Some(format!("{} g gesamt", de_number(b.filament_grams, 1))));
            row("Strom", eur(b.electricity), Some(format!("{} kWh", de_number(b.energy_kwh, 3))));
            row("Abschreibung Drucker", eur(b.depreciation), None);
            row("Wartung", eur(b.maintenance), None);
            row(
                "Fehldruck-Puffer",
                eur(b.failure),
                Some("Aufschlag auf Filament, Strom und Maschine".into()),
            );
            row("Arbeitszeit", eur(b.labor), None);
            row("Extras", eur(b.extras), None);
        });

        ui.separator();
        egui::Grid::new("total_grid").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
            ui.strong("Selbstkosten");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.strong(eur(b.total_cost));
            });
            ui.end_row();
            ui.label(format!("Marge ({} %)", de_number(s.business.margin_pct, 1)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(eur(b.margin));
            });
            ui.end_row();
        });

        ui.add_space(10.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.label("Verkaufspreis");
                ui.label(egui::RichText::new(eur(b.price)).size(30.0).strong());
                if s.job.quantity > 1 {
                    ui.label(format!(
                        "{} / Stück  (Selbstkosten {} / Stück)",
                        eur(b.price_per_piece),
                        eur(b.cost_per_piece)
                    ));
                }
            });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Zusammenfassung kopieren").clicked() {
                let text = self.summary_text();
                ui.ctx().copy_text(text);
                let now = ui.ctx().input(|i| i.time);
                self.toast = Some(("In Zwischenablage kopiert".into(), now + 2.0));
            }
            if ui.button("Neuer Auftrag").on_hover_text("Auftragsdaten zurücksetzen, Einstellungen bleiben").clicked() {
                self.state.job = Job::default();
            }
        });

        if let Some((msg, until)) = &self.toast {
            let now = ui.ctx().input(|i| i.time);
            if now < *until {
                ui.label(egui::RichText::new(msg).italics());
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            } else {
                self.toast = None;
            }
        }

        ui.add_space(6.0);
        ui.small("Kleinunternehmer gem. § 19 UStG – Preise ohne USt.");
    }
}

impl eframe::App for LayraApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(APP_NAME);
                ui.label("– 3D-Druck-Kostenrechner");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme_selector(ui);
                });
            });
        });

        egui::Panel::right("result")
            .resizable(true)
            .default_size(340.0)
            .min_size(280.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.result_ui(ui));
            });

        egui::CentralPanel::default_margins().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                egui::CollapsingHeader::new("Druckauftrag").default_open(true).show(ui, |ui| self.job_ui(ui));
                egui::CollapsingHeader::new("Filamentverbrauch").default_open(true).show(ui, |ui| {
                    self.filament_usage_ui(ui)
                });
                egui::CollapsingHeader::new("Strom & Maschine").default_open(true).show(ui, |ui| self.machine_ui(ui));
                egui::CollapsingHeader::new("Arbeit, Risiko & Marge").default_open(true).show(ui, |ui| {
                    self.business_ui(ui)
                });
                egui::CollapsingHeader::new("Filament-Profile (Preise je Material)").default_open(false).show(ui, |ui| self.profiles_ui(ui));
            });
        });
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, STORAGE_KEY, &self.state);
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_inner_size([980.0, 680.0])
            .with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(APP_NAME, options, Box::new(|cc| Ok(Box::new(LayraApp::new(cc)))))
}

#[cfg(test)]
mod tests {
    use super::de_number;

    #[test]
    fn german_number_format() {
        assert_eq!(de_number(1234.5, 2), "1.234,50");
        assert_eq!(de_number(0.0, 2), "0,00");
        assert_eq!(de_number(-12.0, 1), "-12,0");
        assert_eq!(de_number(1_000_000.0, 0), "1.000.000");
        assert_eq!(super::de_input(0.35), "0,35");
        assert_eq!(super::de_input(150.0), "150");
        assert_eq!(super::parse_de("0,35 €/kWh"), Some(0.35));
    }
}
