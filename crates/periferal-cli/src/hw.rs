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
/// the documented exit sequence before closing.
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
    println!("Sent the exit sequence (07 04 01 twice). Onboard lighting should be back.");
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
        "Sent the exit sequence twice. The keyboard should be back in hardware lighting mode."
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
