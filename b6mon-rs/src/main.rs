// Without this Windows opens an empty console window next to the app.
#![windows_subsystem = "windows"]

mod engine;
mod gui;
mod proto;

use proto::{hex, ChargeInfo, Charger, Query, SystemInfo};

/// Lets --cli and --raw print into the terminal they were started from.
#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    // SAFETY: plain Win32 call; failing (no parent console) is harmless.
    unsafe { AttachConsole(u32::MAX) };
}

#[cfg(not(windows))]
fn attach_console() {}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let raw = std::env::args().any(|a| a == "--raw");
    if !raw && !std::env::args().any(|a| a == "--cli") {
        // Some AMD OpenGL drivers fail with "LoadLibrary 87"; render with DirectX 12.
        // SAFETY: no other threads exist yet.
        unsafe { std::env::set_var("WGPU_BACKEND", "dx12") };
        return gui::run();
    }
    attach_console();
    let dev = Charger::open()?;

    let info = dev.query(Query::DeviceInfo)?;
    let sys = dev.query(Query::SystemInfo)?;
    let charge = dev.query(Query::ChargeInfo)?;

    if raw {
        println!("device: {}", hex(&info));
        println!("system: {}", hex(&sys));
        println!("charge: {}", hex(&charge));
    }

    println!("Model      : {}", String::from_utf8_lossy(&info[5..11]));
    println!("USB version: {}.{:02} (the charger screen can differ)", info[16], info[17]);

    let s = SystemInfo::parse(&sys);
    let limit = |v: Option<u16>, unit| v.map_or("off".into(), |v| format!("{v} {unit}"));
    println!("Time limit : {}", limit(s.time_limit_min, "min"));
    println!("Cap. limit : {}", limit(s.cap_limit_mah, "mAh"));
    println!("Min DC in  : {:.1} V", s.low_dc_mv as f32 / 1000.0);
    println!("Temp limit : {} °C", s.temp_limit_c);
    println!("Cycle rest : {} min", s.cycle_min);
    println!("Pack volts : {:.3} V", s.pack_mv as f32 / 1000.0);
    let cells: Vec<String> = s.cells_mv.iter().map(|c| format!("{:.3}", *c as f32 / 1000.0)).collect();
    println!("Cells      : {} V", cells.join(" / "));

    match ChargeInfo::parse(&charge) {
        ChargeInfo::Running { complete, capacity_mah, time, voltage_mv, current_ma, temp_ext, temp_int } => {
            println!("State      : {}", if complete { "done" } else { "running" });
            println!("Voltage    : {:.3} V", voltage_mv as f32 / 1000.0);
            println!("Current    : {:.2} A", current_ma as f32 / 1000.0);
            println!("Capacity   : {capacity_mah} mAh");
            println!("Time       : {:02}:{:02}", time / 60, time % 60);
            println!("Temp       : internal {temp_int} °C, external {temp_ext} °C");
        }
        ChargeInfo::Error(code) => println!("State      : error 0x{code:04X}"),
        ChargeInfo::Idle(state) => println!("State      : idle (code {state})"),
    }
    Ok(())
}
