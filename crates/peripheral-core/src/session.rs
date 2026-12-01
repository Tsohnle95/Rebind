//! One writer per device: a bounded command queue with attachment-generation
//! fencing, coalesced previews and strictly ordered Apply/Save steps.
//!
//! The session owns the transport (real or fake) and never lets two writers
//! interleave. Every queued command carries the attachment generation observed
//! when it was submitted; a command whose generation no longer matches is
//! dropped before it can touch the device. That is what makes a delayed
//! callback after an unplug harmless.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::transport::{Report, Transport, TransportError};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Cheap transient feedback (color picker drag); coalesced.
    Preview,
    /// A deliberate user apply.
    Apply,
    /// Persistent save; never coalesced and never retried automatically.
    Save,
}

#[derive(Clone, Debug)]
pub struct Command {
    pub purpose: Purpose,
    pub report: Report,
    pub label: &'static str,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepOutcome {
    pub label: &'static str,
    pub purpose: Purpose,
    pub result: Result<(), TransportError>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("command queue is full ({0} pending)")]
    QueueFull(usize),
    #[error("stale attachment generation: command has {queued}, device is at {current}")]
    StaleGeneration { queued: u64, current: u64 },
    #[error("a save is already queued; wait for it to complete")]
    SaveInFlight,
}

pub struct Session {
    transport: Box<dyn Transport>,
    generation: u64,
    capacity: usize,
    queue: VecDeque<Command>,
    preview: Option<Command>,
    min_gap: Duration,
    last_write: Option<Instant>,
    save_queued: bool,
}

impl Session {
    pub fn new(transport: Box<dyn Transport>, capacity: usize, min_gap: Duration) -> Self {
        Self {
            transport,
            generation: 1,
            capacity: capacity.max(1),
            queue: VecDeque::new(),
            preview: None,
            min_gap,
            last_write: None,
            save_queued: false,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Mark a new attachment (replug) or removal. Queued work and any pending
    /// preview belong to the old attachment and are discarded.
    pub fn begin_attachment(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.preview = None;
        self.save_queued = false;
        self.last_write = None;
        self.generation
    }

    pub fn pending(&self) -> usize {
        self.queue.len() + usize::from(self.preview.is_some())
    }

    pub fn queue(
        &mut self,
        generation: u64,
        purpose: Purpose,
        report: Report,
        label: &'static str,
    ) -> Result<(), SessionError> {
        if generation != self.generation {
            return Err(SessionError::StaleGeneration {
                queued: generation,
                current: self.generation,
            });
        }
        let command = Command {
            purpose,
            report,
            label,
            generation,
        };
        match purpose {
            Purpose::Preview => {
                // Only the newest preview matters; everything else waits.
                self.preview = Some(command);
                Ok(())
            }
            Purpose::Apply => {
                // An apply supersedes a transient preview.
                self.preview = None;
                if self.queue.len() >= self.capacity {
                    return Err(SessionError::QueueFull(self.capacity));
                }
                self.queue.push_back(command);
                Ok(())
            }
            Purpose::Save => {
                if self.save_queued {
                    return Err(SessionError::SaveInFlight);
                }
                self.preview = None;
                if self.queue.len() >= self.capacity {
                    return Err(SessionError::QueueFull(self.capacity));
                }
                self.save_queued = true;
                self.queue.push_back(command);
                Ok(())
            }
        }
    }

    /// Execute everything that is due at `now`, honouring the inter-write gap.
    /// Apply/Save keep FIFO order; a preview is written only when no deliberate
    /// command is waiting, so a drag can never overwrite an applied setting.
    pub fn run_pending(&mut self, now: Instant) -> Vec<StepOutcome> {
        let mut outcomes = Vec::new();
        while self.gap_elapsed(now) {
            let command = if let Some(command) = self.queue.pop_front() {
                if command.purpose == Purpose::Save {
                    // The save slot frees as soon as it is executed, not when
                    // the next one is queued.
                    self.save_queued = false;
                }
                command
            } else if let Some(preview) = self.preview.take() {
                preview
            } else {
                break;
            };

            if command.generation != self.generation {
                continue;
            }

            let result = self.transport.write(&command.report);
            let stop = matches!(&result, Err(TransportError::Disconnected));
            outcomes.push(StepOutcome {
                label: command.label,
                purpose: command.purpose,
                result,
            });
            self.last_write = Some(now);
            if stop {
                // Leave the rest queued; the attachment event will fence them.
                break;
            }
        }
        outcomes
    }

    pub fn last_write_at(&self) -> Option<Instant> {
        self.last_write
    }

    pub fn set_min_gap(&mut self, gap: Duration) {
        self.min_gap = gap;
    }

    fn gap_elapsed(&self, now: Instant) -> bool {
        match self.last_write {
            None => true,
            Some(last) => now.saturating_duration_since(last) >= self.min_gap,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::fake::FakeTransport;

    fn report(byte: u8) -> Report {
        Report::new(crate::transport::ReportKind::Output, 0, [byte])
    }

    fn new_session(gap_ms: u64, capacity: usize) -> Session {
        Session::new(
            Box::new(FakeTransport::new()),
            capacity,
            Duration::from_millis(gap_ms),
        )
    }

    #[test]
    fn apply_then_save_keeps_fifo_order() {
        let mut session = new_session(0, 8);
        let generation = session.generation();
        session
            .queue(generation, Purpose::Apply, report(0x01), "apply")
            .unwrap();
        session
            .queue(generation, Purpose::Save, report(0x02), "save")
            .unwrap();

        let outcomes = session.run_pending(Instant::now());
        assert_eq!(outcomes.len(), 2);
        assert_eq!(outcomes[0].purpose, Purpose::Apply);
        assert_eq!(outcomes[1].purpose, Purpose::Save);
        assert!(outcomes.iter().all(|outcome| outcome.result.is_ok()));
    }

    #[test]
    fn previews_coalesce_to_the_newest() {
        let mut session = new_session(0, 8);
        let generation = session.generation();
        for byte in [0x11, 0x22, 0x33] {
            session
                .queue(generation, Purpose::Preview, report(byte), "preview")
                .unwrap();
        }
        assert_eq!(session.pending(), 1);
        let outcomes = session.run_pending(Instant::now());
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].purpose, Purpose::Preview);
    }

    #[test]
    fn a_queued_apply_discards_a_pending_preview() {
        let mut session = new_session(0, 8);
        let generation = session.generation();
        session
            .queue(generation, Purpose::Preview, report(0x11), "preview")
            .unwrap();
        session
            .queue(generation, Purpose::Apply, report(0x22), "apply")
            .unwrap();
        assert_eq!(session.pending(), 1);
        let outcomes = session.run_pending(Instant::now());
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].purpose, Purpose::Apply);
    }

    #[test]
    fn preview_does_not_overtake_a_queued_apply() {
        let mut session = new_session(100, 8);
        let generation = session.generation();
        let start = Instant::now();
        session
            .queue(generation, Purpose::Apply, report(0x01), "apply")
            .unwrap();
        session
            .queue(generation, Purpose::Preview, report(0x02), "preview")
            .unwrap();

        let first = session.run_pending(start);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].purpose, Purpose::Apply);

        let second = session.run_pending(start + Duration::from_millis(100));
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].purpose, Purpose::Preview);
    }

    #[test]
    fn a_new_attachment_drops_stale_work() {
        let mut session = new_session(0, 8);
        let old_generation = session.generation();
        session
            .queue(old_generation, Purpose::Apply, report(0x01), "apply")
            .unwrap();
        session
            .queue(old_generation, Purpose::Preview, report(0x02), "preview")
            .unwrap();

        let new_generation = session.begin_attachment();
        assert_ne!(new_generation, old_generation);
        assert_eq!(session.pending(), 0);
        assert!(session.run_pending(Instant::now()).is_empty());

        // A command queued against the old attachment is rejected outright.
        assert!(matches!(
            session.queue(old_generation, Purpose::Apply, report(0x03), "apply"),
            Err(SessionError::StaleGeneration { .. })
        ));
    }

    #[test]
    fn inter_write_gap_is_enforced_without_wall_clock_sleeping() {
        let mut session = new_session(50, 8);
        let generation = session.generation();
        let start = Instant::now();
        session
            .queue(generation, Purpose::Apply, report(0x01), "first")
            .unwrap();
        session
            .queue(generation, Purpose::Apply, report(0x02), "second")
            .unwrap();

        assert_eq!(session.run_pending(start).len(), 1);
        assert!(
            session
                .run_pending(start + Duration::from_millis(10))
                .is_empty()
        );
        assert_eq!(
            session.run_pending(start + Duration::from_millis(50)).len(),
            1
        );
    }

    #[test]
    fn the_queue_is_bounded_and_save_cannot_be_duplicated() {
        let mut session = new_session(0, 2);
        let generation = session.generation();
        session
            .queue(generation, Purpose::Apply, report(0x01), "a")
            .unwrap();
        session
            .queue(generation, Purpose::Apply, report(0x02), "b")
            .unwrap();
        assert_eq!(
            session.queue(generation, Purpose::Apply, report(0x03), "c"),
            Err(SessionError::QueueFull(2))
        );

        let mut saves = new_session(0, 4);
        let generation = saves.generation();
        saves
            .queue(generation, Purpose::Save, report(0x01), "save")
            .unwrap();
        assert_eq!(
            saves.queue(generation, Purpose::Save, report(0x02), "save"),
            Err(SessionError::SaveInFlight)
        );
    }

    #[test]
    fn a_disconnect_stops_execution_and_is_reported() {
        let mut fake = FakeTransport::new();
        fake.disconnect();
        let mut session = Session::new(Box::new(fake), 8, Duration::ZERO);
        let generation = session.generation();
        session
            .queue(generation, Purpose::Apply, report(0x01), "a")
            .unwrap();
        session
            .queue(generation, Purpose::Apply, report(0x02), "b")
            .unwrap();

        let outcomes = session.run_pending(Instant::now());
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].result, Err(TransportError::Disconnected));
    }
}
