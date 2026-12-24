//! SkyRC B6 mini USB HID protocol: reading, starting and stopping Li charge/discharge.
//! Commands that write settings are deliberately left out.

use hidapi::{HidApi, HidDevice};

pub const VID: u16 = 0x0000;
pub const PID: u16 = 0x0001;

#[derive(Clone, Copy)]
pub enum Query {
    DeviceInfo = 0x57,
    SystemInfo = 0x5A,
    ChargeInfo = 0x55,
}

/// 0F 03 cmd 00 sum FF FF  (sum = command + 00)
fn request(q: Query) -> [u8; 7] {
    let c = q as u8;
    [0x0F, 0x03, c, 0x00, c, 0xFF, 0xFF]
}

/// Start packet. kind: LiPo, Li-ion, LiFe, LiHV, NiMH, NiCd, Pb = 0..6.
/// mode: the chemistry's plain charge or discharge code (none needs a balance lead).
/// end_mv is the full-charge voltage per cell, or the delta peak for NiMH/NiCd.
pub fn start_packet(kind: u8, cells: u8, mode: u8, charge_ma: u16, discharge_ma: u16, cut_mv: u16, end_mv: u16) -> [u8; 26] {
    let mut p = [0u8; 26];
    p[..7].copy_from_slice(&[0x0F, 0x16, 0x05, 0x00, kind, cells, mode]);
    for (at, v) in [(7, charge_ma), (9, discharge_ma), (11, cut_mv), (13, end_mv)] {
        p[at..at + 2].copy_from_slice(&v.to_be_bytes());
    }
    p[23] = p[2..23].iter().fold(0u8, |sum, b| sum.wrapping_add(*b));
    p[24] = 0xFF;
    p[25] = 0xFF;
    p
}

const STOP_PACKET: [u8; 7] = [0x0F, 0x03, 0xFE, 0x00, 0xFE, 0xFF, 0xFF];

pub struct Charger(HidDevice);

impl Charger {
    pub fn open() -> Result<Self, String> {
        let api = HidApi::new().map_err(|e| e.to_string())?;
        let dev = api.open(VID, PID).map_err(|e| format!("cannot open device: {e}"))?;
        Ok(Self(dev))
    }

    /// Keep late replies out of the next query.
    fn drain(&self) {
        let mut buf = [0u8; 64];
        for _ in 0..8 {
            if !matches!(self.0.read_timeout(&mut buf, 0), Ok(n) if n > 0) {
                break;
            }
        }
    }

    /// Sends a command; the reply is undocumented, so it is only consumed.
    /// The result is verified from the state read afterwards.
    fn send(&self, packet: &[u8]) -> Result<(), String> {
        let mut out = [0u8; 65];
        out[1..1 + packet.len()].copy_from_slice(packet);
        self.drain();
        self.0.write(&out).map_err(|e| format!("write error: {e}"))?;
        let mut buf = [0u8; 64];
        self.0.read_timeout(&mut buf, 500).map_err(|e| format!("read error: {e}"))?;
        Ok(())
    }

    pub fn start(&self, packet: &[u8; 26]) -> Result<(), String> {
        self.send(packet)
    }

    pub fn stop(&self) -> Result<(), String> {
        self.send(&STOP_PACKET)
    }

    pub fn query(&self, q: Query) -> Result<[u8; 64], String> {
        // Windows: first byte is the report ID (0), report padded to 64 bytes.
        let mut out = [0u8; 65];
        out[1..8].copy_from_slice(&request(q));
        self.drain();
        self.0.write(&out).map_err(|e| format!("write error: {e}"))?;

        // A start/stop reply may be late: wait for the reply to this command.
        let mut buf = [0u8; 64];
        for _ in 0..4 {
            let n = self
                .0
                .read_timeout(&mut buf, 500)
                .map_err(|e| format!("read error: {e}"))?;
            if n == 0 {
                return Err("no reply from device".into());
            }
            if buf[0] == 0x0F && buf[2] == q as u8 {
                return Ok(buf);
            }
        }
        Err(format!("unexpected reply: {}", hex(&buf)))
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect::<Vec<_>>().join(" ")
}

pub fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

/// Model code, version reported over USB and hardware version. The USB number is not
/// the one on the charger screen: a unit showing FW 1.20 reports 1.18 here.
pub fn device_label(b: &[u8; 64]) -> String {
    format!("Model {} | USB version {}.{:02} | HW {}.0", String::from_utf8_lossy(&b[5..11]), b[16], b[17], b[18])
}

pub struct SystemInfo {
    pub cycle_min: u8,
    pub time_limit_min: Option<u16>,
    pub cap_limit_mah: Option<u16>,
    pub low_dc_mv: u16,
    pub temp_limit_c: u8,
    pub pack_mv: u16,
    pub cells_mv: [u16; 6],
}

impl SystemInfo {
    pub fn parse(b: &[u8; 64]) -> Self {
        let mut cells_mv = [0; 6];
        for (i, c) in cells_mv.iter_mut().enumerate() {
            *c = be16(b, 20 + 2 * i);
        }
        Self {
            cycle_min: b[4],
            time_limit_min: (b[5] != 0).then(|| be16(b, 6)),
            cap_limit_mah: (b[8] != 0).then(|| be16(b, 9)),
            low_dc_mv: be16(b, 13),
            temp_limit_c: b[17],
            pack_mv: be16(b, 18),
            cells_mv,
        }
    }
}

pub enum ChargeInfo {
    Running {
        complete: bool,
        capacity_mah: u16,
        time: u16,
        voltage_mv: u16,
        current_ma: u16,
        temp_ext: u8,
        temp_int: u8,
    },
    Error(u16),
    Idle(u8),
}

impl ChargeInfo {
    pub fn parse(b: &[u8; 64]) -> Self {
        match b[4] {
            s @ (1 | 3) => Self::Running {
                complete: s == 3,
                capacity_mah: be16(b, 5),
                time: be16(b, 7),
                voltage_mv: be16(b, 9),
                current_ma: be16(b, 11),
                temp_ext: b[13],
                temp_int: b[14],
            },
            // An idle B6 mini reports "state 2, error 0".
            s @ (2 | 4) => match be16(b, 5) {
                0 => Self::Idle(s),
                code => Self::Error(code),
            },
            s => Self::Idle(s),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_bytes() {
        assert_eq!(request(Query::ChargeInfo), [0x0F, 0x03, 0x55, 0x00, 0x55, 0xFF, 0xFF]);
    }

    #[test]
    fn start_packet_matches_reference() {
        // LiPo 1S, charge 1500 mA, discharge 1000 mA, 3200/4200 mV
        let expected = [
            0x0F, 0x16, 0x05, 0x00, 0x00, 0x01, 0x00, 0x05, 0xDC, 0x03, 0xE8, 0x0C, 0x80, 0x10, 0x68,
            0, 0, 0, 0, 0, 0, 0, 0, 0xD6, 0xFF, 0xFF,
        ];
        assert_eq!(start_packet(0, 1, 0, 1500, 1000, 3200, 4200), expected);
    }

    #[test]
    fn idle_is_not_an_error() {
        let mut b = [0u8; 64];
        b[4] = 2;
        assert!(matches!(ChargeInfo::parse(&b), ChargeInfo::Idle(2)));
    }

    #[test]
    fn labels_device() {
        let mut b = [0u8; 64];
        b[5..11].copy_from_slice(b"100084");
        b[16..19].copy_from_slice(&[1, 18, 1]);
        assert_eq!(device_label(&b), "Model 100084 | USB version 1.18 | HW 1.0");
    }

    #[test]
    fn parses_system_info() {
        let mut b = [0u8; 64];
        b[18..22].copy_from_slice(&[0x2E, 0xE0, 0x0F, 0xA0]);
        let s = SystemInfo::parse(&b);
        assert_eq!((s.pack_mv, s.cells_mv[0]), (12000, 4000));
    }
}
