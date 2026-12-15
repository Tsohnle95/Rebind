//! On-machine measurement helpers (card 09).
//!
//! The numbers this produces are self-reported by the shipping binary: physical
//! footprint from `task_info(TASK_VM_INFO)`, peak resident size, CPU time from
//! `getrusage`, and a UI round-trip latency measured through Slint's event
//! loop. It is deliberately explicit about what is *not* measured (GPU/compositor
//! time, kernel USB latency, first-launch-after-boot).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;

#[derive(Clone, Debug)]
pub struct Config {
    pub json_path: String,
    pub idle_seconds: u64,
}

#[derive(Serialize, Default)]
struct Latency {
    n: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
}

#[derive(Serialize)]
struct Metrics {
    schema: u32,
    kind: &'static str,
    version: String,
    os: String,
    arch: String,
    started_unix: u64,
    first_inventory_ms: Option<u128>,
    devices: usize,
    unknown_devices: usize,
    footprint_mib: Option<f64>,
    resident_mib: Option<f64>,
    resident_peak_mib: Option<f64>,
    ui_roundtrip: Latency,
    simulated_sessions: usize,
    simulated_session_failures: usize,
    simulated_session_ms: u128,
    simulated_reconnects: usize,
    simulated_reconnect_failures: usize,
    reconnect_footprint_delta_kib: Option<f64>,
    footprint_delta_kib: Option<f64>,
    idle_seconds: u64,
    idle_cpu_ms: u128,
    idle_worker_commands: u64,
    note: &'static str,
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Run the measurement sequence, write JSON, then ask Slint to quit.
pub fn run(
    config: &Config,
    ui: slint::Weak<crate::AppWindow>,
    started: Instant,
    first_inventory_ms: Option<u128>,
    devices: usize,
    unknown: usize,
    worker_commands: Arc<AtomicU64>,
) {
    let before = sample_memory();
    let footprint_before = before.map(|m| m.footprint_bytes);

    let ui_latency = measure_ui_roundtrips(&ui, 100);
    let (session_ms, session_failures) = measure_fake_sessions(50);
    let reconnect_before = sample_memory().map(|m| m.footprint_bytes);
    let reconnect_failures = measure_reconnect_cycles(50);
    let reconnect_after = sample_memory().map(|m| m.footprint_bytes);

    let cpu_before = cpu_time();
    let commands_before = worker_commands.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_secs(config.idle_seconds));
    let cpu_after = cpu_time();
    let commands_after = worker_commands.load(Ordering::Relaxed);

    let after = sample_memory();
    let footprint_delta_kib = match (footprint_before, after.map(|m| m.footprint_bytes)) {
        (Some(a), Some(b)) => Some((b as f64 - a as f64) / 1024.0),
        _ => None,
    };

    let metrics = Metrics {
        schema: 1,
        kind: "configurator-bench",
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: os_version(),
        arch: std::env::consts::ARCH.to_string(),
        started_unix: now_unix(),
        first_inventory_ms,
        devices,
        unknown_devices: unknown,
        footprint_mib: after.map(|m| bytes_to_mib(m.footprint_bytes)),
        resident_mib: after.map(|m| bytes_to_mib(m.resident_bytes)),
        resident_peak_mib: after.map(|m| bytes_to_mib(m.resident_peak_bytes)),
        ui_roundtrip: ui_latency,
        simulated_sessions: 50,
        simulated_session_failures: session_failures,
        simulated_session_ms: session_ms,
        simulated_reconnects: 50,
        simulated_reconnect_failures: reconnect_failures,
        reconnect_footprint_delta_kib: match (reconnect_before, reconnect_after) {
            (Some(a), Some(b)) => Some((b as f64 - a as f64) / 1024.0),
            _ => None,
        },
        footprint_delta_kib,
        idle_seconds: config.idle_seconds,
        idle_cpu_ms: cpu_after.saturating_sub(cpu_before).as_millis(),
        idle_worker_commands: commands_after.saturating_sub(commands_before),
        note: "Self-reported. UI latency is an event-loop round trip, not compositor time. \
               Simulated sessions use the fake transport; no hardware write occurs. \
               Idle worker commands must stay 0 for a static configuration.",
    };

    let json = serde_json::to_string_pretty(&metrics).expect("serialize metrics");
    if let Err(error) = std::fs::write(&config.json_path, format!("{json}\n")) {
        eprintln!("bench: could not write {}: {error}", config.json_path);
    } else {
        println!(
            "bench: wrote {} (started {:?} ago)",
            config.json_path,
            started.elapsed()
        );
    }

    let _ = slint::invoke_from_event_loop(move || {
        let _ = slint::quit_event_loop();
    });
}

fn measure_ui_roundtrips(ui: &slint::Weak<crate::AppWindow>, count: usize) -> Latency {
    let mut samples: Vec<f64> = Vec::with_capacity(count);
    for _ in 0..count {
        let (tx, rx) = mpsc::channel();
        let before = Instant::now();
        let sent = slint::invoke_from_event_loop(move || {
            let _ = tx.send(());
        });
        if sent.is_err() {
            break;
        }
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(()) => samples.push(before.elapsed().as_secs_f64() * 1000.0),
            Err(_) => break,
        }
    }
    let _ = ui;
    let mut latency = Latency {
        n: samples.len(),
        ..Latency::default()
    };
    if samples.is_empty() {
        return latency;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
    latency.p50_ms = percentile(&samples, 50.0);
    latency.p95_ms = percentile(&samples, 95.0);
    latency.max_ms = *samples.last().unwrap_or(&0.0);
    latency
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((p / 100.0) * (sorted.len() as f64 - 1.0)).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

/// 50 simulated attach/detach cycles: classify the two-device fixture into
/// rows, create a session against a fresh fake handle, run one apply, then drop
/// everything. Retained objects from classification or session setup would show
/// up as footprint growth across batches. Physical replug cycles are still a
/// separate owner check.
fn measure_reconnect_cycles(count: usize) -> usize {
    use peripheral_core::Rgb;
    use peripheral_core::fake::FakeTransport;
    use peripheral_core::ids::CollectionRole;
    use peripheral_core::sensei::{self, DpiPreset};
    use peripheral_core::session::{Purpose, Session};
    use peripheral_host::discover::{RawCollection, Transport, classify};

    fn collection(usage_page: u16, usage: u16, iface: i32) -> RawCollection {
        RawCollection {
            vendor_id: 0x1038,
            product_id: 0x1722,
            product: Some("fixture".into()),
            manufacturer: Some("fixture".into()),
            release_number: 0,
            usage_page,
            usage,
            interface_number: iface,
            bus: "Usb".into(),
            transport: Transport::Usb,
            built_in: false,
            location: None,
            serial_present: true,
            serial_token: Some("fixture".into()),
            path: "fixture".into(),
        }
    }
    let raw = vec![
        collection(0x0001, 0x0002, 1),
        collection(0x0001, 0x0006, 2),
        collection(0xffc0, 0x0001, 0),
    ];

    let mut failures = 0usize;
    for _ in 0..count {
        let inventory = classify(&raw);
        let row = match inventory.devices.first() {
            Some(row) if row.control_collection().is_some() => row,
            _ => {
                failures += 1;
                continue;
            }
        };
        if row.collections_for(CollectionRole::Vendor).count() != 1 {
            failures += 1;
        }
        let mut session = Session::new(Box::new(FakeTransport::new()), 8, Duration::ZERO);
        let generation = session.generation();
        let reports = [
            sensei::encode_dpi_preset(DpiPreset::One, 800).unwrap(),
            sensei::encode_static_lighting(sensei::LedZone::Logo, Rgb::GREEN),
        ];
        for report in reports {
            if session
                .queue(generation, Purpose::Apply, report, "reconnect")
                .is_err()
            {
                failures += 1;
                break;
            }
        }
        failures += session
            .run_pending(Instant::now())
            .iter()
            .filter(|outcome| outcome.result.is_err())
            .count();
    }
    failures
}

/// Minimal-window baseline: same binary, renderer and event-loop stack, but
/// only one Text element and no discovery/worker/profiles.
pub fn run_minimal(json_path: &str, started: Instant, sample_at_ms: Option<u128>) {
    let memory = sample_memory();
    #[derive(Serialize)]
    struct Minimal<'a> {
        schema: u32,
        kind: &'a str,
        version: &'a str,
        os: String,
        arch: &'a str,
        sample_at_ms: Option<u128>,
        footprint_mib: Option<f64>,
        resident_mib: Option<f64>,
        resident_peak_mib: Option<f64>,
        note: &'a str,
    }
    let minimal = Minimal {
        schema: 1,
        kind: "minimal-window-bench",
        version: env!("CARGO_PKG_VERSION"),
        os: os_version(),
        arch: std::env::consts::ARCH,
        sample_at_ms,
        footprint_mib: memory.map(|m| bytes_to_mib(m.footprint_bytes)),
        resident_mib: memory.map(|m| bytes_to_mib(m.resident_bytes)),
        resident_peak_mib: memory.map(|m| bytes_to_mib(m.resident_peak_bytes)),
        note: "Same Slint 1.19.1 Winit + software renderer stack with one Text element;                no device discovery, worker, profiles or measurements run in this process.",
    };
    match serde_json::to_string_pretty(&minimal) {
        Ok(json) => {
            if let Err(error) = std::fs::write(json_path, format!("{json}\n")) {
                eprintln!("bench: could not write {json_path}: {error}");
            } else {
                println!(
                    "bench: wrote {json_path} ({:?} after start)",
                    started.elapsed()
                );
            }
        }
        Err(error) => eprintln!("bench: could not serialize minimal metrics: {error}"),
    }
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
}

fn measure_fake_sessions(count: usize) -> (u128, usize) {
    use peripheral_core::fake::FakeTransport;
    use peripheral_core::sensei::{self, DpiPreset};
    use peripheral_core::session::{Purpose, Session};

    let started = Instant::now();
    let mut failures = 0usize;
    for _ in 0..count {
        let fake = FakeTransport::new();
        let mut session = Session::new(Box::new(fake), 16, Duration::ZERO);
        let generation = session.generation();
        for report in [
            sensei::encode_dpi_preset(DpiPreset::One, 800).unwrap(),
            sensei::encode_dpi_preset(DpiPreset::Two, 1600).unwrap(),
            sensei::encode_static_lighting(sensei::LedZone::Logo, peripheral_core::Rgb::RED),
            sensei::encode_static_lighting(sensei::LedZone::Wheel, peripheral_core::Rgb::BLUE),
        ] {
            if session
                .queue(generation, Purpose::Apply, report, "bench")
                .is_err()
            {
                failures += 1;
                break;
            }
        }
        let outcomes = session.run_pending(Instant::now());
        failures += outcomes.iter().filter(|o| o.result.is_err()).count();
    }
    (started.elapsed().as_millis(), failures)
}

fn bytes_to_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[cfg(unix)]
fn cpu_time() -> Duration {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if status != 0 {
        return Duration::ZERO;
    }
    let usage = unsafe { usage.assume_init() };
    let seconds = usage.ru_utime.tv_sec + usage.ru_stime.tv_sec;
    let micros = usage.ru_utime.tv_usec + usage.ru_stime.tv_usec;
    Duration::from_secs(seconds as u64) + Duration::from_micros(micros as u64)
}

#[cfg(not(unix))]
fn cpu_time() -> Duration {
    Duration::ZERO
}

#[derive(Copy, Clone)]
struct Memory {
    footprint_bytes: u64,
    resident_bytes: u64,
    resident_peak_bytes: u64,
}

#[cfg(target_os = "macos")]
fn sample_memory() -> Option<Memory> {
    // task_vm_info: virtual_size (u64), region_count (u32), page_size (u32),
    // then 17 u64 counters up to and including phys_footprint at offset 144.
    const TASK_VM_INFO: i32 = 22;
    const COUNT_WORDS: u32 = 64; // 256 bytes, larger than the struct we read
    #[repr(C)]
    struct TaskVmInfo {
        virtual_size: u64,
        region_count: u32,
        page_size: u32,
        resident_size: u64,
        resident_size_peak: u64,
        device: u64,
        device_peak: u64,
        internal: u64,
        internal_peak: u64,
        external: u64,
        external_peak: u64,
        reusable: u64,
        reusable_peak: u64,
        purgeable_volatile_pmap: u64,
        purgeable_volatile_resident: u64,
        purgeable_volatile_virtual: u64,
        compressed: u64,
        compressed_peak: u64,
        compressed_lifetime: u64,
        phys_footprint: u64,
        padding: [u64; 16],
    }

    unsafe extern "C" {
        fn task_info(task: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
        static mach_task_self_: u32;
    }

    let mut info = TaskVmInfo {
        virtual_size: 0,
        region_count: 0,
        page_size: 0,
        resident_size: 0,
        resident_size_peak: 0,
        device: 0,
        device_peak: 0,
        internal: 0,
        internal_peak: 0,
        external: 0,
        external_peak: 0,
        reusable: 0,
        reusable_peak: 0,
        purgeable_volatile_pmap: 0,
        purgeable_volatile_resident: 0,
        purgeable_volatile_virtual: 0,
        compressed: 0,
        compressed_peak: 0,
        compressed_lifetime: 0,
        phys_footprint: 0,
        padding: [0; 16],
    };
    let mut count = COUNT_WORDS;
    let task = unsafe { mach_task_self_ };
    let status = unsafe {
        task_info(
            task,
            TASK_VM_INFO,
            &mut info as *mut _ as *mut i32,
            &mut count,
        )
    };
    if status != 0 || info.page_size == 0 {
        return None;
    }
    Some(Memory {
        footprint_bytes: info.phys_footprint,
        resident_bytes: info.resident_size,
        resident_peak_bytes: info.resident_size_peak,
    })
}

#[cfg(not(target_os = "macos"))]
fn sample_memory() -> Option<Memory> {
    None
}

#[cfg(target_os = "macos")]
fn os_version() -> String {
    let output = std::process::Command::new("/usr/bin/sw_vers").output();
    match output {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.starts_with("ProductVersion") || line.starts_with("BuildVersion"))
            .map(|line| {
                line.trim_start_matches("ProductVersion:")
                    .trim_start_matches("BuildVersion:")
                    .trim()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" "),
        Err(_) => "macOS (unknown build)".into(),
    }
}

#[cfg(not(target_os = "macos"))]
fn os_version() -> String {
    std::env::consts::OS.to_string()
}
