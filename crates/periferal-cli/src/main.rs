//! `periferal` command-line tool.
//!
//! Card 01/02 commands are read-only: enumerate HID collections, optionally
//! open each collection in shared mode to read its report descriptor, and
//! write sanitized evidence. No report is ever sent to a device here.

mod hw;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use peripheral_core::Rgb;

use peripheral_core::to_hex;
use peripheral_host::discover::{AccessState, CollectionView, Inventory};
use peripheral_host::hid::HidapiTransport;
use peripheral_host::{RawCollection, classify, collect};

const USAGE: &str = "\
periferal — read-only inventory and diagnostics for the peripheral configurator

USAGE:
    periferal inventory [--probe] [--json] [--evidence <dir>]
    periferal diagnose [--json]
    periferal fw [--json]
    periferal sensei-settings [--json]
    periferal sensei-dpi-set --dpi-value <n> [--save] [--dry-run] [--yes]
    periferal sensei-logo --color <#rrggbb> [--then <#rrggbb>] [--hold <secs>] [--dry-run] [--yes]
    periferal sensei-apply [--logo <#rrggbb>] [--wheel <#rrggbb>] [--dpi1 <n>] [--dpi2 <n>]
                           [--save] [--dry-run] [--yes]
    periferal k95-color --color <#rrggbb> [--hold <secs>] [--dry-run] [--yes]
    periferal k95-leave [--dry-run] [--yes]
    periferal k95-gkeys [--seconds <n>]
    periferal k95-debug [--timeout-ms <n>] [--feature-write] [--feature-read] [--repeat <n>]
    periferal enumerate-stress [--repeat <n>]
    periferal soak [--seconds <n>] [--threads <n>]
    periferal profile-save [--logo <#rrggbb>] [--wheel <#rrggbb>] [--dpi1 <n>] [--dpi2 <n>]
                           [--keyboard-color <#rrggbb>] [--name <name>] [--lighting on|off]
    periferal profile-list
    periferal keymap [--device <vid:pid>] [--serial <s>] --list
                     | --set <src-usage> <dst-usage> [--dry-run] [--yes]
                     | --restore [--dry-run] [--yes]
    periferal sensei-button --index <1-8> (--keyboard <usage> | --mouse <1-8> | --dpi | --disabled)
                            [--save] [--dry-run] [--yes]
    periferal version
    periferal help

OPTIONS:
    --probe             Open each collection in shared mode and read its HID
                        report descriptor (no writes).
    --json              Machine-readable output.
    --evidence <dir>    Write sanitized inventory + descriptor evidence files.
    --color <#rrggbb>   Colour for a hardware colour command.
    --then <#rrggbb>    Restore the Sensei logo to this colour after the hold.
    --hold <secs>       How long to keep a temporary hardware effect (default 20).
    --timeout-ms <n>    Read timeout for k95-debug (default 5000).
    --feature-write     Send the K95 identity query as a FEATURE report.
    --feature-read      After writing, try a FEATURE report read.
    --repeat <n>        Repeat the k95-debug exchange n times (default 1).
    --list              List the current macOS user key mappings.
    --device <vid:pid>  Keyboard a host mapping applies to (default the K95).
                        Use `inventory` to see attached devices; only devices
                        that publish vendor/product ids can be targeted.
    --serial <serial>   Target one unit of a keyboard model instead of every
                        unit with the same vendor/product id.
    --restore           Remove only the mappings this app created.
    --src <usage>       Source usage for --set (hex or decimal).
    --dst <usage>       Destination usage for --set (hex or decimal).
    --index <1-8>       Mouse button to remap.
    --keyboard <usage>  Map the mouse button to a keyboard usage.
    --mouse <1-8>       Map the mouse button to another mouse button.
    --dpi               Map the mouse button to the DPI switch.
    --disabled          Disable the mouse button.
    --lighting on|off   profile-save: store the mouse lighting switch; omitted
                        preserves the existing profile's flag (default on).
    --dry-run           Print the exact reports without sending anything.
    --yes               Required for any command that writes to a device.
";

#[derive(Default)]
struct Options {
    json: bool,
    probe: bool,
    evidence: Option<PathBuf>,
    color: Option<Rgb>,
    then: Option<Rgb>,
    logo: Option<Rgb>,
    wheel: Option<Rgb>,
    dpi1: Option<u16>,
    dpi2: Option<u16>,
    save: bool,
    hold: Option<u64>,
    dry_run: bool,
    yes: bool,
    timeout_ms: Option<u64>,
    seconds: Option<u64>,
    software: bool,
    threads: Option<u32>,
    feature_write: bool,
    feature_read: bool,
    repeat: Option<u32>,
    list: bool,
    restore: bool,
    src: Option<u64>,
    dst: Option<u64>,
    /// `keymap --device VID:PID`: which keyboard a host mapping applies to.
    device: Option<String>,
    /// `keymap --serial <serial>`: target one unit of a keyboard model.
    serial: Option<String>,
    index: Option<usize>,
    keyboard: Option<u8>,
    keyboard_color: Option<Rgb>,
    name: Option<String>,
    /// `profile-save` lighting flag: `Some(false)` keeps the mouse dark.
    lighting: Option<bool>,
    mouse: Option<u8>,
    dpi: bool,
    disabled: bool,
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
                "--logo" | "--wheel" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| format!("{arg} requires a #rrggbb colour"))?;
                    let color = Rgb::parse_hex(value).map_err(|error| error.to_string())?;
                    if arg == "--logo" {
                        options.logo = Some(color);
                    } else {
                        options.wheel = Some(color);
                    }
                }
                "--dpi1" | "--dpi2" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| format!("{arg} requires a DPI value"))?;
                    let dpi = value
                        .parse::<u16>()
                        .map_err(|_| format!("invalid DPI value {value:?}"))?;
                    if arg == "--dpi1" {
                        options.dpi1 = Some(dpi);
                    } else {
                        options.dpi2 = Some(dpi);
                    }
                }
                "--save" => options.save = true,
                "--color" | "--then" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| format!("{arg} requires a #rrggbb colour"))?;
                    let color = Rgb::parse_hex(value).map_err(|error| error.to_string())?;
                    if arg == "--color" {
                        options.color = Some(color);
                    } else {
                        options.then = Some(color);
                    }
                }
                "--hold" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--hold requires a number of seconds".to_string())?;
                    options.hold = Some(
                        value
                            .parse::<u64>()
                            .map_err(|_| format!("invalid --hold value {value:?}"))?,
                    );
                }
                "--list" => options.list = true,
                "--device" => {
                    options.device = Some(
                        iter.next()
                            .ok_or_else(|| "--device requires a VID:PID".to_string())?
                            .clone(),
                    );
                }
                "--serial" => {
                    options.serial = Some(
                        iter.next()
                            .ok_or_else(|| "--serial requires a value".to_string())?
                            .clone(),
                    );
                }
                "--restore" => options.restore = true,
                "--set" => {
                    let src = iter.next().ok_or_else(|| {
                        "--set requires a source and destination usage".to_string()
                    })?;
                    let dst = iter.next().ok_or_else(|| {
                        "--set requires a source and destination usage".to_string()
                    })?;
                    options.src = Some(parse_usage(src)?);
                    options.dst = Some(parse_usage(dst)?);
                }
                "--src" | "--dst" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| format!("{arg} requires a usage value"))?;
                    let parsed = parse_usage(value)?;
                    if arg == "--src" {
                        options.src = Some(parsed);
                    } else {
                        options.dst = Some(parsed);
                    }
                }
                "--index" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--index requires 1-8".to_string())?;
                    options.index = Some(
                        value
                            .parse::<usize>()
                            .map_err(|_| format!("invalid --index value {value:?}"))?,
                    );
                }
                "--keyboard-color" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--keyboard-color requires a #rrggbb colour".to_string())?;
                    options.keyboard_color =
                        Some(Rgb::parse_hex(value).map_err(|error| error.to_string())?);
                }
                "--name" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--name requires a value".to_string())?;
                    options.name = Some(value.clone());
                }
                "--lighting" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--lighting requires on or off".to_string())?;
                    options.lighting = Some(match value.as_str() {
                        "on" => true,
                        "off" => false,
                        _ => {
                            return Err(format!(
                                "invalid --lighting value {value:?}; use on or off"
                            ));
                        }
                    });
                }
                "--keyboard" | "--mouse" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| format!("{arg} requires a usage value"))?;
                    let parsed: u8 = parse_usage(value)?
                        .try_into()
                        .map_err(|_| format!("{arg} value {value:?} does not fit a byte"))?;
                    if arg == "--keyboard" {
                        options.keyboard = Some(parsed);
                    } else {
                        options.mouse = Some(parsed);
                    }
                }
                "--dpi" => options.dpi = true,
                "--disabled" => options.disabled = true,
                "--dpi-value" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--dpi-value requires a number".to_string())?;
                    options.dpi1 = Some(
                        value
                            .parse::<u16>()
                            .map_err(|_| format!("invalid --dpi-value {value:?}"))?,
                    );
                }
                "--software" => options.software = true,
                "--dry-run" => options.dry_run = true,
                "--yes" => options.yes = true,
                "--feature-write" => options.feature_write = true,
                "--feature-read" => options.feature_read = true,
                "--timeout-ms" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--timeout-ms requires a number".to_string())?;
                    options.timeout_ms = Some(
                        value
                            .parse::<u64>()
                            .map_err(|_| format!("invalid --timeout-ms value {value:?}"))?,
                    );
                }
                "--seconds" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--seconds requires a number".to_string())?;
                    options.seconds = Some(
                        value
                            .parse::<u64>()
                            .map_err(|_| format!("invalid --seconds value {value:?}"))?,
                    );
                }
                "--threads" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--threads requires a number".to_string())?;
                    options.threads = Some(
                        value
                            .parse::<u32>()
                            .map_err(|_| format!("invalid --threads value {value:?}"))?,
                    );
                }
                "--repeat" => {
                    let value = iter
                        .next()
                        .ok_or_else(|| "--repeat requires a number".to_string())?;
                    options.repeat = Some(
                        value
                            .parse::<u32>()
                            .map_err(|_| format!("invalid --repeat value {value:?}"))?,
                    );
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
        "fw" => hw::firmware(options.json),
        "sensei-settings" => hw::sensei_settings(options.json),
        "sensei-dpi-set" => match options.dpi1 {
            Some(dpi) => hw::sensei_dpi_set(dpi, options.save, options.dry_run, options.yes),
            None => Err("sensei-dpi-set requires --dpi-value <n>".into()),
        },
        "sensei-logo" => match options.color {
            Some(color) => hw::sensei_logo(
                color,
                options.then,
                Duration::from_secs(options.hold.unwrap_or(20)),
                options.dry_run,
                options.yes,
            ),
            None => Err("sensei-logo requires --color <#rrggbb>".into()),
        },
        "sensei-apply" => {
            let mut settings = peripheral_core::sensei::Settings::default();
            if let Some(logo) = options.logo {
                settings.logo = logo;
            }
            if let Some(wheel) = options.wheel {
                settings.wheel = wheel;
            }
            if let Some(dpi) = options.dpi1 {
                settings.dpi_preset_1 = dpi;
            }
            if let Some(dpi) = options.dpi2 {
                settings.dpi_preset_2 = dpi;
            }
            hw::sensei_apply(settings, options.save, options.dry_run, options.yes)
        }
        "k95-color" => match options.color {
            Some(color) => hw::k95_color(
                color,
                Duration::from_secs(options.hold.unwrap_or(20)),
                options.dry_run,
                options.yes,
            ),
            None => Err("k95-color requires --color <#rrggbb>".into()),
        },
        "k95-leave" => hw::k95_leave(options.dry_run, options.yes),
        "k95-keymap" | "keymap" => hw::k95_keymap(&options),
        "sensei-button" => hw::sensei_button(&options),
        "enumerate-stress" => hw::enumerate_stress(options.repeat.unwrap_or(20)),
        "profile-save" => hw::profile_save(&options),
        "profile-list" => hw::profile_list(),
        "soak" => hw::soak(options.seconds.unwrap_or(60), options.threads.unwrap_or(4)),
        "k95-gkeys" => hw::k95_gkey_scan(options.seconds.unwrap_or(20), options.software),
        "k95-debug" => hw::k95_debug(
            Duration::from_millis(options.timeout_ms.unwrap_or(5000)),
            options.feature_write,
            options.feature_read,
            options.repeat.unwrap_or(1),
        ),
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

fn parse_usage(value: &str) -> Result<u64, String> {
    let trimmed = value.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).map_err(|_| format!("invalid usage {value:?}"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| format!("invalid usage {value:?}"))
    }
}

fn platform_label() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn run_inventory(options: Options) -> Result<(), String> {
    peripheral_host::hid::initialize().map_err(|error| error.to_string())?;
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
        println!("  transport={}", device.transport.label());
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

    if !inventory.others.is_empty() {
        println!("\nOther input devices (read-only; no writer accepts them):");
        for device in &inventory.others {
            println!(
                "  {:<46} {:<10} {}  collections={}{}",
                device.label(),
                device.transport.label(),
                if device.built_in {
                    "built-in"
                } else {
                    "external "
                },
                device.collections.len(),
                if device.can_bind_keys {
                    "  host-key-rebind=available"
                } else {
                    ""
                }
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
