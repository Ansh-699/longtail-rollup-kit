//! The decisions of a reporter, as pure functions lifted from the Equinox
//! market maker's `reporter.rs`. The move cap comes from
//! `rollup_kit::reference`, the same code the program runs, so the service
//! and the program cannot disagree about what a post may do.

use anyhow::{anyhow, bail, Result};
use rollup_kit::reference::{max_move_bps, Caps, Slot};

/// Kept under the program's move cap, so a post that lands a second late
/// still passes.
const MOVE_MARGIN_BPS: i128 = 5;

/// What a data source says a value is, and how far to trust it.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    /// In the source's own unit (dollars, an index level).
    #[serde(alias = "price")]
    pub value: Option<f64>,
    /// Half-width of the source's uncertainty, same unit.
    #[serde(default)]
    pub confidence: f64,
    /// When the data is from, unix seconds: the oldest input that went
    /// into the value, not the time of the request.
    pub as_of: Option<u64>,
    /// The source itself says the value should not be used.
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// `(value, confidence)` to post, or why not to post at all. A degraded
/// reading and one older than `max_age_s` are refused: old data is never
/// given a fresh publish time.
pub fn index_target(reading: &Reading, now_s: u64, max_age_s: u64) -> Result<(f64, f64)> {
    if reading.degraded {
        bail!("source degraded: {}", reading.reasons.join("; "));
    }
    let as_of = reading.as_of.ok_or_else(|| anyhow!("source has no asOf"))?;
    let age = now_s
        .checked_sub(as_of)
        .ok_or_else(|| anyhow!("source timestamp is in the future"))?;
    if age > max_age_s {
        bail!("source is {age} s old (limit {max_age_s} s)");
    }
    let value = reading
        .value
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| anyhow!("source has no value"))?;
    Ok((value, reading.confidence.max(0.0)))
}

/// Confidence (value atoms) the program accepts: at most nine tenths of its
/// cap, so rounding never tips a post over it.
pub fn chain_confidence(value: i64, confidence: u64, caps: &Caps) -> u64 {
    let limit =
        u128::from(value.unsigned_abs()) * u128::from(caps.max_confidence_bps) * 9 / 100_000;
    confidence.min(u64::try_from(limit).unwrap_or(u64::MAX))
}

/// A post landed once the on-chain slot carries its publish time (or a
/// later one of ours).
pub fn landed(pending_publish: Option<i64>, slot_publish: i64) -> bool {
    pending_publish.is_some_and(|publish| slot_publish >= publish)
}

/// Largest move (bps) to attempt after `elapsed_s` seconds: the program's
/// cap less a margin.
pub fn allowed_move_bps(elapsed_s: u64, caps: &Caps) -> i128 {
    (i128::from(max_move_bps(elapsed_s, caps)) - MOVE_MARGIN_BPS).max(0)
}

/// The next value to post: `target`, stepped no further from `previous`
/// than the program allows. A large move is walked in over several posts.
pub fn next_price(previous: i64, target: i64, elapsed_s: u64, caps: &Caps) -> i64 {
    if previous <= 0 {
        return target;
    }
    let band = i128::from(previous) * allowed_move_bps(elapsed_s, caps) / 10_000;
    i128::from(target).clamp(i128::from(previous) - band, i128::from(previous) + band) as i64
}

/// When a reporter posts.
#[derive(Clone, Copy, Debug)]
pub struct PostPolicy {
    /// Post when the on-chain value is this old, in seconds.
    pub when_age_s: u64,
    /// ...or when the target is further than this from it, in bps.
    pub when_moved_bps: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Post {
    pub value: i64,
    pub confidence: u64,
    pub publish_time: i64,
}

/// What to post now, if anything: when nothing was posted yet, the slot is
/// due, or the target moved away from it. `target` and `confidence` are in
/// value atoms.
pub fn decide(
    previous: &Slot,
    target: i64,
    confidence: u64,
    now_s: i64,
    policy: &PostPolicy,
    caps: &Caps,
) -> Option<Post> {
    let age = now_s.saturating_sub(previous.publish_time);
    let moved = previous.value > 0
        && (i128::from(target) - i128::from(previous.value)).abs() * 10_000
            > i128::from(previous.value) * i128::from(policy.when_moved_bps);
    if previous.value > 0 && age < policy.when_age_s as i64 && !moved {
        return None;
    }
    // A cluster clock trails wall time by a second or two and the program
    // refuses values from its future; it also needs a later time each post.
    let publish_time = (now_s - 1).max(previous.publish_time.saturating_add(1));
    let elapsed = publish_time.saturating_sub(previous.publish_time).max(0) as u64;
    let value = next_price(previous.value, target, elapsed, caps);
    Some(Post {
        value,
        confidence: chain_confidence(value, confidence, caps),
        publish_time,
    })
}

#[cfg(test)]
mod tests {
    use rollup_kit::reference::check_post;

    use super::*;

    const CAPS: Caps = Caps::DEFAULT;
    const POLICY: PostPolicy = PostPolicy {
        when_age_s: 4,
        when_moved_bps: 20,
    };

    fn reading(degraded: bool, as_of: Option<u64>) -> Reading {
        Reading {
            value: Some(139.7),
            confidence: 0.13,
            as_of,
            degraded,
            reasons: if degraded {
                vec!["quorum: 2 of 4 issuers".into()]
            } else {
                vec![]
            },
        }
    }

    #[test]
    fn a_reading_is_used_only_while_healthy_and_fresh() {
        let now = 1_796_240_000;
        assert_eq!(
            index_target(&reading(false, Some(now - 120)), now, 600).unwrap(),
            (139.7, 0.13)
        );
        // Degraded: stop, whatever the age.
        assert!(index_target(&reading(true, Some(now)), now, 600)
            .unwrap_err()
            .to_string()
            .contains("quorum"));
        // Older than the limit: stop; never re-stamp old data as fresh.
        assert!(index_target(&reading(false, Some(now - 601)), now, 600)
            .unwrap_err()
            .to_string()
            .contains("601 s old"));
        assert!(index_target(&reading(false, Some(now + 1)), now, 600).is_err());
        assert!(index_target(&reading(false, None), now, 600).is_err());
        assert!(index_target(
            &Reading {
                value: None,
                ..reading(false, Some(now))
            },
            now,
            600
        )
        .is_err());
        assert!(index_target(
            &Reading {
                value: Some(f64::NAN),
                ..reading(false, Some(now))
            },
            now,
            600
        )
        .is_err());
        assert!(index_target(
            &Reading {
                value: Some(-1.0),
                ..reading(false, Some(now))
            },
            now,
            600
        )
        .is_err());
    }

    #[test]
    fn a_reading_parses_from_the_index_service_json() {
        let parsed: Reading = serde_json::from_str(r#"{"price": 139.7, "confidence": 0.13, "spread": 0.2, "asOf": 1796239910, "degraded": false}"#).unwrap();
        assert_eq!(
            parsed,
            Reading {
                value: Some(139.7),
                confidence: 0.13,
                as_of: Some(1_796_239_910),
                degraded: false,
                reasons: vec![]
            }
        );
    }

    #[test]
    fn confidence_stays_under_the_program_limit() {
        // The program refuses confidence above 1% of the posted value.
        assert_eq!(chain_confidence(13_970_000, 13_000, &CAPS), 13_000);
        assert_eq!(chain_confidence(86_176_746, 14_400_000, &CAPS), 775_590);
        assert!(chain_confidence(86_176_746, u64::MAX, &CAPS) <= 86_176_746 / 100);
        assert_eq!(chain_confidence(0, 5, &CAPS), 0);
        let tight = Caps {
            max_confidence_bps: 10,
            ..CAPS
        };
        assert_eq!(chain_confidence(1_000_000, u64::MAX, &tight), 900);
    }

    #[test]
    fn a_post_lands_when_the_slot_carries_its_timestamp() {
        assert!(!landed(Some(1_000), 999));
        assert!(landed(Some(1_000), 1_000));
        assert!(landed(Some(1_000), 1_004)); // a later post of ours landed after it
        assert!(!landed(None, 1_004));
    }

    #[test]
    fn a_big_move_is_walked_in_within_the_program_bound() {
        // One second: 0.6% allowed (less the margin) is 0.55%.
        assert_eq!(next_price(100_000_000, 200_000_000, 1, &CAPS), 100_550_000);
        assert_eq!(next_price(100_000_000, 99_000_000, 1, &CAPS), 99_450_000);
        // Small moves pass through untouched; the first value is taken as is.
        assert_eq!(next_price(100_000_000, 100_100_000, 5, &CAPS), 100_100_000);
        assert_eq!(next_price(0, 137_974_000, 0, &CAPS), 137_974_000);
        // Never more than 10% at once.
        assert_eq!(
            next_price(100_000_000, 300_000_000, 3_600, &CAPS),
            109_950_000
        );
        // Caps tighter than the margin allow no move at all.
        let frozen = Caps {
            move_base_bps: 3,
            move_bps_per_second: 0,
            move_max_bps: 3,
            ..CAPS
        };
        assert_eq!(
            next_price(100_000_000, 200_000_000, 60, &frozen),
            100_000_000
        );
    }

    fn slot(value: i64, publish_time: i64) -> Slot {
        Slot {
            value,
            confidence: 0,
            publish_time,
            sequence: 1,
        }
    }

    #[test]
    fn nothing_is_posted_while_the_slot_is_fresh_and_close() {
        let now = 1_000;
        assert_eq!(
            decide(
                &slot(10_000_000, now - 3),
                10_010_000,
                0,
                now,
                &POLICY,
                &CAPS
            ),
            None
        );
        // Exactly 20 bps is not "more than".
        assert_eq!(
            decide(
                &slot(10_000_000, now - 1),
                10_020_000,
                0,
                now,
                &POLICY,
                &CAPS
            ),
            None
        );
    }

    #[test]
    fn a_due_slot_an_empty_slot_or_a_move_posts() {
        let now = 1_000;
        // Due: four seconds old.
        assert_eq!(
            decide(
                &slot(10_000_000, now - 4),
                10_010_000,
                500,
                now,
                &POLICY,
                &CAPS
            ),
            Some(Post {
                value: 10_010_000,
                confidence: 500,
                publish_time: now - 1
            })
        );
        // Never posted: the target goes in as is.
        assert_eq!(
            decide(&Slot::default(), 10_000_000, 0, now, &POLICY, &CAPS),
            Some(Post {
                value: 10_000_000,
                confidence: 0,
                publish_time: now - 1
            })
        );
        // Moved 21 bps after one second: posts, with a later publish time
        // than the slot's even though `now - 1` equals it.
        assert_eq!(
            decide(
                &slot(10_000_000, now - 1),
                10_021_000,
                0,
                now,
                &POLICY,
                &CAPS
            ),
            Some(Post {
                value: 10_021_000,
                confidence: 0,
                publish_time: now
            })
        );
    }

    #[test]
    fn whatever_is_decided_the_program_accepts() {
        // The same check the program runs, with the cluster clock one
        // second behind the service's.
        let now = 50_000;
        for (previous_value, age, target, confidence) in [
            (10_000_000, 4, 30_000_000, 0),         // a jump: walked in
            (10_000_000, 1, 5_000_000, 0),          // a crash one second later
            (10_000_000, 3_600, 90_000_000, 0),     // after a long silence
            (10_000_000, 4, 10_000_000, 9_999_999), // absurd confidence
            (1, 4, 1_000_000, 0),                   // a tiny value
        ] {
            let previous = slot(previous_value, now - age);
            let post = decide(&previous, target, confidence, now, &POLICY, &CAPS).expect("posts");
            assert_eq!(
                check_post(
                    &previous,
                    post.value,
                    post.confidence,
                    post.publish_time,
                    now - 1,
                    &CAPS
                ),
                Ok(()),
                "{previous:?} -> {post:?}"
            );
        }
    }
}
