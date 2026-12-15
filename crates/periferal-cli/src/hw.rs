//! Hardware commands: read-only queries and explicit, reversible writes.
//!
//! These are deliberately conservative. The firmware queries are read-only.
//! The Sensei colour is a volatile FEATURE write (no save). The K95 colour
//! requires entering software lighting mode; a drop guard always sends the
//! documented exit sequence, and the command refuses to run without `--yes`.

use std::thread::sleep;
use std::time::{Duration, Instant};

use peripheral_core::Rgb;
use peripheral_core::ids::Model;
use peripheral_core::k95;
use peripheral_core::sensei::{self, FirmwareVersion, LedZone};
use peripheral_core::session::{Purpose, Session};
use peripheral_core::to_hex;
use peripheral_core::transport::{Report, ReportKind, Transport};
use peripheral_host::discover::{DeviceRow, Inventory};
use peripheral_host::{HidapiTransport, classify, collect};

fn load_inventory() -> Result<Inventory, String> {
    collect()
        .map(|raw| classify(&raw))
        .map_err(|error| error.to_string())
}

fn open_control(row: &DeviceRow) -> Result<HidapiTransport, String> {
    let collection = row.control_collection().ok_or_else(|| {
        format!(
            "{} has no usable vendor collection (state {:?})",
            row.name, row.state
        )
    })?;
    HidapiTransport::open(&collection.raw.path).map_err(|error| {
        format!(
            "opening {} ({:04x}:{:04x}): {error}",
            row.name, collection.usage_page, collection.usage
        )
    })
}

fn describe_control(row: &DeviceRow) -> Option<String> {
    row.control_collection().map(|collection| {
        format!(
            "{}-{:04x}:{:04x} iface {}",
            row.name, collection.usage_page, collection.usage, collection.interface_number
        )
    })
}

struct QueryOutcome {
    wrote_hex: String,
    wrote_len: usize,
    read_hex: Option<String>,
    error: Option<String>,
    sensei: Option<FirmwareVersion>,
    k95: Option<k95::FirmwareInfo>,
}

fn query_sensei(row: &DeviceRow) -> QueryOutcome {
    let query = sensei::encode_firmware_query();
    let mut outcome = QueryOutcome {
        wrote_hex: query.hex(),
        wrote_len: query.payload.len(),
        read_hex: None,
        error: None,
        sensei: None,
        k95: None,
    };
    let mut transport = match open_control(row) {
        Ok(transport) => transport,
        Err(error) => {
            outcome.error = Some(error);
            return outcome;
        }
    };
    if let Err(error) = transport.write(&query) {
        outcome.error = Some(format!("write failed: {error}"));
        return outcome;
    }
    let mut buffer = [0u8; 64];
    match transport.read(ReportKind::Input, &mut buffer, sensei::FIRMWARE_TIMEOUT) {
        Ok(count) => {
            let bytes = &buffer[..count];
            outcome.read_hex = Some(to_hex(bytes));
            outcome.sensei = FirmwareVersion::parse(bytes);
            if outcome.sensei.is_none() {
                outcome.error = Some(format!("reply too short ({count} B)"));
            }
        }
        Err(error) => outcome.error = Some(format!("read failed: {error}")),
    }
    outcome
}

fn query_k95(row: &DeviceRow) -> QueryOutcome {
    let query = k95::encode_firmware_query();
    let mut outcome = QueryOutcome {
        wrote_hex: query.hex(),
        wrote_len: query.payload.len(),
        read_hex: None,
        error: None,
        sensei: None,
        k95: None,
    };
    let mut transport = match open_control(row) {
        Ok(transport) => transport,
        Err(error) => {
            outcome.error = Some(error);
            return outcome;
        }
    };
    if let Err(error) = transport.write(&query) {
        outcome.error = Some(format!("write failed: {error}"));
        return outcome;
    }

    // On macOS 27 this board latches the identity reply in its 64-byte
    // FEATURE report (HIDAPI prefixes the report ID), while the interrupt IN
    // pipe stays silent. Poll the feature report briefly, then try the input
    // pipe as a fallback for other hosts/firmware.
    let deadline = Instant::now() + k95::FIRMWARE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut buffer = [0u8; 65];
        match transport.read(
            ReportKind::Feature,
            &mut buffer,
            remaining.min(Duration::from_millis(250)),
        ) {
            Ok(count) => {
                let bytes = &buffer[..count];
                if let Ok(info) = k95::FirmwareInfo::parse(bytes) {
                    outcome.read_hex = Some(to_hex(bytes));
                    outcome.k95 = Some(info);
                    return outcome;
                }
                if count > 0 {
                    outcome.read_hex = Some(to_hex(bytes));
                }
            }
            Err(peripheral_core::TransportError::Timeout(_)) => {}
            Err(error) => {
                outcome.error = Some(format!("feature read failed: {error}"));
                return outcome;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if !remaining.is_zero() {
        let mut buffer = [0u8; 64];
        match transport.read(ReportKind::Input, &mut buffer, remaining) {
            Ok(count) => {
                let bytes = &buffer[..count];
                if let Ok(info) = k95::FirmwareInfo::parse(bytes) {
                    outcome.read_hex = Some(to_hex(bytes));
                    outcome.k95 = Some(info);
                    return outcome;
                }
            }
            Err(error) => outcome.error = Some(format!("input read failed: {error}")),
        }
    }
    if outcome.k95.is_none() && outcome.error.is_none() {
        outcome.error = Some("timed out waiting for the identity reply".into());
    }
    outcome
}

pub fn firmware(json: bool) -> Result<(), String> {
    let inventory = load_inventory()?;
    let sensei_row = inventory.device(Model::Sensei310);
    let k95_row = inventory.device(Model::K95Platinum);

    let sensei_outcome = sensei_row.map(query_sensei);
    let k95_outcome = k95_row.map(query_k95);

    if json {
        let payload = serde_json::json!({
            "schema": 1,
            "kind": "firmware-query",
            "read_only": true,
            "sensei": sensei_outcome.as_ref().map(|outcome| serde_json::json!({
                "control": sensei_row.and_then(describe_control),
                "wrote_hex": outcome.wrote_hex,
                "wrote_len": outcome.wrote_len,
                "read_hex": outcome.read_hex,
                "parsed": outcome.sensei.map(|version| serde_json::json!({
                    "raw": version.raw,
                    "display": version.display(),
                    "bcd_valid": version.bcd_valid,
                })),
                "error": outcome.error,
            })),
            "k95": k95_outcome.as_ref().map(|outcome| serde_json::json!({
                "control": k95_row.and_then(describe_control),
                "wrote_hex": outcome.wrote_hex,
                "wrote_len": outcome.wrote_len,
                "read_hex": outcome.read_hex,
                "parsed": outcome.k95.as_ref().map(|info| serde_json::json!({
                    "version": format!("{}.{:02}", info.display_version().0, info.display_version().1),
                    "version_raw": info.version,
                    "bootloader": info.bootloader,
                    "vendor": info.vendor,
                    "product": info.product,
                    "poll_rate_code": info.poll_rate_code,
                    "layout": info.layout,
                })),
                "error": outcome.error,
            })),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|error| error.to_string())?
        );
        return Ok(());
    }

    println!("Firmware query (read-only; no mode change, no flash write)");
    match (sensei_row, sensei_outcome.as_ref()) {
        (Some(row), Some(outcome)) => {
            println!("\n{} [{}]", row.name, row.usb_id);
            print_outcome(outcome);
            match &outcome.sensei {
                Some(version) => {
                    println!(
                        "  parsed: firmware {} (raw {:02x} {:02x}, BCD {})",
                        version.display(),
                        version.raw[0],
                        version.raw[1],
                        if version.bcd_valid {
                            "valid"
                        } else {
                            "invalid"
                        }
                    );
                    println!(
                        "  note: rivalcfg prints the same bytes as \"{}\".{}; this unit's USB \
                         bcdDevice is 0x0124 (1.24), so the BCD reading is used here.",
                        version.raw[0], version.raw[1]
                    );
                }
                None => println!("  parsed: no version"),
            }
        }
        _ => println!("\nSteelSeries Sensei 310: not attached"),
    }

    match (k95_row, k95_outcome.as_ref()) {
        (Some(row), Some(outcome)) => {
            println!("\n{} [{}]", row.name, row.usb_id);
            print_outcome(outcome);
            match &outcome.k95 {
                Some(info) => {
                    let (major, minor) = info.display_version();
                    println!(
                        "  parsed: firmware {major}.{minor:02}, bootloader {:04x}, id {:04x}:{:04x}, \
                         poll-rate code {}, layout {}",
                        info.bootloader,
                        info.vendor,
                        info.product,
                        info.poll_rate_code,
                        info.layout
                    );
                }
                None => println!("  parsed: no firmware info"),
            }
        }
        _ => println!("\nCorsair K95 RGB Platinum: not attached"),
    }
    Ok(())
}

fn print_outcome(outcome: &QueryOutcome) {
    println!(
        "  wrote {} B: {}",
        outcome.wrote_len,
        truncate_hex(&outcome.wrote_hex)
    );
    match &outcome.read_hex {
        Some(hex) => println!("  read {} B: {}", hex.len() / 2, truncate_hex(hex)),
        None => println!("  read: none"),
    }
    if let Some(error) = &outcome.error {
        println!("  error: {error}");
    }
}

fn truncate_hex(hex: &str) -> String {
    const MAX_BYTES: usize = 24;
    if hex.len() <= MAX_BYTES * 2 {
        hex.to_string()
    } else {
        format!("{}… ({} B)", &hex[..MAX_BYTES * 2], hex.len() / 2)
    }
}

fn print_frame(label: &str, report: &Report) {
    println!(
        "{label}: {} (payload {} B, framed {} B)\n  payload {}\n  framed  {}",
        report.kind.as_str(),
        report.payload.len(),
        report.framed().len(),
        report.hex(),
        to_hex(&report.framed())
    );
}

pub fn sensei_logo(
    color: Rgb,
    restore: Option<Rgb>,
    hold: Duration,
    dry_run: bool,
    confirmed: bool,
) -> Result<(), String> {
    let report = sensei::encode_static_lighting(LedZone::Logo, color);
    print_frame("Sensei logo", &report);
    if dry_run {
        println!("dry run: nothing sent");
        return Ok(());
    }
    if !confirmed {
        return Err(
            "refusing without --yes: this writes a temporary colour to the mouse. \
             It is volatile (no save command) and a replug restores the stored lighting."
                .into(),
        );
    }

    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::Sensei310)
        .ok_or("SteelSeries Sensei 310 is not attached")?;
    let mut transport = open_control(row)?;
    transport
        .write(&report)
        .map_err(|error| format!("writing logo colour: {error}"))?;
    println!("Wrote the logo colour. Look at the mouse logo now.");
    sleep(hold);

    match restore {
        Some(color) => {
            let report = sensei::encode_static_lighting(LedZone::Logo, color);
            transport
                .write(&report)
                .map_err(|error| format!("restoring logo colour: {error}"))?;
            println!("Restored the logo to {}", color.to_hex());
        }
        None => println!(
            "No --then colour supplied. Lighting was not saved: unplug and replug the mouse \
             to return it to the lighting stored on the device."
        ),
    }
    Ok(())
}

/// Owns the K95 transport while software lighting is active and always sends
/// the documented exit sequence (hardware lighting restore first) before
/// closing.
struct K95ModeGuard {
    transport: Option<HidapiTransport>,
}

impl K95ModeGuard {
    fn open(row: &DeviceRow) -> Result<Self, String> {
        Ok(Self {
            transport: Some(open_control(row)?),
        })
    }

    fn transport(&mut self) -> &mut HidapiTransport {
        self.transport
            .as_mut()
            .expect("transport present until leave()")
    }

    fn send_leave(&mut self) -> Result<(), String> {
        let Some(transport) = self.transport.as_mut() else {
            return Ok(());
        };
        for (index, packet) in k95::encode_leave_software_mode().iter().enumerate() {
            transport
                .write(packet)
                .map_err(|error| format!("leaving software mode (packet {index}): {error}"))?;
            sleep(k95::MODE_GAP);
        }
        Ok(())
    }

    fn leave(mut self) -> Result<(), String> {
        let result = self.send_leave();
        self.transport = None;
        result
    }
}

impl Drop for K95ModeGuard {
    fn drop(&mut self) {
        if self.transport.is_some() {
            let _ = self.send_leave();
        }
    }
}

pub fn k95_color(color: Rgb, hold: Duration, dry_run: bool, confirmed: bool) -> Result<(), String> {
    let plan = k95::encode_static_color_plan(color);
    println!(
        "K95 static colour plan for {}: {} packets of 64 B",
        color.to_hex(),
        plan.len()
    );
    if dry_run {
        for (index, packet) in plan.iter().enumerate() {
            println!("  {index:02}: {}", packet.hex());
        }
        println!("dry run: nothing sent");
        return Ok(());
    }
    if !confirmed {
        return Err(
            "refusing without --yes: this enters software lighting mode on the keyboard. \
             Ordinary typing keeps working (the HID routing table is programmed), and the exit \
             sequence restores onboard lighting. If the process is killed mid-test the keyboard \
             stays in software mode showing the last colour until it is unplugged."
                .into(),
        );
    }

    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::K95Platinum)
        .ok_or("Corsair K95 RGB Platinum is not attached")?;

    let mut guard = K95ModeGuard::open(row)?;
    for (index, packet) in plan.iter().enumerate() {
        guard
            .transport()
            .write(packet)
            .map_err(|error| format!("writing packet {index}: {error}"))?;
        sleep(if index == 0 {
            k95::MODE_GAP
        } else {
            k95::COMMAND_GAP
        });
    }
    println!(
        "Software lighting is active. Look at the keyboard: all keys should be {}.",
        color.to_hex()
    );
    println!(
        "Ordinary typing should be unaffected. Restoring onboard lighting in {} s…",
        hold.as_secs()
    );
    sleep(hold);

    guard.leave()?;
    println!(
        "Sent the exit sequence (hardware lighting restore, then 07 04 01 twice). Onboard \
         lighting should be back."
    );
    Ok(())
}

pub fn k95_leave(dry_run: bool, confirmed: bool) -> Result<(), String> {
    let packets = k95::encode_leave_software_mode();
    if dry_run {
        for packet in &packets {
            println!("packet: {}", packet.hex());
        }
        return Ok(());
    }
    if !confirmed {
        return Err("refusing without --yes".into());
    }
    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::K95Platinum)
        .ok_or("Corsair K95 RGB Platinum is not attached")?;
    let mut transport = open_control(row)?;
    for packet in &packets {
        transport
            .write(packet)
            .map_err(|error| format!("leaving software mode: {error}"))?;
        sleep(k95::MODE_GAP);
    }
    println!(
        "Sent the exit sequence (hardware lighting restore, then 07 04 01 twice). The keyboard \
         should be back in hardware lighting mode."
    );
    Ok(())
}

/// Transport experiment for the K95 vendor collection. Sends only the
/// read-only identity query (or the same bytes as a feature report), then
/// reports every input/feature reply it sees. Used to prove which pipe the
/// board answers on before any mode-changing write is attempted.
pub fn k95_debug(
    timeout: Duration,
    feature_write: bool,
    feature_read: bool,
    repeats: u32,
) -> Result<(), String> {
    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::K95Platinum)
        .ok_or("Corsair K95 RGB Platinum is not attached")?;
    let control = row
        .control_collection()
        .ok_or("K95 has no control collection")?;
    println!(
        "K95 control collection: {:04x}:{:04x} interface {} ({} B input, {} B output, {} B feature)",
        control.usage_page,
        control.usage,
        control.interface_number,
        control
            .reports
            .as_ref()
            .and_then(|reports| reports.max_bytes(ReportKind::Input))
            .unwrap_or(0),
        control
            .reports
            .as_ref()
            .and_then(|reports| reports.max_bytes(ReportKind::Output))
            .unwrap_or(0),
        control
            .reports
            .as_ref()
            .and_then(|reports| reports.max_bytes(ReportKind::Feature))
            .unwrap_or(0),
    );

    let mut transport = open_control(row)?;

    for attempt in 0..repeats {
        let query = k95::encode_firmware_query();
        let report = if feature_write {
            Report::new(ReportKind::Feature, 0, query.payload.clone())
        } else {
            query.clone()
        };
        match transport.write(&report) {
            Ok(()) => println!(
                "attempt {attempt}: wrote {} B as {:?} report",
                report.payload.len(),
                report.kind
            ),
            Err(error) => {
                println!("attempt {attempt}: write failed: {error}");
                continue;
            }
        }

        if feature_read {
            // HIDAPI treats buffer[0] as the report ID and requests
            // len-1 bytes, so a 65-byte buffer asks for the full 64-byte
            // unnumbered feature report.
            let mut buffer = [0u8; 65];
            match transport.read(ReportKind::Feature, &mut buffer, Duration::from_millis(500)) {
                Ok(count) => println!(
                    "  feature reply {count} B: {}",
                    to_hex(&buffer[..count.min(64)])
                ),
                Err(error) => println!("  feature read: {error}"),
            }
        }

        let deadline = Instant::now() + timeout;
        let mut seen = 0usize;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                println!("  input: no reply within {timeout:?}");
                break;
            }
            let mut buffer = [0u8; 64];
            match transport.read(ReportKind::Input, &mut buffer, remaining) {
                Ok(count) => {
                    seen += 1;
                    println!(
                        "  input[{seen}] {count} B: {}",
                        to_hex(&buffer[..count.min(32)])
                    );
                    if buffer.first() == Some(&0x0e) {
                        break;
                    }
                }
                Err(peripheral_core::TransportError::Timeout(_)) => {
                    println!("  input: no reply within {timeout:?}");
                    break;
                }
                Err(error) => {
                    println!("  input read failed: {error}");
                    break;
                }
            }
        }
        sleep(k95::MODE_GAP);
    }
    Ok(())
}

/// Apply the Sensei's DPI presets and both lighting zones in one ordered
/// transaction, optionally followed by the global Save.
pub fn sensei_apply(
    settings: sensei::Settings,
    save: bool,
    dry_run: bool,
    confirmed: bool,
) -> Result<(), String> {
    let reports = settings.encode_apply().map_err(|error| error.to_string())?;
    println!(
        "Sensei apply plan: logo {}, wheel {}, DPI {} / {}{}",
        settings.logo.to_hex(),
        settings.wheel.to_hex(),
        settings.dpi_preset_1,
        settings.dpi_preset_2,
        if save {
            " + SAVE"
        } else {
            " (volatile; no save)"
        }
    );
    for (index, report) in reports.iter().enumerate() {
        println!(
            "  {index}: {:>7} {} B  {}",
            report.kind.as_str(),
            report.payload.len(),
            report.hex()
        );
    }
    if dry_run {
        println!("dry run: nothing sent");
        return Ok(());
    }
    if !confirmed {
        return Err(
            "refusing without --yes: this writes volatile DPI/lighting state to the mouse".into(),
        );
    }
    if save {
        println!(
            "WARNING: --save writes the staged state to the mouse's flash. The previous \
             onboard values cannot be read back, so they cannot be restored afterwards."
        );
    }

    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::Sensei310)
        .ok_or("SteelSeries Sensei 310 is not attached")?;
    let transport = open_control(row)?;

    let mut session = Session::new(Box::new(transport), reports.len() + 2, sensei::COMMAND_GAP);
    let generation = session.generation();
    let labels = ["dpi 1", "dpi 2", "logo", "wheel", "buttons", "save"];
    for (index, report) in reports.into_iter().enumerate() {
        session
            .queue(
                generation,
                Purpose::Apply,
                report,
                labels.get(index).copied().unwrap_or("apply"),
            )
            .map_err(|error| error.to_string())?;
    }
    if save {
        session
            .queue(generation, Purpose::Save, sensei::encode_save(), "save")
            .map_err(|error| error.to_string())?;
    }

    let mut failures = 0usize;
    while session.pending() > 0 {
        let outcomes = session.run_pending(Instant::now());
        if outcomes.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        for outcome in outcomes {
            match &outcome.result {
                Ok(()) => println!("  wrote {}: ok", outcome.label),
                Err(error) => {
                    failures += 1;
                    println!("  wrote {}: FAILED: {error}", outcome.label);
                }
            }
        }
    }
    if failures > 0 {
        return Err(format!("{failures} step(s) failed"));
    }
    println!(
        "Applied. Pointer movement and clicking should be unaffected.{}",
        if save {
            " Settings were saved to the device."
        } else {
            " Nothing was saved: a replug restores the stored values."
        }
    );
    Ok(())
}

/// Resolve which keyboard service a host key mapping applies to.
///
/// `--device VID:PID` targets any keyboard; without it the K95 is the default.
/// Devices that publish no vendor/product id (the Mac's internal keyboard)
/// cannot be targeted: hidutil would fall back to matching a product string,
/// and product strings are never identity in this project.
pub fn keymap_target(options: &crate::Options) -> Result<peripheral_host::HostTarget, String> {
    use peripheral_host::hostkeymap::{HostTarget, K95_TARGET};

    let Some(spec) = options.device.as_deref() else {
        return Ok(K95_TARGET);
    };
    if spec.eq_ignore_ascii_case("k95") {
        return Ok(K95_TARGET);
    }
    let (vendor, product) = spec
        .split_once(':')
        .ok_or_else(|| format!("--device expects VID:PID in hex, got {spec:?}"))?;
    let parse = |text: &str| {
        u16::from_str_radix(text.trim().trim_start_matches("0x"), 16)
            .map_err(|_| format!("--device: {text:?} is not a hex id"))
    };
    let target = HostTarget::new(parse(vendor)?, parse(product)?);
    if target.vendor_id == 0 && target.product_id == 0 {
        return Err(
            "that device publishes no vendor/product id, so hidutil cannot match it".into(),
        );
    }
    Ok(match options.serial.as_deref() {
        Some(serial) if !serial.is_empty() => target.with_serial(Some(serial)),
        _ => target,
    })
}

/// `keymap` (alias `k95-keymap`): list, apply, or restore the macOS host-only
/// key mappings for one keyboard. This is a host mapping, not a firmware
/// binding, and only the entries this app created for that device are removed.
pub fn k95_keymap(options: &crate::Options) -> Result<(), String> {
    use peripheral_host::hostkeymap;

    let target = keymap_target(options)?;
    if options.list {
        let mappings = hostkeymap::read_for(&target)?;
        let owned = hostkeymap::load_owned()?;
        let owned_here = owned
            .devices
            .iter()
            .find(|device| hostkeymap::same_target(&device.target, &target))
            .map(|device| device.mappings.clone())
            .unwrap_or_default();
        if mappings.is_empty() {
            println!(
                "No UserKeyMapping entries for {:04x}:{:04x}.",
                target.vendor_id, target.product_id
            );
        } else {
            println!(
                "Current UserKeyMapping entries for {:04x}:{:04x} (owned by this app marked *):",
                target.vendor_id, target.product_id
            );
            for mapping in &mappings {
                let mine = if owned_here.contains(mapping) {
                    "*"
                } else {
                    " "
                };
                println!(
                    " {mine} src {:#x} (usage {:#x}) -> dst {:#x} (usage {:#x})",
                    mapping.src,
                    mapping.src_usage(),
                    mapping.dst,
                    mapping.dst_usage()
                );
            }
        }
        return Ok(());
    }

    if options.restore {
        if !options.yes && !options.dry_run {
            return Err("refusing without --yes: this changes the active keyboard mapping".into());
        }
        if options.dry_run {
            let owned = hostkeymap::load_owned()?;
            let count: usize = owned
                .devices
                .iter()
                .map(|device| device.mappings.len())
                .sum();
            println!("dry run: would remove {count} owned mapping(s)");
            return Ok(());
        }
        let removed = hostkeymap::restore()?;
        println!("Removed {removed} mapping(s) created by this app; other entries were preserved.");
        return Ok(());
    }

    let (src, dst) = match (options.src, options.dst) {
        (Some(src), Some(dst)) => (src, dst),
        _ => return Err("keymap needs --list, --restore or --set <src> <dst>".into()),
    };
    // Apple's documented form is 0x700000000 | usage; bare usages are accepted
    // by the CLI for convenience. Writing raw 4/5 stores a value the HID system
    // does not treat as a keyboard-page mapping.
    let mapping = if src > 0xffff || dst > 0xffff {
        peripheral_host::KeyMapping { src, dst }
    } else {
        peripheral_host::KeyMapping::new(src as u32, dst as u32)
    };
    if options.dry_run {
        println!(
            "dry run: would map src {src:#x} (usage {:#x}) to dst {dst:#x} (usage {:#x})",
            mapping.src_usage(),
            mapping.dst_usage()
        );
        return Ok(());
    }
    if !options.yes {
        return Err(
            "refusing without --yes: this sets a host-only keyboard mapping that lasts until the \
             keyboard reconnects or the session ends"
                .into(),
        );
    }
    let active = hostkeymap::apply_for(&target, &[mapping])?;
    println!(
        "Applied to {:04x}:{:04x}. That keyboard service now has {} mapping(s); this app owns 1 \
         and will only remove that one on restore. The mapping is host-only and does not survive \
         reconnect.",
        target.vendor_id,
        target.product_id,
        active.len()
    );
    Ok(())
}

/// `sensei-button`: remap one of the mouse's eight buttons while keeping the
/// other seven at their known defaults (the firmware resets omitted buttons).
pub fn sensei_button(options: &crate::Options) -> Result<(), String> {
    use peripheral_core::sensei::{ButtonAction, ButtonMap};

    let index = options
        .index
        .ok_or("sensei-button requires --index <1-8>")?;
    if !(1..=8).contains(&index) {
        return Err("--index must be 1..=8".into());
    }
    let action = match (
        options.keyboard,
        options.mouse,
        options.dpi,
        options.disabled,
    ) {
        (Some(usage), None, false, false) => ButtonAction::Keyboard { usage },
        (None, Some(button), false, false) => ButtonAction::MouseButton(button),
        (None, None, true, false) => ButtonAction::DpiSwitch,
        (None, None, false, true) => ButtonAction::Disabled,
        _ => {
            return Err(
                "choose exactly one of --keyboard <usage>, --mouse <1-8>, --dpi, --disabled".into(),
            );
        }
    };
    let map = ButtonMap::default_map()
        .with(index - 1, action)
        .map_err(|error| error.to_string())?;
    let report = map.encode().map_err(|error| error.to_string())?;
    println!(
        "Sensei button map: button {index} -> {} (full 8-button map, {} payload bytes)",
        action.label(),
        report.payload.len()
    );
    println!("  payload {}", report.hex());
    if options.dry_run {
        println!("dry run: nothing sent");
        return Ok(());
    }
    if !options.yes {
        return Err(
            "refusing without --yes: this replaces the eight-button map on the mouse".into(),
        );
    }
    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::Sensei310)
        .ok_or("SteelSeries Sensei 310 is not attached")?;
    let mut transport = open_control(row)?;
    transport
        .write(&report)
        .map_err(|error| format!("writing the button map: {error}"))?;
    if options.save {
        println!(
            "WARNING: --save writes the map to flash; the previous onboard map cannot be read back."
        );
        transport
            .write(&sensei::encode_save())
            .map_err(|error| format!("saving: {error}"))?;
    }
    println!(
        "Sent. The mouse does not acknowledge button writes; verify the side button physically.{}",
        if options.save {
            " Saved to the device."
        } else {
            " Nothing was saved: a replug restores the stored map."
        }
    );
    Ok(())
}

/// Diagnostic: repeat HIDAPI enumeration in one process to expose backend
/// lifetime bugs. Read-only; opens nothing.
pub fn enumerate_stress(iterations: u32) -> Result<(), String> {
    use std::time::Instant;
    let started = Instant::now();
    for index in 0..iterations {
        let rows = collect().map_err(|error| error.to_string())?;
        if index % 10 == 0 {
            println!("iteration {index}: {} collections", rows.len());
        }
    }
    println!("{iterations} enumerations in {:?}", started.elapsed());
    Ok(())
}

/// Concurrent, read-only HIDAPI soak: several threads enumerate and open
/// descriptor handles at once. This is the stress case that used to corrupt
/// hidapi's global macOS IOHIDManager; all access now goes through one locked
/// context. No report is ever written.
pub fn soak(seconds: u64, threads: u32) -> Result<(), String> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let stop = Arc::new(AtomicBool::new(false));
    let enumerations = Arc::new(AtomicUsize::new(0));
    let opens = Arc::new(AtomicUsize::new(0));
    let failures = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();

    for _ in 0..threads.max(1) {
        let stop = Arc::clone(&stop);
        let enumerations = Arc::clone(&enumerations);
        let opens = Arc::clone(&opens);
        let failures = Arc::clone(&failures);
        handles.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match collect() {
                    Ok(raw) => {
                        let inventory = classify(&raw);
                        enumerations.fetch_add(1, Ordering::Relaxed);
                        if let Some(path) = inventory
                            .devices
                            .iter()
                            .find_map(|row| row.control_collection().map(|c| c.raw.path.clone()))
                        {
                            match HidapiTransport::probe_descriptor(&path) {
                                Ok(_) => {
                                    opens.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(_) => {
                                    failures.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    Err(_) => {
                        failures.fetch_add(1, Ordering::Relaxed);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }));
    }

    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    stop.store(true, Ordering::Relaxed);
    for handle in handles {
        let _ = handle.join();
    }
    println!(
        "soak: {seconds}s, {threads} threads, {} enumerations, {} descriptor opens, {} failures",
        enumerations.load(Ordering::Relaxed),
        opens.load(Ordering::Relaxed),
        failures.load(Ordering::Relaxed)
    );
    Ok(())
}

/// Resolve a profile's lighting switch on save: an explicit `--lighting`
/// wins, otherwise the existing profile's flag is kept, and a brand-new
/// profile starts enabled.
fn lighting_enabled_for(existing: Option<bool>, requested: Option<bool>) -> bool {
    requested.or(existing).unwrap_or(true)
}

/// A new Sensei profile id. The historical `default-sensei-310` id belongs to
/// the first profile of the model; if the store already owns that id under a
/// different name, writing a new name over it would rename and overwrite that
/// profile, so mint a distinct id instead.
fn new_sensei_profile_id(store: &peripheral_core::profile::ProfileStore, name: &str) -> String {
    if store
        .profiles_for(peripheral_core::Model::Sensei310)
        .next()
        .is_none()
    {
        return "default-sensei-310".to_string();
    }
    let mut stem: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while stem.contains("--") {
        stem = stem.replace("--", "-");
    }
    let stem = stem.trim_matches('-');
    let stem = if stem.is_empty() { "profile" } else { stem };
    let base = format!("sensei-310-{stem}");
    if store.get(&base).is_none() {
        return base;
    }
    let mut suffix = 2;
    loop {
        let candidate = format!("{base}-{suffix}");
        if store.get(&candidate).is_none() {
            return candidate;
        }
        suffix += 1;
    }
}

/// `profile-save`: persist portable values to the per-user profile store. No
/// device is opened and nothing is applied; the window loads these profiles.
pub fn profile_save(options: &crate::Options) -> Result<(), String> {
    use peripheral_core::profile::{K95Settings, Profile, ProfileStore, SenseiSettings, Settings};
    use peripheral_host::store::{config_root, load_json_opt, write_atomic};

    let path = config_root().join("profiles.json");
    let mut store = match load_json_opt::<ProfileStore>(&path) {
        Ok(Some(store)) => store,
        Ok(None) => ProfileStore::new(),
        Err(error) => {
            return Err(format!(
                "refusing to overwrite unreadable profiles at {}: {error}",
                path.display()
            ));
        }
    };
    let name = options.name.clone().unwrap_or_else(|| "Daily".to_string());
    let mut saved = Vec::new();

    if options.logo.is_some()
        || options.wheel.is_some()
        || options.dpi1.is_some()
        || options.dpi2.is_some()
        || options.lighting.is_some()
    {
        // Update the existing same-named Sensei profile instead of always
        // writing the GUI's first-profile id. Its lighting switch is preserved
        // when --lighting is omitted, so a CLI save cannot silently turn a
        // disabled profile back on.
        let existing = store.find_named(peripheral_core::Model::Sensei310, &name);
        let existing_settings = existing.and_then(|profile| match &profile.settings {
            Settings::Sensei310(settings) => Some(settings.clone()),
            Settings::K95Platinum(_) => None,
        });
        let lighting_enabled = lighting_enabled_for(
            existing_settings.as_ref().map(|s| s.lighting_enabled),
            options.lighting,
        );
        let id = match existing {
            Some(profile) => profile.id.clone(),
            None => new_sensei_profile_id(&store, &name),
        };
        // Omitted values keep the existing profile's values. `--lighting off`
        // alone must only flip the switch, not wipe the stored colours with
        // black defaults.
        let settings = Settings::Sensei310(SenseiSettings {
            logo: options
                .logo
                .or(existing_settings.as_ref().map(|s| s.logo))
                .unwrap_or(Rgb::BLACK),
            wheel: options
                .wheel
                .or(existing_settings.as_ref().map(|s| s.wheel))
                .unwrap_or(Rgb::BLACK),
            dpi_preset_1: options
                .dpi1
                .or(existing_settings.as_ref().map(|s| s.dpi_preset_1))
                .unwrap_or(800),
            dpi_preset_2: options
                .dpi2
                .or(existing_settings.as_ref().map(|s| s.dpi_preset_2))
                .unwrap_or(1600),
            dpi_preset_3: existing_settings.as_ref().and_then(|s| s.dpi_preset_3),
            dpi_preset_4: existing_settings.as_ref().and_then(|s| s.dpi_preset_4),
            lighting_enabled,
        });
        let profile = Profile::new(id, name.clone(), settings);
        store.upsert(profile).map_err(|error| error.to_string())?;
        saved.push("sensei-310");
    }

    if let Some(color) = options.keyboard_color {
        let settings = Settings::K95Platinum(K95Settings {
            static_color: color,
        });
        let profile = Profile::new("default-k95-platinum", name.clone(), settings);
        store.upsert(profile).map_err(|error| error.to_string())?;
        saved.push("k95-platinum");
    }

    if saved.is_empty() {
        return Err("nothing to save: pass --logo/--wheel/--dpi1/--dpi2 and/or --keyboard".into());
    }

    let json = store.to_json().map_err(|error| error.to_string())?;
    write_atomic(&path, json.as_bytes())
        .map_err(|error| format!("writing {}: {error}", path.display()))?;
    println!(
        "Saved profile \"{name}\" for {} at {}",
        saved.join(", "),
        path.display()
    );
    Ok(())
}

/// `profile-list`: print the profiles the window will load.
pub fn profile_list() -> Result<(), String> {
    use peripheral_core::profile::ProfileStore;
    use peripheral_host::store::{config_root, load_json_opt};

    let path = config_root().join("profiles.json");
    match load_json_opt::<ProfileStore>(&path) {
        Ok(Some(store)) => {
            if store.profiles.is_empty() {
                println!("No saved profiles at {}", path.display());
            }
            for profile in &store.profiles {
                println!("{} [{}] {:?}", profile.name, profile.id, profile.settings);
            }
        }
        Ok(None) => println!("No saved profiles at {}", path.display()),
        Err(error) => return Err(format!("reading {}: {error}", path.display())),
    }
    Ok(())
}

fn read_sensei_settings(
    transport: &mut HidapiTransport,
) -> Result<sensei::SettingsReadback, String> {
    use peripheral_core::transport::ReportKind;
    transport
        .write(&sensei::encode_settings_query())
        .map_err(|error| format!("writing settings query: {error}"))?;
    let mut buffer = [0u8; 64];
    let count = transport
        .read(ReportKind::Input, &mut buffer, Duration::from_millis(300))
        .map_err(|error| format!("reading settings reply: {error}"))?;
    sensei::SettingsReadback::parse(&buffer[..count])
        .ok_or_else(|| format!("unexpected settings reply: {}", to_hex(&buffer[..count])))
}

/// Set the DPI of the *currently active* preset and verify it by readback.
/// The active preset is selected by the mouse's hardware button; `0x92`
/// reports which one it is, so the correct preset can be written without
/// guessing.
pub fn sensei_dpi_set(dpi: u16, save: bool, dry_run: bool, confirmed: bool) -> Result<(), String> {
    let value = sensei::dpi_to_value(dpi).map_err(|error| error.to_string())?;
    let _ = value;
    if dry_run {
        println!("dry run: would set the active preset to {dpi} DPI and verify with 0x92");
        return Ok(());
    }
    if !confirmed {
        return Err("refusing without --yes: this writes the active DPI preset".into());
    }
    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::Sensei310)
        .ok_or("SteelSeries Sensei 310 is not attached")?;
    let mut transport = open_control(row)?;

    let before = read_sensei_settings(&mut transport)?;
    let preset = match before.active_preset {
        0 => sensei::DpiPreset::One,
        1 => sensei::DpiPreset::Two,
        other => return Err(format!("device reports unknown active preset {other}")),
    };
    println!(
        "before: active preset {} ({} DPI), preset 1 {} DPI, preset 2 {} DPI",
        before.active_preset + 1,
        before.dpi_presets[usize::from(before.active_preset)],
        before.dpi_presets[0],
        before.dpi_presets[1]
    );
    let report = sensei::encode_dpi_preset(preset, dpi).map_err(|error| error.to_string())?;
    transport
        .write(&report)
        .map_err(|error| format!("writing DPI: {error}"))?;
    std::thread::sleep(Duration::from_millis(60));

    let after = read_sensei_settings(&mut transport)?;
    let active = usize::from(after.active_preset);
    println!(
        "after:  active preset {} ({} DPI), preset 1 {} DPI, preset 2 {} DPI",
        after.active_preset + 1,
        after.dpi_presets[active],
        after.dpi_presets[0],
        after.dpi_presets[1]
    );
    if after.active_preset != before.active_preset {
        return Err("the active preset changed unexpectedly".into());
    }
    if after.dpi_presets[active] != dpi {
        return Err(format!(
            "readback mismatch: device reports {} DPI, requested {dpi}",
            after.dpi_presets[active]
        ));
    }
    if save {
        println!("WARNING: --save writes the staged state to flash.");
        transport
            .write(&sensei::encode_save())
            .map_err(|error| format!("saving: {error}"))?;
    }
    println!(
        "verified: the active preset now reads {dpi} DPI on the device.{}",
        if save {
            " Saved to flash."
        } else {
            " Nothing was saved; a replug restores the stored value."
        }
    );
    Ok(())
}

/// Read-only `0x92` settings readback: active DPI preset and stored values.
pub fn sensei_settings(json: bool) -> Result<(), String> {
    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::Sensei310)
        .ok_or("SteelSeries Sensei 310 is not attached")?;
    let mut transport = open_control(row)?;
    let query = sensei::encode_settings_query();
    transport
        .write(&query)
        .map_err(|error| format!("writing settings query: {error}"))?;
    let mut buffer = [0u8; 64];
    let count = transport
        .read(
            peripheral_core::transport::ReportKind::Input,
            &mut buffer,
            Duration::from_millis(300),
        )
        .map_err(|error| format!("reading settings reply: {error}"))?;
    let raw = &buffer[..count];
    let parsed = sensei::SettingsReadback::parse(raw);
    if json {
        let payload = serde_json::json!({
            "schema": 1,
            "kind": "sensei-settings",
            "raw_hex": to_hex(raw),
            "active_preset": parsed.as_ref().map(|s| s.active_preset + 1),
            "dpi_presets": parsed.as_ref().map(|s| s.dpi_presets),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
        );
    } else {
        println!("raw ({} B): {}", raw.len(), to_hex(raw));
        match parsed {
            Some(settings) => {
                println!(
                    "active preset: {}  preset 1: {} DPI  preset 2: {} DPI",
                    settings.active_preset + 1,
                    settings.dpi_presets[0],
                    settings.dpi_presets[1]
                );
            }
            None => println!("reply did not parse as a 0x92 settings readback"),
        }
    }
    Ok(())
}

/// Read-only diagnostic: print HID input reports from the K95 vendor
/// collection while the owner presses keys. Used to identify what the six
/// firmware G-keys actually emit.
pub fn k95_gkey_scan(seconds: u64, software: bool) -> Result<(), String> {
    use peripheral_core::transport::ReportKind;
    let inventory = load_inventory()?;
    let row = inventory
        .device(Model::K95Platinum)
        .ok_or("Corsair K95 RGB Platinum is not attached")?;
    let collection = row
        .collections_for(peripheral_core::ids::CollectionRole::Keyboard)
        .next()
        .ok_or("the K95 keyboard collection is missing")?;
    let mut transport = HidapiTransport::open(&collection.raw.path)
        .map_err(|error| format!("opening the keyboard collection: {error}"))?;
    let mut control = if software {
        let mut control = open_control(row)?;
        for report in peripheral_core::k95::encode_enter_software_input() {
            control
                .write(&report)
                .map_err(|error| format!("entering software mode: {error}"))?;
            std::thread::sleep(peripheral_core::k95::COMMAND_GAP);
        }
        std::thread::sleep(peripheral_core::k95::MODE_GAP);
        println!("K95 software input mode enabled (G1-G6 bits 120-125).");
        Some(control)
    } else {
        None
    };
    println!(
        "Listening to the K95 keyboard collection for {seconds}s. Press A once, then G1..G6 one at \
         a time; reports are printed as hex."
    );
    let started = Instant::now();
    let mut seen = 0usize;
    while started.elapsed() < Duration::from_secs(seconds) {
        let mut buffer = [0u8; 64];
        match transport.read(ReportKind::Input, &mut buffer, Duration::from_millis(100)) {
            Ok(count) if count > 0 => {
                seen += 1;
                if buffer[0] == 0x03 && count >= 20 {
                    let keys = &buffer[1..];
                    let g: Vec<String> = (0..6)
                        .filter(|index| {
                            let bit = 120 + index;
                            keys.get(bit / 8)
                                .is_some_and(|byte| byte & (1 << (bit % 8)) != 0)
                        })
                        .map(|index| format!("G{}", index + 1))
                        .collect();
                    println!(
                        "+{:5} ms 0x03 G=[{}] raw={}",
                        started.elapsed().as_millis(),
                        g.join(", "),
                        to_hex(&buffer[..count.min(24)])
                    );
                    continue;
                }
                let mods = buffer[0];
                // Some Corsair reports are 5 bytes (mods + four usages), others
                // are the 8-byte boot layout (mods + reserved + six usages).
                let key_start = if count >= 8 { 2 } else { 1 };
                let keys: Vec<String> = buffer
                    .iter()
                    .skip(key_start)
                    .take(6)
                    .filter(|usage| **usage != 0)
                    .map(|usage| format!("{usage:#04x}"))
                    .collect();
                println!(
                    "+{:5} ms report {:3}: {}  len={count} mods={mods:#04x} keys=[{}]",
                    started.elapsed().as_millis(),
                    seen,
                    to_hex(&buffer[..count]),
                    keys.join(", ")
                );
            }
            Ok(_) => {}
            Err(peripheral_core::TransportError::Timeout(_)) => {}
            Err(error) => return Err(format!("reading vendor reports: {error}")),
        }
    }
    if seen == 0 {
        println!("No input reports arrived.");
    }
    if let Some(mut control) = control.take() {
        for report in peripheral_core::k95::encode_leave_software_mode() {
            let _ = control.write(&report);
            std::thread::sleep(peripheral_core::k95::MODE_GAP);
        }
        println!("K95 hardware input mode restored.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{keymap_target, lighting_enabled_for, profile_save};
    use crate::Options;
    use peripheral_core::profile::{Profile, ProfileStore, SenseiSettings, Settings};
    use peripheral_core::{Model, Rgb};

    /// `keymap --device` is the only way to point a host mapping at a keyboard
    /// other than the K95, so its parsing is worth a test: it is also what
    /// refuses the internal keyboard, which hidutil could only match by product
    /// string.
    #[test]
    fn keymap_device_spec_parses_hex_and_refuses_unmatchable_devices() {
        let mut options = Options::default();
        assert_eq!(
            keymap_target(&options).unwrap(),
            peripheral_host::hostkeymap::K95_TARGET,
            "no --device means the K95, the documented default"
        );

        options.device = Some("046d:c52b".into());
        let target = keymap_target(&options).unwrap();
        assert_eq!((target.vendor_id, target.product_id), (0x046d, 0xc52b));

        options.device = Some("0x1038:0x1722".into());
        assert_eq!(keymap_target(&options).unwrap().vendor_id, 0x1038);

        options.device = Some("0000:0000".into());
        assert!(
            keymap_target(&options).is_err(),
            "a device with no vendor/product id can never be a hidutil target"
        );

        options.device = Some("nonsense".into());
        assert!(keymap_target(&options).is_err());

        options.device = Some("1b1c:1b2d".into());
        options.serial = Some("ABC123".into());
        assert_eq!(
            keymap_target(&options).unwrap().serial.as_deref(),
            Some("ABC123")
        );
    }

    /// `profile-save` must not re-enable a disabled profile when it upserts
    /// without an explicit `--lighting` flag, while an explicit flag always
    /// wins and a new profile defaults to enabled.
    #[test]
    fn profile_save_preserves_a_disabled_lighting_switch() {
        assert!(!lighting_enabled_for(Some(false), None));
        assert!(lighting_enabled_for(Some(true), None));
        assert!(!lighting_enabled_for(Some(true), Some(false)));
        assert!(lighting_enabled_for(Some(false), Some(true)));
        assert!(lighting_enabled_for(None, None));
        assert!(!lighting_enabled_for(None, Some(false)));
    }

    /// A different name must not steal the GUI's first-profile id. The save
    /// also preserves the existing profile's switch and DPI presets 3/4.
    #[test]
    fn profile_save_does_not_overwrite_a_differently_named_default_id_profile() {
        let dir =
            std::env::temp_dir().join(format!("periferal-cli-profile-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let gaming = Profile::new(
            "default-sensei-310",
            "Gaming",
            Settings::Sensei310(SenseiSettings {
                logo: Rgb::RED,
                wheel: Rgb::BLUE,
                dpi_preset_1: 1000,
                dpi_preset_2: 2000,
                dpi_preset_3: Some(2400),
                dpi_preset_4: Some(3200),
                lighting_enabled: false,
            }),
        );
        let mut store = ProfileStore::new();
        store.upsert(gaming).unwrap();
        std::fs::write(dir.join("profiles.json"), store.to_json().unwrap()).unwrap();

        // Save a different name. It must get its own id and leave "Gaming",
        // which owns the historical default id, untouched.
        unsafe { std::env::set_var("PERIFERAL_CONFIG_DIR", &dir) };
        let first = profile_save(&Options {
            name: Some("Daily".into()),
            lighting: Some(true),
            ..Options::default()
        });
        unsafe { std::env::remove_var("PERIFERAL_CONFIG_DIR") };
        first.expect("saving a new name must succeed");

        let saved =
            ProfileStore::from_json(&std::fs::read_to_string(dir.join("profiles.json")).unwrap())
                .unwrap();
        let gaming = saved
            .find_named(Model::Sensei310, "Gaming")
            .expect("the original differently-named profile must survive");
        assert_eq!(gaming.id, "default-sensei-310");
        let Settings::Sensei310(settings) = &gaming.settings else {
            panic!("the fixture is a Sensei profile");
        };
        assert_eq!((settings.logo, settings.wheel), (Rgb::RED, Rgb::BLUE));
        assert_eq!((settings.dpi_preset_1, settings.dpi_preset_2), (1000, 2000));
        assert_eq!(
            (settings.dpi_preset_3, settings.dpi_preset_4),
            (Some(2400), Some(3200))
        );
        assert!(!settings.lighting_enabled);
        let daily = saved
            .find_named(Model::Sensei310, "Daily")
            .expect("the new profile must exist");
        assert_ne!(
            daily.id, "default-sensei-310",
            "a new name must not overwrite the profile that owns the default id"
        );
        assert_eq!(saved.profiles.len(), 2);

        // Updating "Gaming" by name preserves its id, switch and DPI 3/4.
        unsafe { std::env::set_var("PERIFERAL_CONFIG_DIR", &dir) };
        let second = profile_save(&Options {
            name: Some("Gaming".into()),
            logo: Some(Rgb::GREEN),
            ..Options::default()
        });
        unsafe { std::env::remove_var("PERIFERAL_CONFIG_DIR") };
        second.expect("updating Gaming must succeed");

        let saved =
            ProfileStore::from_json(&std::fs::read_to_string(dir.join("profiles.json")).unwrap())
                .unwrap();
        let gaming = saved
            .find_named(Model::Sensei310, "Gaming")
            .expect("Gaming must still exist");
        assert_eq!(gaming.id, "default-sensei-310");
        let Settings::Sensei310(settings) = &gaming.settings else {
            panic!("the fixture is a Sensei profile");
        };
        assert_eq!(settings.logo, Rgb::GREEN);
        assert_eq!(settings.wheel, Rgb::BLUE);
        assert_eq!(
            (settings.dpi_preset_3, settings.dpi_preset_4),
            (Some(2400), Some(3200))
        );
        assert!(!settings.lighting_enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
