//! The fork's own ledger sequence and close time.
//!
//! A fork starts at the ledger it was forked from and then closes ledgers of its own. By default
//! a ledger closes only when the fork is told to (an accepted transaction, an explicit advance),
//! so a test sees the same ledgers on every run. With a block time, ledgers also close as time
//! passes, for dapps that wait for ledgers to go by. The clock never goes backwards.

use std::cell::Cell;
use std::time::{Duration, Instant};

use crate::ForkPoint;

/// A ledger as the clock reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ledger {
    pub sequence: u32,
    /// Close time, unix seconds.
    pub timestamp: u64,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ClockError {
    #[error("the block time must be longer than zero")]
    ZeroBlockTime,
    #[error("advancing the clock that far overflows the ledger sequence or the timestamp")]
    Overflow,
}

pub struct LedgerClock {
    sequence: Cell<u32>,
    /// Milliseconds, so that block times under a second still move the timestamp.
    time_ms: Cell<u64>,
    /// How far one closed ledger moves the timestamp, as on the network forked from.
    ledger_close: Duration,
    auto: Option<Auto>,
}

struct Auto {
    block_time: Duration,
    /// When the next ledger closes.
    due: Cell<Instant>,
}

impl LedgerClock {
    /// A clock at `start` whose ledgers each take `ledger_close`. With a `block_time`, one more
    /// ledger closes every `block_time` of wall-clock time.
    pub fn new(
        start: ForkPoint,
        ledger_close: Duration,
        block_time: Option<Duration>,
    ) -> Result<Self, ClockError> {
        let auto = match block_time {
            Some(block_time) if block_time.is_zero() => return Err(ClockError::ZeroBlockTime),
            Some(block_time) => Some(Auto {
                block_time,
                due: Cell::new(Instant::now() + block_time),
            }),
            None => None,
        };
        Ok(Self {
            sequence: Cell::new(start.sequence),
            time_ms: Cell::new(start.close_time.saturating_mul(1000)),
            ledger_close,
            auto,
        })
    }

    /// The current ledger, after closing any that came due.
    pub fn now(&self) -> Ledger {
        self.catch_up(Instant::now());
        Ledger {
            sequence: self.sequence.get(),
            timestamp: self.time_ms.get() / 1000,
        }
    }

    /// Closes one ledger, as accepting a transaction does.
    pub fn close_ledger(&self) -> Result<Ledger, ClockError> {
        self.catch_up(Instant::now());
        self.step(1, self.ledger_close)?;
        Ok(self.now())
    }

    /// Moves the clock forward by `ledgers` ledgers and `seconds` seconds.
    pub fn advance(&self, ledgers: u32, seconds: u64) -> Result<Ledger, ClockError> {
        self.catch_up(Instant::now());
        let millis = seconds.checked_mul(1000).ok_or(ClockError::Overflow)?;
        self.step(ledgers, Duration::from_millis(millis))?;
        Ok(self.now())
    }

    /// In auto mode, closes one ledger for every block time that has passed by `now`.
    fn catch_up(&self, now: Instant) {
        let Some(auto) = &self.auto else {
            return;
        };
        let due = auto.due.get();
        if now < due {
            return;
        }
        let late = (now - due).as_nanos() / auto.block_time.as_nanos();
        let ledgers = u32::try_from(late + 1).unwrap_or(u32::MAX);
        // At the limits the clock stops rather than wrapping around or panicking.
        let Some(time) = auto.block_time.checked_mul(ledgers) else {
            return;
        };
        if self.step(ledgers, time).is_ok() {
            if let Some(next) = due.checked_add(time) {
                auto.due.set(next);
            }
        }
    }

    /// `ledgers` ledgers that together take `time`.
    fn step(&self, ledgers: u32, time: Duration) -> Result<(), ClockError> {
        let sequence = self.sequence.get().checked_add(ledgers);
        let time_ms = u64::try_from(time.as_millis())
            .ok()
            .and_then(|millis| self.time_ms.get().checked_add(millis));
        let (Some(sequence), Some(time_ms)) = (sequence, time_ms) else {
            return Err(ClockError::Overflow);
        };
        self.sequence.set(sequence);
        self.time_ms.set(time_ms);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::thread::sleep;

    use super::*;

    const START: ForkPoint = ForkPoint {
        sequence: 1000,
        close_time: 1_700_000_000,
    };
    const FIVE_SECONDS: Duration = Duration::from_secs(5);

    fn manual() -> LedgerClock {
        LedgerClock::new(START, FIVE_SECONDS, None).unwrap()
    }

    #[test]
    fn starts_at_the_forked_ledger() {
        assert_eq!(
            manual().now(),
            Ledger {
                sequence: 1000,
                timestamp: 1_700_000_000
            }
        );
    }

    #[test]
    fn in_manual_mode_nothing_moves_while_idle() {
        let clock = manual();
        let before = clock.now();
        sleep(Duration::from_secs(1));
        assert_eq!(clock.now(), before);
    }

    #[test]
    fn closing_a_ledger_takes_the_network_close_time() {
        let clock = manual();
        assert_eq!(
            clock.close_ledger(),
            Ok(Ledger {
                sequence: 1001,
                timestamp: 1_700_000_005
            })
        );
        assert_eq!(clock.close_ledger().unwrap().sequence, 1002);
    }

    #[test]
    fn advance_moves_ledgers_and_seconds_independently() {
        let clock = manual();
        assert_eq!(
            clock.advance(10, 3600),
            Ok(Ledger {
                sequence: 1010,
                timestamp: 1_700_003_600
            })
        );
        assert_eq!(clock.advance(0, 0), Ok(clock.now()));
    }

    #[test]
    fn an_advance_that_overflows_changes_nothing() {
        let clock = manual();
        assert_eq!(clock.advance(u32::MAX, 0), Err(ClockError::Overflow));
        assert_eq!(clock.advance(1, u64::MAX), Err(ClockError::Overflow));
        assert_eq!(clock.now(), manual().now());
    }

    #[test]
    fn in_auto_mode_ledgers_close_as_time_passes() {
        let block_time = Duration::from_millis(100);
        let clock = LedgerClock::new(START, FIVE_SECONDS, Some(block_time)).unwrap();

        sleep(Duration::from_millis(350));
        let now = clock.now();

        assert!(now.sequence >= 1003, "{now:?}");
        // Each of those ledgers took one block time, not the network's close time.
        let ledgers = u64::from(now.sequence - 1000);
        assert_eq!(now.timestamp, 1_700_000_000 + ledgers / 10);
    }

    #[test]
    fn a_zero_block_time_is_refused() {
        assert_eq!(
            LedgerClock::new(START, FIVE_SECONDS, Some(Duration::ZERO)).err(),
            Some(ClockError::ZeroBlockTime)
        );
    }
}
