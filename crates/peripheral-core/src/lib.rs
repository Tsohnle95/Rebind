//! Platform-independent peripheral logic.
//!
//! This crate holds the parts that must be identical on every OS: USB
//! identity and feature capabilities, the HID report-descriptor parser, the
//! byte-level device codecs, a transport abstraction with a scriptable fake,
//! and versioned portable profiles.
//!
//! It performs no OS calls, opens no devices and starts no window, so
//! `cargo test -p peripheral-core` runs without hardware, a window server or
//! elevated rights.

pub mod codec;
pub mod fake;
pub mod hid_report;
pub mod ids;
pub mod k95;
pub mod motion;
pub mod profile;
pub mod sensei;
pub mod session;
pub mod transport;
pub mod util;

pub use codec::{CodecError, Rgb, from_hex, to_hex};
pub use fake::FakeTransport;
pub use ids::{Capability, CollectionHint, CollectionRole, K95_PLATINUM, Model, SENSEI_310, UsbId};
pub use motion::{PassCounter, PassStats};
pub use session::{Command, Purpose, Session, SessionError, StepOutcome};
pub use transport::{Report, ReportKind, Transport, TransportError};
