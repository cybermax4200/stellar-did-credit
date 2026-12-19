//! Pure scoring function matching `contracts/credit-oracle/src/lib.rs::compute_score_pure`.
//!
//! This is the canonical reference implementation used to build test vectors for the
//! circuit. It must stay in lock-step with the on-chain contract.

pub const MIN_SCORE: u32 = 300;
pub const MAX_SCORE: u32 = 850;

/// Pure scoring function that computes a credit score from input parameters.
///
/// Mirrors `compute_score_pure` in the credit-oracle contract exactly,
/// including the `decay_floor_score` floor (issue #1357): when the subject
/// has repayment history (`total_count > 0`), the score never drops below
/// `min(decay_floor_score, MAX_SCORE)`. Saturating arithmetic throughout, so
/// malformed inputs can never panic.
#[allow(clippy::too_many_arguments)]
pub fn compute_score_pure(
    vc_points: u32,
    volume_30d: i128,
    avg_counterparties: u32,
    on_time_count: u32,
    total_count: u32,
    total_repaid: i128,
    vc_weight: u32,
    tx_weight: u32,
    repayment_weight: u32,
    decay_floor_score: u32,
) -> u32 {
    let vc_score = vc_points.min(100) as u128;
    let volume_score = ((volume_30d / 100_000_000i128).max(0) as u128).min(80);
    let counterparty_bonus = avg_counterparties.saturating_div(5).min(20) as u128;
    let tx_score = volume_score.saturating_add(counterparty_bonus).min(100);
    let repayment_rate_score = (on_time_count as u128)
        .saturating_mul(10_000)
        .checked_div(total_count as u128)
        .map(|r| r.saturating_div(100))
        .unwrap_or(0);
    let repayment_volume_score = ((total_repaid / 100_000_000i128).max(0) as u128).min(100);
    let repay_score = repayment_rate_score
        .saturating_add(repayment_volume_score)
        .saturating_div(2);
    let composite = vc_score
        .saturating_mul(vc_weight as u128)
        .saturating_add(tx_score.saturating_mul(tx_weight as u128))
        .saturating_add(repay_score.saturating_mul(repayment_weight as u128))
        .saturating_div(100);
    let score =
        (MIN_SCORE as u128).saturating_add(composite.saturating_mul(550).saturating_div(100));
    let mut score = score.min(MAX_SCORE as u128).max(MIN_SCORE as u128) as u32;
    if total_count > 0 {
        score = score.max(decay_floor_score.min(MAX_SCORE));
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_score_is_300() {
        assert_eq!(
            compute_score_pure(0, 0, 0, 0, 0, 0, 60, 0, 40, MIN_SCORE),
            300
        );
    }

    #[test]
    fn exceptional_score_equals_850() {
        assert_eq!(
            compute_score_pure(
                100,
                i128::MAX,
                100,
                100,
                100,
                i128::MAX,
                40,
                30,
                30,
                MIN_SCORE
            ),
            850
        );
    }

    #[test]
    fn score_bounded_300_850() {
        // All-zero inputs -> 300
        assert_eq!(
            compute_score_pure(0, 0, 0, 0, 0, 0, 60, 0, 40, MIN_SCORE),
            300
        );
        // Max inputs -> 850
        assert_eq!(
            compute_score_pure(
                100,
                i128::MAX,
                100,
                100,
                100,
                i128::MAX,
                40,
                30,
                30,
                MIN_SCORE
            ),
            850
        );
    }

    #[test]
    fn counterparty_bonus_adds_points() {
        // avg_counterparties = 10 -> bonus = 2
        let with = compute_score_pure(0, 0, 10, 0, 0, 0, 60, 0, 40, MIN_SCORE);
        let without = compute_score_pure(0, 0, 0, 0, 0, 0, 60, 0, 40, MIN_SCORE);
        assert!(with >= without);
    }

    #[test]
    fn repayment_rate_calculated_correctly() {
        // on_time=50, total=100 -> rate=50 -> rate_score=50
        let score = compute_score_pure(0, 0, 0, 50, 100, 0, 60, 0, 40, MIN_SCORE);
        assert!(score > 300);
    }

    /// Issue #1357: the decay floor applies only with repayment history and
    /// is capped at MAX_SCORE, matching the credit-oracle semantics.
    #[test]
    fn decay_floor_applies_only_with_repayment_history() {
        let with_history = compute_score_pure(0, 0, 0, 0, 1, 0, 40, 30, 30, 600);
        let without_history = compute_score_pure(0, 0, 0, 0, 0, 0, 40, 30, 30, 600);
        assert_eq!(with_history, 600);
        assert_eq!(without_history, 300);
        // Floor above MAX_SCORE is capped.
        assert_eq!(
            compute_score_pure(0, 0, 0, 0, 1, 0, 40, 30, 30, u32::MAX),
            850
        );
        // Floor below the computed score does not lower it.
        assert_eq!(
            compute_score_pure(100, i128::MAX, 100, 100, 100, i128::MAX, 40, 30, 30, 600),
            850
        );
    }

    /// Issue #1357: cross-crate differential test. The circuit's reference
    /// implementation must produce identical outputs to the credit-oracle
    /// contract's `compute_score_pure` for all inputs, including extremes
    /// (negative/huge volumes, skewed weights, decay floors above the cap).
    mod differential {
        use super::compute_score_pure as zk_compute;
        use credit_oracle::compute_score_pure as oracle_compute;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn zk_matches_credit_oracle(
                vc_points in any::<u32>(),
                volume_30d in any::<i128>(),
                avg_counterparties in any::<u32>(),
                on_time_count in any::<u32>(),
                total_count in any::<u32>(),
                total_repaid in any::<i128>(),
                vc_weight in any::<u32>(),
                tx_weight in any::<u32>(),
                repayment_weight in any::<u32>(),
                decay_floor_score in any::<u32>(),
            ) {
                prop_assert_eq!(
                    zk_compute(
                        vc_points, volume_30d, avg_counterparties, on_time_count,
                        total_count, total_repaid, vc_weight, tx_weight,
                        repayment_weight, decay_floor_score,
                    ),
                    oracle_compute(
                        vc_points, volume_30d, avg_counterparties, on_time_count,
                        total_count, total_repaid, vc_weight, tx_weight,
                        repayment_weight, decay_floor_score,
                    ),
                );
            }

            /// Same differential check over the realistic input domain
            /// (weights summing to 100, on_time <= total, bounded volumes),
            /// where a divergence would actually change proven scores.
            #[test]
            fn zk_matches_credit_oracle_realistic(
                vc_points in 0u32..=200,
                volume_30d in -1_000_000_000i128..=100_000_000_000i128,
                avg_counterparties in 0u32..=500,
                total_count in 0u32..=10_000,
                on_time_frac in 0u32..=100,
                total_repaid in -1_000_000_000i128..=100_000_000_000i128,
                vc_weight in 0u32..=100,
                tx_weight in 0u32..=100,
                decay_floor_score in 0u32..=1_000,
            ) {
                let on_time_count = total_count * on_time_frac / 100;
                let repayment_weight = 100u32
                    .saturating_sub(vc_weight)
                    .saturating_sub(tx_weight);
                prop_assert_eq!(
                    zk_compute(
                        vc_points, volume_30d, avg_counterparties, on_time_count,
                        total_count, total_repaid, vc_weight, tx_weight,
                        repayment_weight, decay_floor_score,
                    ),
                    oracle_compute(
                        vc_points, volume_30d, avg_counterparties, on_time_count,
                        total_count, total_repaid, vc_weight, tx_weight,
                        repayment_weight, decay_floor_score,
                    ),
                );
            }
        }
    }
}
