//! A reporter-posted reference value (a price, a level, a cap), lifted from
//! Equinox v2 `oracle.rs`. A program embeds [`Slot`]s in its own board
//! account and calls [`Slot::post`] from its reporter instruction.
//!
//! Reference values derived from an outside data source belong in
//! ephemeral rollup accounts, which are overwritten each tick and can never
//! be committed to mainnet.

use crate::Error;

/// One posted value. 32 bytes, 8-byte aligned, valid for every bit pattern.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Slot {
    /// In whatever unit the program chose; always positive once posted.
    pub value: i64,
    /// Half-width of the source's uncertainty, in the same unit.
    pub confidence: u64,
    /// When the source observed the value (unix seconds).
    pub publish_time: i64,
    /// Number of posts so far.
    pub sequence: u64,
}

const _: () = assert!(core::mem::size_of::<Slot>() == 32);

/// What a post may do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Caps {
    /// Confidence above this share of the value is refused.
    pub max_confidence_bps: u64,
    /// A publish time may be at most this far ahead of the clock.
    pub max_future_seconds: i64,
    /// Largest move between two posts: `move_base_bps` plus
    /// `move_bps_per_second` for each second since the previous publish
    /// time, never above `move_max_bps`.
    pub move_base_bps: u64,
    pub move_bps_per_second: u64,
    pub move_max_bps: u64,
}

impl Caps {
    /// The caps Equinox v2 runs with: confidence up to 1%, 2 s of clock
    /// skew, 0.5% plus 0.1% per second, at most 10% in one post.
    pub const DEFAULT: Self = Self {
        max_confidence_bps: 100,
        max_future_seconds: 2,
        move_base_bps: 50,
        move_bps_per_second: 10,
        move_max_bps: 1_000,
    };
}

/// Largest move between two posts `elapsed_seconds` apart, in bps.
pub fn max_move_bps(elapsed_seconds: u64, caps: &Caps) -> u64 {
    elapsed_seconds
        .saturating_mul(caps.move_bps_per_second)
        .saturating_add(caps.move_base_bps)
        .min(caps.move_max_bps)
}

/// Validates a post against the previous one; `Ok` means it may be written.
pub fn check_post(
    previous: &Slot,
    value: i64,
    confidence: u64,
    publish_time: i64,
    now: i64,
    caps: &Caps,
) -> Result<(), Error> {
    if value <= 0 {
        return Err(Error::InvalidValue);
    }
    if u128::from(confidence) * 10_000 > value as u128 * u128::from(caps.max_confidence_bps) {
        return Err(Error::ConfidenceTooWide);
    }
    if publish_time > now.saturating_add(caps.max_future_seconds)
        || publish_time <= previous.publish_time
    {
        return Err(Error::StalePost);
    }
    if previous.value > 0 {
        let elapsed = publish_time.saturating_sub(previous.publish_time) as u64;
        let limit = max_move_bps(elapsed, caps);
        let moved = (i128::from(value) - i128::from(previous.value)).unsigned_abs() * 10_000;
        if moved > u128::from(limit) * previous.value as u128 {
            return Err(Error::MoveTooLarge);
        }
    }
    Ok(())
}

impl Slot {
    /// Checks the post and writes it, raising `sequence`.
    pub fn post(
        &mut self,
        value: i64,
        confidence: u64,
        publish_time: i64,
        now: i64,
        caps: &Caps,
    ) -> Result<(), Error> {
        check_post(self, value, confidence, publish_time, now, caps)?;
        self.value = value;
        self.confidence = confidence;
        self.publish_time = publish_time;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(Error::ArithmeticOverflow)?;
        Ok(())
    }

    /// Posted, and published at most `max_age` seconds before `now`.
    pub fn is_fresh(&self, now: i64, max_age: i64) -> bool {
        self.value > 0 && now.saturating_sub(self.publish_time) <= max_age
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: Caps = Caps::DEFAULT;

    fn slot(value: i64, publish_time: i64) -> Slot {
        Slot {
            value,
            confidence: 0,
            publish_time,
            sequence: 1,
        }
    }

    #[test]
    fn move_cap_grows_with_elapsed_time() {
        let previous = slot(10_000, 100);
        // One second allows 0.6%.
        assert_eq!(check_post(&previous, 10_060, 0, 101, 101, &CAPS), Ok(()));
        assert_eq!(
            check_post(&previous, 10_061, 0, 101, 101, &CAPS),
            Err(Error::MoveTooLarge)
        );
        assert_eq!(check_post(&previous, 9_940, 0, 101, 101, &CAPS), Ok(()));
        assert_eq!(
            check_post(&previous, 9_939, 0, 101, 101, &CAPS),
            Err(Error::MoveTooLarge)
        );
        // Never more than 10%.
        assert_eq!(
            check_post(&previous, 11_000, 0, 10_000, 10_000, &CAPS),
            Ok(())
        );
        assert_eq!(
            check_post(&previous, 11_001, 0, 10_000, 10_000, &CAPS),
            Err(Error::MoveTooLarge)
        );
    }

    #[test]
    fn confidence_time_and_sign_rules() {
        let previous = slot(0, 0);
        assert_eq!(check_post(&previous, 10_000, 100, 5, 5, &CAPS), Ok(()));
        assert_eq!(
            check_post(&previous, 10_000, 101, 5, 5, &CAPS),
            Err(Error::ConfidenceTooWide)
        );
        // Same rule as Equinox's `confidence > price / 100` when the value
        // is not a multiple of 100.
        assert_eq!(check_post(&previous, 10_099, 100, 5, 5, &CAPS), Ok(()));
        assert_eq!(
            check_post(&previous, 10_099, 101, 5, 5, &CAPS),
            Err(Error::ConfidenceTooWide)
        );
        // Two seconds ahead of the clock is the limit.
        assert_eq!(check_post(&previous, 10_000, 0, 7, 5, &CAPS), Ok(()));
        assert_eq!(
            check_post(&previous, 10_000, 0, 8, 5, &CAPS),
            Err(Error::StalePost)
        );
        assert_eq!(
            check_post(&slot(10_000, 5), 10_000, 0, 5, 5, &CAPS),
            Err(Error::StalePost)
        );
        assert_eq!(
            check_post(&previous, 0, 0, 5, 5, &CAPS),
            Err(Error::InvalidValue)
        );
        assert_eq!(
            check_post(&previous, -1, 0, 5, 5, &CAPS),
            Err(Error::InvalidValue)
        );
    }

    #[test]
    fn the_caps_are_arguments() {
        let tight = Caps {
            max_confidence_bps: 10,
            max_future_seconds: 0,
            move_base_bps: 0,
            move_bps_per_second: 1,
            move_max_bps: 5,
        };
        assert_eq!(max_move_bps(0, &tight), 0);
        assert_eq!(max_move_bps(3, &tight), 3);
        assert_eq!(max_move_bps(u64::MAX, &tight), 5);
        let previous = slot(100_000, 10);
        assert_eq!(check_post(&previous, 100_030, 0, 13, 13, &tight), Ok(()));
        assert_eq!(
            check_post(&previous, 100_031, 0, 13, 13, &tight),
            Err(Error::MoveTooLarge)
        );
        assert_eq!(
            check_post(&previous, 100_000, 101, 13, 13, &tight),
            Err(Error::ConfidenceTooWide)
        );
        assert_eq!(
            check_post(&previous, 100_000, 0, 14, 13, &tight),
            Err(Error::StalePost)
        );
    }

    #[test]
    fn post_writes_only_what_passed_and_counts() {
        let mut s = Slot::default();
        assert!(!s.is_fresh(0, i64::MAX), "nothing posted yet");
        s.post(10_000, 7, 100, 100, &CAPS).unwrap();
        assert_eq!(
            s,
            Slot {
                value: 10_000,
                confidence: 7,
                publish_time: 100,
                sequence: 1
            }
        );
        assert_eq!(s.post(20_000, 0, 101, 101, &CAPS), Err(Error::MoveTooLarge));
        assert_eq!(
            (s.value, s.sequence),
            (10_000, 1),
            "a refused post leaves the slot alone"
        );
        s.post(10_050, 0, 101, 101, &CAPS).unwrap();
        assert_eq!((s.value, s.sequence), (10_050, 2));
        assert!(s.is_fresh(111, 10));
        assert!(!s.is_fresh(112, 10));
    }
}
