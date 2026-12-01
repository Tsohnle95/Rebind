//! `periferal` command-line tool.
//!
//! Card 01/02 commands are read-only: enumerate HID collections, optionally
//! open each collection in shared mode to read its report descriptor, and
//! write sanitized evidence. No report is ever sent to a device here.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use peripheral_core::to_hex;
use peripheral_host::discover::{AccessState, CollectionView, Inventory};
use peripheral_host::hid::HidapiTransport;
use peripheral_host::{RawCollection, classify, collect};

const USAGE: &str = "\
periferal — read-only inventory and diagnostics for the peripheral configurator

USAGE:
    periferal inventory [--probe] [--json] [--evidence <dir>]
    periferal diagnose [--json]
    periferal version
    periferal help

OPTIONS:
    --probe             Open each collection in shared mode and read its HID
                        report descriptor (no writes).
    --json              Machine-readable output.
    --evidence <dir>    Write sanitized inventory + descriptor evidence files.
";

#[derive(Default)]
struct Options {
    json: bool,
    probe: bool,
    evidence: Option<PathBuf>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--json" => options.json = true,
                "--probe" => options.probe = true,
                "--evidence" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--evidence requires a directory".to_string())?;
                    options.evidence = Some(PathBuf::from(value));
                }
                other => return Err(format!("unknown option {other:?}")),
            }
        }
        Ok(options)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        print!("{USAGE}");
        return ExitCode::from(2);
    };

    let options = match Options::parse(&args[1..]) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("error: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let result = match command {
        "inventory" => run_inventory(options),
        "diagnose" => run_inventory(Options {
            probe: true,
            ..options
        }),
        "version" => {
            println!("periferal {}", env!("CARGO_PKG_VERSION"));
            println!(
                "platform {}-{}  rust {}",
                std::env::consts::OS,
                std::env::consts::ARCH,
                option_env!("RUSTC_VERSION").unwrap_or("unknown")
            );
            Ok(())
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        other => {
            eprintln!("error: unknown command {other:?}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn platform_label() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn run_inventory(options: Options) -> Result<(), String> {
    let raw = collect().map_err(|err| err.to_string())?;
    let mut inventory = classify(&raw);

    if options.probe {
        for device in &mut inventory.devices {
            for collection in &mut device.collections {
                probe_collection(collection);
            }
        }
    }

    if options.json {
        let payload = serde_json::json!({
            "schema": 1,
            "platform": platform_label(),
            "collected_unix": unix_now(),
            "probed": options.probe,
            "inventory": inventory,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|err| err.to_string())?
        );
    } else {
        print_inventory(&inventory, options.probe);
    }

    if let Some(dir) = options.evidence {
        write_evidence(&dir, &raw, &inventory)
            .map_err(|err| format!("writing evidence to {}: {err}", dir.display()))?;
    }

    Ok(())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn probe_collection(collection: &mut CollectionView) {
    match HidapiTransport::probe_descriptor(&collection.raw.path) {
        Ok(probe) => {
            collection.reports = Some(probe.descriptor);
            collection.descriptor_raw = Some(probe.raw);
            collection.report_error = None;
            collection.access = AccessState::Opened;
        }
        Err(error) => {
            let detail = error.to_string();
            collection.access = match &error {
                peripheral_core::TransportError::AccessDenied => {
                    AccessState::Denied(detail.clone())
                }
                peripheral_core::TransportError::Busy => AccessState::Busy(detail.clone()),
                other => AccessState::Failed(other.to_string()),
            };
            collection.report_error = Some(detail);
        }
    }
}

fn print_inventory(inventory: &Inventory, probed: bool) {
    println!(
        "Peripheral inventory — platform {} · collected {} · {}",
        platform_label(),
        unix_now(),
        if probed {
            "descriptors probed"
        } else {
            "metadata only"
        }
    );

    if inventory.devices.is_empty() {
        println!("No supported devices found.");
    }

    for device in &inventory.devices {
        println!(
            "\n{} [{}]  identity={}  state={:?}{}",
            device.name,
            device.usb_id,
            device.identity,
            device.state,
            if device.serial_present {
                "  serial=present"
            } else {
                "  serial=absent"
            }
        );
        for (index, collection) in device.collections.iter().enumerate() {
            let marker = if device.control == Some(index) {
                "*"
            } else {
                " "
            };
            println!(
                " {marker} {:<8} {:04x}:{:04x}  if={:<2} access={:<6} {}",
                collection.role.label(),
                collection.usage_page,
                collection.usage,
                collection.interface_number,
                access_label(&collection.access),
                collection.report_summary()
            );
        }
    }

    if !inventory.unknown.is_empty() {
        println!("\nUnknown HID devices (discovery only, never written):");
        for unknown in &inventory.unknown {
            println!(
                "  {} {}  collections={}",
                unknown.usb_id,
                unknown.product.as_deref().unwrap_or("(no product string)"),
                unknown.collections
            );
        }
    }
}

fn access_label(access: &AccessState) -> &'static str {
    match access {
        AccessState::Unprobed => "none",
        AccessState::Opened => "opened",
        AccessState::Denied(_) => "denied",
        AccessState::Busy(_) => "busy",
        AccessState::Failed(_) => "failed",
    }
}

fn write_evidence(dir: &Path, raw: &[RawCollection], inventory: &Inventory) -> std::io::Result<()> {
    let platform = platform_label();
    let descriptors_dir = dir.join("descriptors").join(&platform);
    fs::create_dir_all(&descriptors_dir)?;

    let collections = serde_json::json!({
        "schema": 1,
        "platform": platform,
        "collected_unix": unix_now(),
        "collections": raw,
    });
    peripheral_host::write_json_atomic(
        &dir.join(format!("collections-{platform}.json")),
        &collections,
    )?;

    let snapshot = serde_json::json!({
        "schema": 1,
        "platform": platform,
        "collected_unix": unix_now(),
        "inventory": inventory,
    });
    peripheral_host::write_json_atomic(&dir.join(format!("inventory-{platform}.json")), &snapshot)?;

    for device in &inventory.devices {
        for collection in &device.collections {
            let Some(bytes) = &collection.descriptor_raw else {
                continue;
            };
            let name = format!(
                "{}-{}-{:04x}-{:04x}.hex",
                device.model.slug(),
                collection.role.label(),
                collection.usage_page,
                collection.usage
            );
            peripheral_host::write_atomic(
                &descriptors_dir.join(name),
                format!("{}\n", to_hex(bytes)).as_bytes(),
            )?;
        }
    }

    println!("\nEvidence written to {}", dir.display());
    Ok(())
}
