//! The window: monitoring, profiles, one-click charge/discharge, resistance and cycle.

use std::fs::File;
use std::io::Write;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Button, Color32, RichText, Stroke};
use egui_plot::{Line, Plot, PlotPoints};

use crate::engine::{Action, Chem, Engine, Job, Profile, Reading, Report, Status, REST_SECS};
use crate::proto::{device_label, ChargeInfo, Charger, Query, SystemInfo};

const PROFILE_FILE: &str = "profiles.csv";
/// Holds the rest time in seconds.
const REST_FILE: &str = "rest_seconds.txt";
const REST_LIMIT: u16 = 600;

const HISTORY: usize = 6 * 60 * 60; // 1 sample/s, 6 hours

const MARGIN: f32 = 8.0;
const BG: Color32 = Color32::from_rgb(30, 30, 32);
const CARD: Color32 = Color32::from_rgb(23, 26, 32);
const INNER: Color32 = Color32::from_rgb(14, 17, 23);
const BORDER: Color32 = Color32::from_rgb(52, 58, 68);
const MUTED: Color32 = Color32::from_rgb(140, 148, 160);
const GREEN: Color32 = Color32::from_rgb(56, 190, 90);
const BLUE: Color32 = Color32::from_rgb(80, 165, 255);
const ORANGE: Color32 = Color32::from_rgb(220, 160, 40);
const PURPLE: Color32 = Color32::from_rgb(185, 130, 255);
const RED: Color32 = Color32::from_rgb(215, 55, 55);

const CHARGE_STEPS: [u16; 11] = [100, 300, 500, 1000, 1500, 2000, 2500, 3000, 4000, 5000, 6000];
const DISCHARGE_STEPS: [u16; 6] = [100, 300, 500, 1000, 1500, 2000];

struct Sample {
    t: f64,
    elapsed: u16,
    volt: f64,
    amp: f64,
    mah: u16,
    temp_int: u8,
    temp_ext: u8,
    cells: [f64; 6],
    state: String,
    pack_mv: u16,
    status: Status,
}

enum Command {
    /// The number is the rest time of a cycle in seconds.
    Run(Job, Profile, u16),
    Stop,
}

enum Event {
    Sample(Result<Sample, String>),
    /// Job status, results, and whether it is still running.
    Job(String, Report, bool),
    Device(String),
}

fn read(dev: &Charger, t: f64) -> Result<Sample, String> {
    let sys = SystemInfo::parse(&dev.query(Query::SystemInfo)?);
    let mut s = Sample {
        t,
        elapsed: 0,
        volt: sys.pack_mv as f64 / 1000.0,
        amp: 0.0,
        mah: 0,
        temp_int: 0,
        temp_ext: 0,
        cells: sys.cells_mv.map(|c| c as f64 / 1000.0),
        state: "Idle".into(),
        pack_mv: sys.pack_mv,
        status: Status::Idle,
    };
    match ChargeInfo::parse(&dev.query(Query::ChargeInfo)?) {
        ChargeInfo::Running { complete, capacity_mah, time, voltage_mv, current_ma, temp_ext, temp_int, .. } => {
            s.status = if complete { Status::Done } else { Status::Running };
            s.state = if complete { "Done" } else { "Running" }.into();
            s.volt = voltage_mv as f64 / 1000.0;
            s.amp = current_ma as f64 / 1000.0;
            s.mah = capacity_mah;
            s.elapsed = time;
            s.temp_int = temp_int;
            s.temp_ext = temp_ext;
        }
        ChargeInfo::Error(code) => {
            s.status = Status::Error(code);
            s.state = format!("Error 0x{code:04X}");
        }
        ChargeInfo::Idle(_) => {}
    }
    Ok(s)
}

fn execute(dev: &Charger, action: Action) -> Result<(), String> {
    match action {
        Action::Stop => dev.stop(),
        Action::Start(packet) => dev.start(&packet),
    }
}

/// Sole owner of the device: reads once a second, applies commands, drives the job.
fn worker(ctx: egui::Context) -> (Sender<Command>, Receiver<Event>) {
    let (cmd_tx, cmd_rx) = channel::<Command>();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut dev: Option<Charger> = None;
        let mut engine: Option<Engine> = None;
        let mut failures = 0;
        // If a job is dropped because of errors, do not leave the device running.
        let mut stop_pending = false;
        loop {
            // Handle commands at once (Stop must not lag).
            let command = match cmd_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if dev.is_none() {
                dev = Charger::open().ok();
                if let Some(Ok(info)) = dev.as_ref().map(|d| d.query(Query::DeviceInfo)) {
                    let _ = tx.send(Event::Device(device_label(&info)));
                }
            }
            let now = start.elapsed().as_secs_f64();
            if let (true, Some(d)) = (stop_pending, &dev) {
                stop_pending = d.stop().is_err();
            }
            let mut failed = None;
            if let (Some(command), Some(d)) = (command, &dev) {
                let (next, action, message) = match command {
                    Command::Run(job, profile, rest_secs) => {
                        let (mut e, action) = Engine::new(job, profile, now);
                        e.rest_secs = rest_secs;
                        (Some(e), action, None)
                    }
                    Command::Stop => (None, Action::Stop, Some("Stopped")),
                };
                engine = next;
                failed = execute(d, action).err();
                if let Some(m) = message {
                    let _ = tx.send(Event::Job(m.into(), Report::default(), false));
                }
            }
            let result = match &dev {
                Some(d) => read(d, now),
                None => Err("Device not found, check the USB cable".into()),
            };
            if let (Some(e), Ok(s), Some(d)) = (&mut engine, &result, &dev) {
                let reading = Reading { pack_mv: s.pack_mv, status: s.status, ma: (s.amp * 1000.0).round() as u16, mah: s.mah };
                if let Some(action) = e.tick(now, reading) {
                    failed = failed.or(execute(d, action).err());
                }
                let _ = tx.send(Event::Job(e.message.clone(), e.report.clone(), !e.finished));
                if e.finished {
                    engine = None;
                }
            }
            // Tolerate a single read error; after 5 in a row, cancel and stop.
            if result.is_err() || failed.is_some() {
                dev = None;
                failures += 1;
                if failures >= 5 && engine.take().is_some() {
                    stop_pending = true;
                    let why = failed.clone().or_else(|| result.as_ref().err().cloned()).unwrap_or_default();
                    let _ = tx.send(Event::Job(format!("Job cancelled ({why}). Check the charger screen!"), Report::default(), false));
                }
            } else {
                failures = 0;
            }
            let result = match failed {
                Some(e) => Err(e),
                None => result,
            };
            if tx.send(Event::Sample(result)).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
    (cmd_tx, rx)
}

fn load_profiles() -> Vec<Profile> {
    let saved: Vec<Profile> = std::fs::read_to_string(PROFILE_FILE)
        .unwrap_or_default()
        .lines()
        .filter_map(Profile::from_line)
        .collect();
    if saved.is_empty() { Profile::builtin() } else { saved }
}

struct App {
    tx: Sender<Command>,
    rx: Receiver<Event>,
    samples: Vec<Sample>,
    connected: bool,
    device: String,
    error: Option<String>,
    log: Option<(File, String)>,
    profiles: Vec<Profile>,
    edit: Profile,
    mode: Job,
    job_message: String,
    report: Report,
    busy: bool,
    rest_secs: u16,
    advanced: bool,
    /// Content height the window was last sized to.
    height: f32,
}

/// A painted gear: the default fonts have no glyph for it.
fn gear(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    let (center, painter) = (rect.center(), ui.painter());
    for tooth in 0..8 {
        let dir = egui::Vec2::angled(tooth as f32 * std::f32::consts::TAU / 8.0);
        painter.line_segment([center + dir * 5.0, center + dir * 8.0], Stroke::new(3.0, ORANGE));
    }
    painter.circle_stroke(center, 4.5, Stroke::new(3.0, ORANGE));
    response
}

impl App {
    fn receive(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            let result = match event {
                Event::Sample(result) => result,
                Event::Job(message, report, busy) => {
                    self.job_message = message;
                    self.report = report;
                    self.busy = busy;
                    continue;
                }
                Event::Device(label) => {
                    self.device = label;
                    continue;
                }
            };
            self.connected = result.is_ok();
            match result {
                Ok(s) => {
                    self.error = None;
                    self.write_log(&s);
                    if self.samples.len() == HISTORY {
                        self.samples.remove(0);
                    }
                    self.samples.push(s);
                }
                Err(e) => self.error = Some(e),
            }
        }
    }

    fn write_log(&mut self, s: &Sample) {
        let Some((file, _)) = &mut self.log else { return };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let cells: Vec<String> = s.cells.iter().map(|c| format!("{c:.3}")).collect();
        let line = format!(
            "{now},{},{:.3},{:.3},{},{},{},{}",
            s.state, s.volt, s.amp, s.mah, s.temp_int, s.temp_ext, cells.join(",")
        );
        if let Err(e) = writeln!(file, "{line}") {
            self.error = Some(format!("Could not write log: {e}"));
            self.log = None;
        }
    }

    fn start_log(&mut self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let path = format!("b6_{now}.csv");
        let created = File::create(&path).and_then(|mut f| {
            writeln!(f, "\u{FEFF}unix,state,volt,amp,mah,int_c,ext_c,c1,c2,c3,c4,c5,c6")?;
            Ok(f)
        });
        match created {
            Ok(f) => self.log = Some((f, path)),
            Err(e) => self.error = Some(format!("Could not open log: {e}")),
        }
    }

    fn save_profiles(&mut self) {
        let text: String = self.profiles.iter().map(|p| p.to_line() + "\n").collect();
        if let Err(e) = std::fs::write(PROFILE_FILE, text) {
            self.error = Some(format!("Could not save profiles: {e}"));
        }
    }

    fn run_job(&mut self, job: Job, profile: Profile) {
        self.edit = profile.clone();
        self.report = Report::default();
        self.busy = true;
        self.job_message = "Sending command".into();
        let _ = self.tx.send(Command::Run(job, profile, self.rest_secs));
    }

    fn stop(&mut self) {
        self.busy = false;
        let _ = self.tx.send(Command::Stop);
    }

    /// Without a connection, never show stale values as current.
    fn live(&self) -> Option<&Sample> {
        self.samples.last().filter(|_| self.connected)
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("SkyRC iMax B6 mini").size(20.0).strong().color(Color32::WHITE));
                ui.label(RichText::new(concat!("v", env!("CARGO_PKG_VERSION"))).weak());
                let (text, color) = if self.connected { ("  Connected  ", GREEN) } else { ("  Disconnected  ", RED) };
                ui.label(RichText::new(text).strong().color(color).background_color(color.gamma_multiply(0.18)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let device = if self.connected { self.device.as_str() } else { "---" };
                    ui.label(RichText::new(device).color(BLUE))
                        .on_hover_text("The version reported over USB can differ from the one on the charger screen.");
                    let label = ui.selectable_label(self.advanced, "Advanced options").clicked();
                    // Right-to-left layout: added after the label, so it sits on its left.
                    if gear(ui).clicked() || label {
                        self.advanced = !self.advanced;
                    }
                });
            });
            if self.advanced {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Rest between charge and discharge (cycle)");
                    let rest = ui.add(egui::DragValue::new(&mut self.rest_secs).range(0..=REST_LIMIT).suffix(" s"));
                    if rest.changed() {
                        if let Err(e) = std::fs::write(REST_FILE, self.rest_secs.to_string()) {
                            self.error = Some(format!("Could not save the rest time: {e}"));
                        }
                    }
                    ui.label(RichText::new("saved automatically, applies to the next job").weak());
                });
            }
        });
    }

    fn status(&self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            let state = self.live().map_or("Waiting for device (plug in USB)", |s| s.state.as_str());
            let mode = match self.mode {
                Job::Charge => "Charge",
                Job::Discharge => "Discharge",
                Job::Resistance => "Resistance",
                Job::Cycle => "Cycle",
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(state).size(20.0).strong().color(BLUE));
                ui.label(RichText::new(format!("({}S {} / {mode})", self.edit.cells, self.edit.chem.label())).color(PURPLE));
            });
            if !self.job_message.is_empty() {
                ui.label(RichText::new(&self.job_message).strong());
            }
            if let Some(e) = &self.error {
                ui.colored_label(RED, e);
            }
            if let Some(c) = self.report.capacity_mah {
                ui.label(format!("Measured capacity: {c} mAh"));
            }
            if let Some(score) = self.report.score {
                ui.label(RichText::new(format!("Health: {score} / 100")).size(24.0).color(GREEN));
            }
        });
    }

    fn metrics(&self, ui: &mut egui::Ui) {
        let s = self.live();
        let values = [
            ("VOLTAGE", s.map(|s| format!("{:.3} V", s.volt)), GREEN),
            ("CURRENT", s.map(|s| format!("{:.3} A", s.amp)), BLUE),
            ("POWER", s.map(|s| format!("{:.2} W", s.volt * s.amp)), ORANGE),
            ("CAPACITY", s.map(|s| format!("{} mAh", s.mah)), PURPLE),
        ];
        ui.columns(4, |columns| {
            for (ui, (name, value, color)) in columns.iter_mut().zip(values) {
                card(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(name).small().strong().color(MUTED));
                        ui.label(RichText::new(value.unwrap_or_else(|| "---".into())).size(20.0).strong().color(color));
                    });
                });
            }
        });
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let temp = |t: u8| if t == 0 { "---".to_string() } else { format!("{t} °C") };
                ui.label(format!("Board: {}", s.map_or("---".into(), |s| temp(s.temp_int))));
                ui.separator();
                ui.label(format!("External probe: {}", s.map_or("---".into(), |s| temp(s.temp_ext))));
                ui.separator();
                ui.label(format!("Time: {}", s.map_or("---".into(), |s| format!("{:02}:{:02}", s.elapsed / 60, s.elapsed % 60))));
                ui.separator();
                let wire = self.edit.wire_mohm as u32;
                let resistance = match self.report.resistance_mohm {
                    None => "Internal resistance: --- mΩ".into(),
                    Some(total) if wire == 0 => format!("Internal resistance: {total} mΩ (incl. holder and wires)"),
                    Some(total) => format!("Cell resistance: {} mΩ (total {total}, wiring {wire})", total.saturating_sub(wire)),
                };
                ui.label(RichText::new(resistance).strong().color(ORANGE));
            });
        });
    }

    fn charts(&self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            let charts: [(&str, Color32, fn(&Sample) -> f64); 2] =
                [("Voltage (V)", GREEN, |s| s.volt), ("Current (A)", BLUE, |s| s.amp)];
            for (name, color, value) in charts {
                ui.label(RichText::new(name).strong().color(color));
                let points: PlotPoints = self.samples.iter().map(|s| [s.t / 60.0, value(s)]).collect();
                Plot::new(name)
                    .height(150.0)
                    .show(ui, |p| p.line(Line::new(name, points).color(color)));
            }
            ui.label(RichText::new("Horizontal axis: minutes").small().color(MUTED));
        });
    }

    fn cells(&self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            // Without a balance lead the charger reports junk values around 0.29 V.
            let cells: [Option<f64>; 6] = std::array::from_fn(|i| self.live().map(|s| s.cells[i]).filter(|v| *v > 1.0));
            let valid: Vec<f64> = cells.iter().flatten().copied().collect();
            let delta = if valid.len() > 1 {
                let max = valid.iter().copied().fold(f64::MIN, f64::max);
                let min = valid.iter().copied().fold(f64::MAX, f64::min);
                format!("Δ {:.0} mV", (max - min) * 1000.0)
            } else {
                "Δ ---".into()
            };
            ui.horizontal(|ui| {
                title(ui, "CELLS (1S - 6S)");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(delta).color(GREEN));
                });
            });
            for row in 0..2 {
                ui.columns(3, |columns| {
                    for (column, ui) in columns.iter_mut().enumerate() {
                        let i = row * 3 + column;
                        frame(INNER).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(format!("Cell {}", i + 1)).small().color(MUTED));
                            ui.vertical_centered(|ui| {
                                let text = cells[i].map_or("---".into(), |v| format!("{v:.3} V"));
                                ui.label(RichText::new(text).size(16.0).color(GREEN));
                            });
                            let fill = cells[i].map_or(0.0, |v| ((v - 3.0) / 1.2).clamp(0.0, 1.0));
                            ui.add(egui::ProgressBar::new(fill as f32).desired_height(4.0).fill(GREEN));
                        });
                    }
                });
            }
            if valid.is_empty() {
                ui.label(RichText::new("Cell voltages need a balance lead.").small().color(MUTED));
            }
        });
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            title(ui, "CHARGER CONTROL AND PROFILES");

            // Profile buttons start in one click with the saved values.
            let mut clicked = None;
            for p in &self.profiles {
                ui.horizontal(|ui| {
                    for (label, job) in [("Charge", Job::Charge), ("Discharge", Job::Discharge), ("Cycle + score", Job::Cycle)] {
                        if ui.add_enabled(!self.busy, Button::new(label)).clicked() {
                            clicked = Some((Some(job), p.clone()));
                        }
                    }
                    if ui.add_enabled(!self.busy, Button::selectable(p.name == self.edit.name, &p.name)).clicked() {
                        clicked = Some((None, p.clone()));
                    }
                });
            }
            match clicked {
                Some((Some(job), p)) => {
                    self.mode = job;
                    self.run_job(job, p);
                }
                Some((None, p)) => self.edit = p,
                None => {}
            }
            ui.separator();

            ui.add_enabled_ui(!self.busy, |ui| self.settings(ui));
            ui.add_space(6.0);

            let width = ui.available_width();
            let ready = !self.busy && self.connected && self.edit.valid();
            let probe = Button::new(RichText::new("Ω  Measure battery resistance").strong().color(ORANGE));
            if ui.add_enabled_ui(ready, |ui| ui.add_sized([width, 30.0], probe)).inner.clicked() {
                self.run_job(Job::Resistance, self.edit.clone());
            }
            ui.columns(2, |columns| {
                let start = Button::new(RichText::new("START").strong().color(Color32::WHITE)).fill(GREEN.gamma_multiply(0.8));
                let ui = &mut columns[0];
                let width = ui.available_width();
                if ui.add_enabled_ui(ready, |ui| ui.add_sized([width, 36.0], start)).inner.clicked() {
                    if self.mode == Job::Resistance {
                        self.mode = Job::Charge;
                    }
                    self.run_job(self.mode, self.edit.clone());
                }
                // Stop is always clickable.
                let stop = Button::new(RichText::new("STOP").strong().color(Color32::WHITE)).fill(RED);
                let ui = &mut columns[1];
                let width = ui.available_width();
                if ui.add_sized([width, 36.0], stop).clicked() {
                    self.stop();
                }
            });
            let log = if self.log.is_none() { "Start CSV log" } else { "Stop CSV log" };
            if ui.add_sized([width, 28.0], Button::new(log)).clicked() {
                if self.log.is_none() {
                    self.start_log();
                } else {
                    self.log = None;
                }
            }
            if let Some((_, path)) = &self.log {
                ui.label(RichText::new(format!("Logging to: {path}")).small().color(MUTED));
            }
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let e = &mut self.edit;
        ui.label("Battery chemistry");
        let before = e.chem;
        combo(ui, "chem", e.chem.label().into(), |ui| {
            for chem in Chem::ALL {
                ui.selectable_value(&mut e.chem, chem, chem.label());
            }
        });
        let limits = e.chem.limits();
        if e.chem != before {
            // Cutoff and cell count of the old chemistry would be unsafe or out of range.
            e.cut_mv = limits.cut_default;
            e.cells = e.cells.min(limits.max_cells);
        }
        ui.label("Operating mode");
        let modes = [(Job::Charge, "Charge"), (Job::Discharge, "Discharge"), (Job::Cycle, "Cycle + score")];
        let current = modes.iter().find(|m| m.0 == self.mode).map_or("Charge", |m| m.1);
        let mode = &mut self.mode;
        combo(ui, "mode", current.into(), |ui| {
            for (job, label) in modes {
                ui.selectable_value(mode, job, label);
            }
        });
        ui.columns(3, |columns| {
            let ui = &mut columns[0];
            ui.label("Cell count");
            combo(ui, "cells", format!("{}S", e.cells), |ui| {
                for n in 1..=limits.max_cells {
                    ui.selectable_value(&mut e.cells, n, format!("{n}S"));
                }
            });
            let ui = &mut columns[1];
            ui.label("Charge current");
            combo(ui, "charge", amps(e.charge_ma), |ui| {
                for ma in CHARGE_STEPS {
                    ui.selectable_value(&mut e.charge_ma, ma, amps(ma));
                }
            });
            let ui = &mut columns[2];
            ui.label("Discharge current");
            combo(ui, "discharge", amps(e.discharge_ma), |ui| {
                for ma in DISCHARGE_STEPS {
                    ui.selectable_value(&mut e.discharge_ma, ma, amps(ma));
                }
            });
        });

        let mut done = false;
        ui.columns(3, |columns| {
            let ui = &mut columns[0];
            ui.label("Discharge cutoff");
            ui.add(egui::DragValue::new(&mut self.edit.cut_mv).range(limits.cut_min..=limits.cut_max).speed(10).suffix(" mV"));
            let ui = &mut columns[1];
            ui.label("Rated capacity");
            let rated = ui
                .add(egui::DragValue::new(&mut self.edit.rated_mah).range(0..=20000).speed(50).suffix(" mAh"))
                .on_hover_text("0 = unknown (no score)");
            let ui = &mut columns[2];
            ui.label("Wiring resistance");
            let wire = ui.add(egui::DragValue::new(&mut self.edit.wire_mohm).range(0..=2000).speed(5).suffix(" mΩ"));
            done = [rated, wire].iter().any(|r| r.drag_stopped() || r.lost_focus());
        });
        // These two belong to the cell and holder; saved to the selected profile at once.
        if done {
            let (rated, wire) = (self.edit.rated_mah, self.edit.wire_mohm);
            if let Some(p) = self.profiles.iter_mut().find(|p| p.name == self.edit.name) {
                let new = Profile { rated_mah: rated, wire_mohm: wire, ..p.clone() };
                if new.valid() {
                    *p = new;
                    self.save_profiles();
                }
            }
        }

        ui.collapsing("Save / delete profile", |ui| {
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.text_edit_singleline(&mut self.edit.name);
            });
            ui.horizontal(|ui| {
                if ui.add_enabled(self.edit.valid(), Button::new("Save")).clicked() {
                    match self.profiles.iter_mut().find(|p| p.name == self.edit.name) {
                        Some(p) => *p = self.edit.clone(),
                        None => self.profiles.push(self.edit.clone()),
                    }
                    self.save_profiles();
                }
                if ui.button("Delete profile with this name").clicked() {
                    self.profiles.retain(|p| p.name != self.edit.name);
                    self.save_profiles();
                }
            });
        });
    }
}

fn frame(fill: Color32) -> egui::Frame {
    egui::Frame::new().fill(fill).stroke(Stroke::new(1.0, BORDER)).corner_radius(8).inner_margin(10)
}

fn card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    frame(CARD).show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui);
    });
}

fn title(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).strong().color(MUTED));
}

fn combo(ui: &mut egui::Ui, id: &str, selected: String, content: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    egui::ComboBox::from_id_salt(id).width(width).selected_text(selected).show_ui(ui, content);
}

fn amps(ma: u16) -> String {
    format!("{:.1} A", ma as f32 / 1000.0)
}

impl App {
    /// No empty space at the bottom: resize the window when content height changes.
    fn fit_window(&mut self, ctx: &egui::Context, content: f32) {
        let (maximized, monitor) = ctx.input(|i| (i.viewport().maximized, i.viewport().monitor_size));
        let limit = monitor.map_or(f32::MAX, |m| m.y - 90.0); // title bar + taskbar
        let wanted = (content + 2.0 * MARGIN).ceil().min(limit);
        if maximized == Some(true) || (wanted - self.height).abs() < 1.0 {
            return;
        }
        self.height = wanted;
        let width = ctx.content_rect().width();
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(width, wanted)));
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.receive();
        let panel = egui::Frame::new().fill(BG).inner_margin(MARGIN);
        egui::CentralPanel::default().frame(panel).show(ui, |ui| {
            let scroll = egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                self.header(ui);
                ui.columns(2, |columns| {
                    let left = &mut columns[0];
                    self.status(left);
                    self.metrics(left);
                    self.charts(left);
                    let right = &mut columns[1];
                    self.cells(right);
                    self.controls(right);
                });
            });
            self.fit_window(ui.ctx(), scroll.content_size.y);
        });
    }
}

pub fn run() -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 680.0])
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo.png")).map_err(|e| e.to_string())?),
        ..Default::default()
    };
    eframe::run_native(
        "B6 mini Monitor",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = BG;
            visuals.extreme_bg_color = INNER;
            cc.egui_ctx.set_visuals(visuals);
            let (tx, rx) = worker(cc.egui_ctx.clone());
            let profiles = load_profiles();
            Ok(Box::new(App {
                tx,
                rx,
                samples: Vec::new(),
                connected: false,
                device: String::new(),
                error: None,
                log: None,
                edit: profiles[0].clone(),
                profiles,
                mode: Job::Charge,
                job_message: String::new(),
                report: Report::default(),
                busy: false,
                rest_secs: std::fs::read_to_string(REST_FILE).ok().and_then(|s| s.trim().parse().ok()).map_or(REST_SECS, |v: u16| v.min(REST_LIMIT)),
                advanced: false,
                height: 0.0,
            }))
        }),
    )
    .map_err(|e| e.to_string())
}
