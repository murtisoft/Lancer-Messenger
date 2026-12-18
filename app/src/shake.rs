//! Window shake for nudges: the (x, y) offset in pixels at a given time. Pure, so it can be tested;
//! `app_nudge.rs` moves the window (or, where windows cannot be moved, the content) with it from a timer
//! and restores the original position at the end.

use std::f32::consts::TAU;

/// Total shake time.
pub const DURATION_MS: u64 = 600;
/// Timer interval while shaking.
pub const STEP_MS: u64 = 30;
/// Largest offset (at the start; it decays linearly to nothing).
pub const MAX_OFFSET: i32 = 12;

/// SplitMix64 finalizer: a cheap, well-spread hash of the step number and the seed.
fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Offset from the original position `elapsed_ms` after the shake started: a random direction for every
/// step (`seed` picks the sequence), amplitude shrinking from `MAX_OFFSET` to 0, and exactly (0, 0)
/// once the shake is over.
pub fn offset(elapsed_ms: u64, seed: u64) -> (i32, i32) {
    if elapsed_ms >= DURATION_MS {
        return (0, 0);
    }
    let amplitude = MAX_OFFSET as f32 * (1.0 - elapsed_ms as f32 / DURATION_MS as f32);
    let angle = (mix(seed ^ (elapsed_ms / STEP_MS)) % 3600) as f32 / 3600.0 * TAU;
    ((amplitude * angle.cos()).round() as i32, (amplitude * angle.sin()).round() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(seed: u64) -> Vec<(i32, i32)> {
        (0..DURATION_MS).step_by(STEP_MS as usize).map(|ms| offset(ms, seed)).collect()
    }

    #[test]
    fn stays_within_the_maximum_and_ends_at_the_origin() {
        for seed in [0, 1, 42, u64::MAX] {
            assert!(all(seed).iter().all(|(x, y)| x.abs() <= MAX_OFFSET && y.abs() <= MAX_OFFSET));
            assert_eq!(offset(DURATION_MS, seed), (0, 0));
            assert_eq!(offset(10_000, seed), (0, 0));
        }
    }

    #[test]
    fn moves_in_both_axes_and_in_different_directions() {
        let v = all(7);
        assert!(v.iter().any(|(x, _)| *x != 0) && v.iter().any(|(_, y)| *y != 0));
        assert!(v.iter().any(|(x, _)| *x > 0) && v.iter().any(|(x, _)| *x < 0));
        assert!(v.iter().any(|(_, y)| *y > 0) && v.iter().any(|(_, y)| *y < 0));
        assert_ne!(all(7), all(8), "another seed shakes another way");
    }

    #[test]
    fn decays_towards_the_end() {
        let early = all(3).iter().take(5).map(|(x, y)| x.abs() + y.abs()).max().unwrap();
        let late = all(3).iter().rev().take(3).map(|(x, y)| x.abs() + y.abs()).max().unwrap();
        assert!(late < early);
    }
}
