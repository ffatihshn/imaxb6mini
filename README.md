# SkyRC iMax B6 mini: Rust control app and unbrick notes

A small Windows app that monitors and controls the SkyRC B6 mini charger over USB, plus notes on how a unit bricked during a firmware update was recovered.

> Unofficial. Not affiliated with or endorsed by SkyRC. SkyRC and iMax are names of their owners.

![App window](docs/screenshot.png)

## Download

Get `b6mon-rs.exe` from the [latest release](https://github.com/ffatihshn/imaxb6mini/releases/latest). It is a single file for 64-bit Windows, no installer. It is not code-signed, so Windows SmartScreen may warn on first start.

## Features

- Voltage, current, power, capacity, temperature and time, with live graphs
- One-click charge, discharge and stop; saved profiles
- Chemistries: Li-ion, LiPo, LiHV, LiFe, NiMH, NiCd and lead acid (only Li-ion has been tried on hardware)
- One-click battery internal resistance measurement (holder and wiring resistance can be subtracted)
- **Cycle + score:** charge, a short rest (10 s, adjustable under Advanced options), discharge; measured capacity and a 1-100 health score
- Refuses to start when the pack voltage does not fit the selected cell count
- CSV logging
- Per-cell voltages for up to 6 cells when a balance lead is connected

## Build

You need Windows and [Rust](https://rustup.rs). Tested with the GNU toolchain (`x86_64-pc-windows-gnu`), which needs a MinGW providing `dlltool` and `windres` (for example WinLibs) on `PATH`.

```powershell
cd b6mon-rs
cargo build --release
.\target\release\b6mon-rs.exe
```

- `--cli`: print the readings once to the console
- `--raw`: also print the raw device replies

Profiles and CSV logs are written to the folder the app is started from. Rendering uses DirectX 12.

## How the health score works

`min(measured / rated capacity, 100%)`, minus a resistance penalty (1 point per 20 mΩ above 150 mΩ, at most 20). No score is given if the rated capacity is not entered. It is a rough indicator, not a lab measurement.

Li-ion cells charge to 4.2 V and discharge stops at 3.0 V by default.

## What has and has not been tested

One unit (board `100084 V19`, firmware 1.18) with a single 18650 cell:

| | Status |
|---|---|
| Voltage, current, mAh and time against the charger LCD | Matched |
| Stop and resistance measurement | Tested (with an earlier UI) |
| Starting a charge from the app, cycle + score | **Not yet tested on the device** |
| Voltage calibration against a multimeter | **Not verified** |
| Balance lead, multi-cell packs | **Not tested** |

Lithium batteries can catch fire with wrong settings. Do not charge unattended, and check cell count and chemistry every time. Use at your own risk.

## Unbricking a B6 mini

Symptom: a firmware update failed halfway and the LCD shows only small blocks.

This was tested **only** on a genuine B6 mini, board `100084 V19 2015-06-30`, MCU Megawin `MA84G564`. Clones and other board revisions may differ, so measure before you connect anything.

![MCU pins and programming pads](docs/pads-mcu.jpg)

| Pad | Signal | MCU pin |
|---|---|---|
| 1 | GND | 42 |
| 2 | +5V | 44 |
| 3 | RST | 25 |
| 5 | OCD_SDA | 27 |

1. Connect a resistor of about 45 kΩ between pad 1 and pad 5.
2. Power the charger from **USB only** (no adapter, no battery).
3. Briefly bridge pad 2 and pad 3. Pad 2 is +5V, do not let it touch anything else.
4. The PC shows a `VID_0E6A PID_030B` device (Megawin DFU).
5. Download the firmware updater below, run it and press **Upgrade**.
6. Remove the resistor when done.

## Official firmware

The firmware is not part of this repository. Get it from SkyRC:

- [B6mini_Firmware_Update_V1.20.zip](https://www.skyrc.com/files/112/B6mini_Firmware_Update_V1.20.zip) (direct download)
- [iMAX B6 mini product page](https://www.skyrc.com/iMAX_B6mini_Charger)

## Protocol

USB HID, `VID 0x0000` / `PID 0x0001`. The packet layout was learned from [libb6](https://github.com/maciek134/libb6); the Rust code here was written separately. Details: [`b6mon-rs/src/proto.rs`](b6mon-rs/src/proto.rs).

## License

[GPL-3.0](LICENSE)
