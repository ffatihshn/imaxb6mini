//! Profiles and jobs (charge, discharge, resistance, health cycle).
//! No hardware access: takes a reading, returns the command to send. That keeps it testable.

use crate::proto::start_packet;

/// Default pause between charge and discharge in a cycle.
pub const REST_SECS: u16 = 10;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Chem {
    LiIon,
    LiPo,
    LiHv,
    LiFe,
    NiMh,
    NiCd,
    Pb,
}

/// What differs between chemistries. Voltages are per cell, in mV.
pub struct Limits {
    pub label: &'static str,
    key: &'static str,
    code: u8,
    discharge_mode: u8,
    /// Full-charge voltage; delta peak for NiMH/NiCd.
    end_mv: u16,
    pub max_cells: u8,
    pub cut_min: u16,
    pub cut_default: u16,
    pub cut_max: u16,
    /// Resting voltage a connected cell may have before a job starts.
    rest: (u16, u16),
}

impl Chem {
    pub const ALL: [Chem; 7] = [Chem::LiIon, Chem::LiPo, Chem::LiHv, Chem::LiFe, Chem::NiMh, Chem::NiCd, Chem::Pb];

    pub fn limits(self) -> Limits {
        let (label, key, code, discharge_mode, end_mv, max_cells, cut, rest) = match self {
            Chem::LiIon => ("Li-ion 4.2 V", "liion", 1, 1, 4200, 6, (3000, 3000, 3300), (2500, 4250)),
            Chem::LiPo => ("LiPo 4.2 V", "lipo", 0, 1, 4200, 6, (3000, 3000, 3300), (2500, 4250)),
            Chem::LiHv => ("LiHV 4.35 V", "lihv", 3, 1, 4350, 6, (3000, 3100, 3300), (2500, 4400)),
            Chem::LiFe => ("LiFe 3.6 V", "life", 2, 1, 3600, 6, (2500, 2800, 2900), (2000, 3700)),
            Chem::NiMh => ("NiMH 1.2 V", "nimh", 4, 2, 4, 15, (900, 1000, 1100), (500, 1550)),
            Chem::NiCd => ("NiCd 1.2 V", "nicd", 5, 2, 4, 15, (900, 1000, 1100), (500, 1550)),
            Chem::Pb => ("Lead acid (Pb) 2 V", "pb", 6, 1, 2400, 10, (1750, 1800, 1900), (1500, 2500)),
        };
        let (cut_min, cut_default, cut_max) = cut;
        Limits { label, key, code, discharge_mode, end_mv, max_cells, cut_min, cut_default, cut_max, rest }
    }

    pub fn label(self) -> &'static str {
        self.limits().label
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Profile {
    pub name: String,
    pub chem: Chem,
    pub cells: u8,
    pub charge_ma: u16,
    pub discharge_ma: u16,
    pub cut_mv: u16,
    /// Capacity on the battery label; 0 = unknown (no score).
    pub rated_mah: u16,
    /// Holder and wiring resistance; subtracted from the measured value.
    pub wire_mohm: u16,
}

impl Profile {
    fn new(name: &str, chem: Chem, cells: u8, charge_ma: u16, discharge_ma: u16, rated_mah: u16) -> Self {
        Self { name: name.into(), chem, cells, charge_ma, discharge_ma, cut_mv: 3000, rated_mah, wire_mohm: 0 }
    }

    pub fn builtin() -> Vec<Self> {
        vec![
            Self::new("18650 safe 0.5 A", Chem::LiIon, 1, 500, 500, 0),
        ]
    }

    pub fn valid(&self) -> bool {
        let l = self.chem.limits();
        (1..=l.max_cells).contains(&self.cells)
            && (100..=6000).contains(&self.charge_ma)
            && (100..=2000).contains(&self.discharge_ma)
            && (l.cut_min..=l.cut_max).contains(&self.cut_mv)
            && (self.rated_mah == 0 || self.rated_mah >= 100)
            && self.wire_mohm <= 2000
            && !self.name.trim().is_empty()
            && !self.name.contains([';', '\n'])
    }

    pub fn to_line(&self) -> String {
        let chem = self.chem.limits().key;
        format!("{};{chem};{};{};{};{};{};{}", self.name, self.cells, self.charge_ma, self.discharge_ma, self.cut_mv, self.rated_mah, self.wire_mohm)
    }

    pub fn from_line(line: &str) -> Option<Self> {
        let f: Vec<&str> = line.trim().split(';').collect();
        if f.len() != 8 {
            return None;
        }
        let p = Self {
            name: f[0].into(),
            chem: Chem::ALL.into_iter().find(|c| c.limits().key == f[1])?,
            cells: f[2].parse().ok()?,
            charge_ma: f[3].parse().ok()?,
            discharge_ma: f[4].parse().ok()?,
            cut_mv: f[5].parse().ok()?,
            rated_mah: f[6].parse().ok()?,
            wire_mohm: f[7].parse().ok()?,
        };
        p.valid().then_some(p)
    }

    pub fn packet(&self, discharge: bool) -> [u8; 26] {
        let l = self.chem.limits();
        let mode = if discharge { l.discharge_mode } else { 0 };
        start_packet(l.code, self.cells, mode, self.charge_ma, self.discharge_ma, self.cut_mv, l.end_mv)
    }

    /// Refuse to start if the pack voltage does not fit the cell count.
    pub fn check_voltage(&self, pack_mv: u16) -> Result<(), String> {
        let per_cell = pack_mv / self.cells.max(1) as u16;
        let (low, high) = self.chem.limits().rest;
        if (low..=high).contains(&per_cell) {
            return Ok(());
        }
        Err(format!(
            "Not started: {:.2} V does not fit {}S ({:.2} V per cell). Check the battery and profile.",
            pack_mv as f32 / 1000.0,
            self.cells,
            per_cell as f32 / 1000.0
        ))
    }
}

/// The charger's error codes in words (list from libb6).
pub fn error_text(code: u16) -> String {
    let what = match code {
        0x000B | 0x0014..=0x0016 => "connection broken",
        0x000C => "invalid cell voltage",
        0x000D => "balance lead problem",
        0x000E => "no battery detected",
        0x000F => "wrong cell count",
        0x0010 => "battery disconnected: check the holder contacts and leads",
        0x0011 => "battery is already full",
        0x0012 => "charging not needed",
        0x0013 => "cell voltage too high",
        0x0100 => "charger too hot",
        0x0200 => "battery probe too hot",
        0x0300 => "power supply voltage too low",
        0x0400 => "power supply voltage too high",
        0x0500 => "time limit reached",
        0x0600 => "capacity limit reached",
        0x0700 => "reverse polarity",
        _ => "unknown error",
    };
    format!("Charger error: {what} (0x{code:04X})")
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Status {
    Idle,
    Running,
    Done,
    Error(u16),
}

#[derive(Clone, Copy, Debug)]
pub struct Reading {
    pub pack_mv: u16,
    pub status: Status,
    pub ma: u16,
    pub mah: u16,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Job {
    Charge,
    Discharge,
    Resistance,
    Cycle,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Charge,
    Discharge,
    Probe,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Clear(Phase),
    Starting(Phase),
    Running(Phase),
    /// Load switched off to see how far the voltage jumps back.
    Release { phase: Phase, loaded_mv: u16, ma: u16 },
    Rest,
}

#[derive(PartialEq, Debug)]
pub enum Action {
    Stop,
    Start([u8; 26]),
}

#[derive(Default, Clone, Debug)]
pub struct Report {
    pub capacity_mah: Option<u16>,
    pub resistance_mohm: Option<u32>,
    pub score: Option<u8>,
}

/// 1-100: measured/rated capacity, minus up to 20 points for high resistance.
pub fn health_score(measured: u16, rated: u16, resistance_mohm: Option<u32>) -> u8 {
    let capacity = measured as f64 / rated.max(1) as f64 * 100.0;
    let penalty = resistance_mohm.map_or(0.0, |r| (r.saturating_sub(150) as f64 / 20.0).min(20.0));
    (capacity.min(100.0) - penalty).round().clamp(1.0, 100.0) as u8
}

pub struct Engine {
    pub profile: Profile,
    job: Job,
    step: Step,
    since: f64,
    idle_ticks: u8,
    pub report: Report,
    pub rest_secs: u16,
    pub finished: bool,
    pub message: String,
}

impl Engine {
    pub fn new(job: Job, profile: Profile, now: f64) -> (Self, Action) {
        let phase = match job {
            Job::Charge | Job::Cycle => Phase::Charge,
            Job::Discharge => Phase::Discharge,
            Job::Resistance => Phase::Probe,
        };
        let engine = Self {
            profile,
            job,
            step: Step::Clear(phase),
            since: now,
            idle_ticks: 0,
            report: Report::default(),
            rest_secs: REST_SECS,
            finished: false,
            message: "Preparing".into(),
        };
        // Dismiss a previous "done/error" screen.
        (engine, Action::Stop)
    }

    fn go(&mut self, step: Step, now: f64, message: impl Into<String>) {
        self.step = step;
        self.since = now;
        self.idle_ticks = 0;
        self.message = message.into();
    }

    fn end(&mut self, message: impl Into<String>) -> Option<Action> {
        self.finished = true;
        self.message = message.into();
        Some(Action::Stop)
    }

    pub fn tick(&mut self, now: f64, r: Reading) -> Option<Action> {
        if self.finished {
            return None;
        }
        let waited = now - self.since;
        match self.step {
            Step::Clear(phase) => {
                if waited < 2.0 {
                    return None;
                }
                if let Err(e) = self.profile.check_voltage(r.pack_mv) {
                    return self.end(e);
                }
                self.go(Step::Starting(phase), now, "Starting");
                Some(Action::Start(self.profile.packet(phase != Phase::Charge)))
            }
            Step::Starting(phase) => match r.status {
                Status::Running | Status::Done => {
                    let message = match phase {
                        Phase::Charge => "Charging",
                        Phase::Discharge => "Discharging",
                        Phase::Probe => "Measuring resistance",
                    };
                    self.go(Step::Running(phase), now, message);
                    None
                }
                Status::Error(code) if waited > 2.0 => self.end(error_text(code)),
                _ if waited > 10.0 => self.end("The charger did not start"),
                _ => None,
            },
            Step::Running(phase) => self.running(phase, now, waited, r),
            Step::Release { phase, loaded_mv, ma } => {
                if waited < 2.0 {
                    return None;
                }
                let milliohm = r.pack_mv.saturating_sub(loaded_mv) as u32 * 1000 / ma as u32;
                self.report.resistance_mohm = Some(milliohm);
                if phase == Phase::Probe {
                    return self.end(format!("Internal resistance: {milliohm} mΩ (incl. holder and wires)"));
                }
                // Measured; now run the real discharge.
                self.go(Step::Clear(phase), now, "Preparing to discharge");
                None
            }
            Step::Rest => {
                let rest = self.rest_secs as f64;
                if waited < rest {
                    self.message = format!("Resting, {:.0} s left", rest - waited);
                    return None;
                }
                self.go(Step::Clear(Phase::Discharge), now, "Preparing to discharge");
                Some(Action::Stop)
            }
        }
    }

    fn running(&mut self, phase: Phase, now: f64, waited: f64, r: Reading) -> Option<Action> {
        match r.status {
            Status::Error(code) => return self.end(error_text(code)),
            Status::Idle => {
                self.idle_ticks += 1;
                return if self.idle_ticks >= 3 { self.end("Stopped on the charger") } else { None };
            }
            _ => self.idle_ticks = 0,
        }

        // Internal resistance: the voltage jump when the load is removed, divided by
        // the current. Comparing with the voltage before the load reads much higher,
        // because the cell also sags slowly while it discharges.
        let loaded = r.status == Status::Running && r.ma > 0 && r.ma as u32 * 10 >= self.profile.discharge_ma as u32 * 8;
        if phase != Phase::Charge && self.report.resistance_mohm.is_none() && waited >= 8.0 && loaded {
            self.go(Step::Release { phase, loaded_mv: r.pack_mv, ma: r.ma }, now, "Measuring resistance");
            return Some(Action::Stop);
        }
        if phase == Phase::Probe {
            return if waited > 30.0 || r.status == Status::Done {
                self.end("Not measured: current did not rise enough (battery may be empty)")
            } else {
                None
            };
        }

        if r.status != Status::Done {
            return None;
        }
        match (self.job, phase) {
            (Job::Cycle, Phase::Charge) => {
                self.go(Step::Rest, now, "Resting");
                Some(Action::Stop)
            }
            (_, Phase::Charge) => self.end(format!("Charge complete: {} mAh", r.mah)),
            (job, _) => {
                self.report.capacity_mah = Some(r.mah);
                if job == Job::Cycle {
                    let cell = self.report.resistance_mohm.map(|total| total.saturating_sub(self.profile.wire_mohm as u32));
                    let rated = self.profile.rated_mah;
                    self.report.score = (rated > 0).then(|| health_score(r.mah, rated, cell));
                    let score = self.report.score.map_or("no score: rated capacity not set".into(), |s| format!("health {s}/100"));
                    self.end(format!("Cycle finished: {} mAh, {score} (battery is empty, recharge it)", r.mah))
                } else {
                    self.end(format!("Discharge complete: {} mAh", r.mah))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(pack_mv: u16, status: Status, ma: u16, mah: u16) -> Reading {
        Reading { pack_mv, status, ma, mah }
    }

    fn cell() -> Profile {
        Profile { rated_mah: 2500, ..Profile::builtin()[0].clone() }
    }

    #[test]
    fn wrong_cell_count_never_starts() {
        let (mut e, first) = Engine::new(Job::Charge, Profile { cells: 2, ..cell() }, 0.0);
        assert_eq!(first, Action::Stop);
        assert_eq!(e.tick(3.0, read(4050, Status::Idle, 0, 0)), Some(Action::Stop));
        assert!(e.finished && e.message.contains("2S"));
        assert!(cell().check_voltage(5).is_err()); // no battery
        assert!(cell().check_voltage(8200).is_err());
    }

    #[test]
    fn full_cycle_reports_capacity_and_score() {
        let p = cell();
        let (mut e, _) = Engine::new(Job::Cycle, p.clone(), 0.0);
        assert_eq!(e.tick(3.0, read(3700, Status::Idle, 0, 0)), Some(Action::Start(p.packet(false))));
        e.tick(5.0, read(3800, Status::Running, 500, 0));
        assert_eq!(e.tick(9000.0, read(4100, Status::Done, 0, 1800)), Some(Action::Stop));
        assert_eq!(e.tick(9005.0, read(4080, Status::Idle, 0, 0)), None);
        assert_eq!(e.tick(9011.0, read(4080, Status::Idle, 0, 0)), Some(Action::Stop));
        assert_eq!(e.tick(9304.0, read(4080, Status::Idle, 0, 0)), Some(Action::Start(p.packet(true))));
        e.tick(9306.0, read(4000, Status::Running, 500, 0));
        assert_eq!(e.tick(9320.0, read(3980, Status::Running, 500, 2)), Some(Action::Stop));
        e.tick(9323.0, read(4080, Status::Idle, 0, 0)); // 100 mV / 0.5 A = 200 mΩ
        assert_eq!(e.tick(9326.0, read(4080, Status::Idle, 0, 0)), Some(Action::Start(p.packet(true))));
        e.tick(9328.0, read(3980, Status::Running, 500, 0));
        assert_eq!(e.tick(20000.0, read(3000, Status::Done, 0, 2000)), Some(Action::Stop));
        assert_eq!(e.report.capacity_mah, Some(2000));
        assert_eq!(e.report.resistance_mohm, Some(200));
        assert_eq!(e.report.score, Some(78)); // 80% - 2.5 points
    }

    #[test]
    fn resistance_probe_stops_itself() {
        let (mut e, _) = Engine::new(Job::Resistance, cell(), 0.0);
        e.tick(3.0, read(4100, Status::Idle, 0, 0));
        e.tick(4.0, read(4000, Status::Running, 200, 0));
        assert_eq!(e.tick(13.0, read(3810, Status::Running, 490, 1)), Some(Action::Stop));
        assert_eq!(e.tick(15.0, read(4000, Status::Idle, 0, 0)), Some(Action::Stop));
        assert_eq!(e.report.resistance_mohm, Some(387)); // 190 mV jump / 0.49 A
    }

    #[test]
    fn chemistries_have_their_own_codes_and_limits() {
        for chem in Chem::ALL {
            let l = chem.limits();
            let p = Profile { chem, cut_mv: l.cut_default, cells: l.max_cells, ..cell() };
            assert_eq!(Profile::from_line(&p.to_line()), Some(p));
        }
        let ni = Profile { chem: Chem::NiMh, cut_mv: 1000, cells: 2, ..cell() };
        assert_eq!(ni.packet(true)[4..7], [4, 2, 2]); // NiMH discharge is mode 2
        assert!(ni.check_voltage(2600).is_ok());
        assert!(ni.check_voltage(3260).is_err()); // a Li cell set up as 2S NiMH
        assert_eq!(Profile { chem: Chem::LiFe, ..cell() }.packet(false)[4..7], [2, 1, 0]);
    }

    #[test]
    fn stopping_on_device_cancels_cycle() {
        let (mut e, _) = Engine::new(Job::Cycle, cell(), 0.0);
        e.tick(3.0, read(3700, Status::Idle, 0, 0));
        e.tick(4.0, read(3800, Status::Running, 500, 0));
        for t in 5..8 {
            e.tick(t as f64, read(3800, Status::Idle, 0, 0));
        }
        assert!(e.finished);
    }

    #[test]
    fn wire_resistance_and_unknown_capacity() {
        for (rated, wire, expected) in [(2000, 350, Some(100)), (0, 0, None)] {
            let p = Profile { rated_mah: rated, wire_mohm: wire, ..cell() };
            let (mut e, _) = Engine::new(Job::Discharge, p.clone(), 0.0);
            e.job = Job::Cycle;
            e.tick(3.0, read(4000, Status::Idle, 0, 0));
            e.tick(4.0, read(3900, Status::Running, 500, 0));
            e.tick(20.0, read(3800, Status::Running, 500, 3));
            e.tick(23.0, read(4000, Status::Idle, 0, 0)); // total 400 mΩ
            e.tick(26.0, read(4000, Status::Idle, 0, 0));
            e.tick(28.0, read(3900, Status::Running, 500, 0));
            e.tick(9000.0, read(3000, Status::Done, 0, 2000));
            assert_eq!(e.report.score, expected);
            assert_eq!(e.report.capacity_mah, Some(2000));
        }
    }

    #[test]
    fn profile_round_trip_and_limits() {
        for p in Profile::builtin() {
            assert_eq!(Profile::from_line(&p.to_line()), Some(p));
        }
        assert!(Profile::from_line("x;lipo;7;1000;500;3000;2000;0").is_none());
        assert_eq!(health_score(3000, 2500, None), 100);
        assert_eq!(health_score(0, 2500, Some(900)), 1);
    }
}
