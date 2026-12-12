//! Property-based tests for tier-threshold boundaries and public-input field
//! encoding in the score-range verifier.
//!
//! Run with: `cargo test -p score-range-verifier`

use crate::{
    address_to_field, is_valid_tier_level, public_inputs_to_fields, tier_public_inputs_to_fields,
    u32_to_field, u64_to_field, ScoreRangePublicInputs, ScoreTierPublicInputs, NO_TIER,
    NUM_PUBLIC_INPUTS, TIER_BRONZE, TIER_GOLD, TIER_SILVER, TIER_THRESHOLDS,
};
use proptest::prelude::*;
use soroban_sdk::{testutils::Address as _, Address, BytesN, Env};

// ---------------------------------------------------------------------------
// Tier threshold boundaries (scores are drawn from the protocol range 300..=850)
// ---------------------------------------------------------------------------

/// Tier for `score`, derived only from the published threshold constants.
fn tier_for(score: u32) -> u32 {
    if score >= TIER_THRESHOLDS[2] {
        TIER_GOLD
    } else if score >= TIER_THRESHOLDS[1] {
        TIER_SILVER
    } else if score >= TIER_THRESHOLDS[0] {
        TIER_BRONZE
    } else {
        NO_TIER
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    /// Tier classification over the whole score range is monotone and each
    /// threshold is exact: `threshold` is in the tier, `threshold - 1` is not.
    #[test]
    fn prop_tier_classification_boundaries(score in 300u32..=850u32) {
        let tier = tier_for(score);
        let next = tier_for(score.saturating_add(1).min(850));
        prop_assert!(next >= tier, "tier decreased from {} to {} at score {}", tier, next, score);
        prop_assert_eq!(is_valid_tier_level(tier), tier != NO_TIER);

        for (index, threshold) in TIER_THRESHOLDS.iter().enumerate() {
            prop_assert!(*threshold >= 300 && *threshold <= 850);
            if index > 0 {
                prop_assert!(TIER_THRESHOLDS[index - 1] < *threshold);
            }
            prop_assert_eq!(tier_for(*threshold), index as u32 + 1);
            if *threshold > 300 {
                prop_assert_eq!(tier_for(*threshold - 1), index as u32);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    /// Only the three defined tier levels are valid.
    #[test]
    fn prop_is_valid_tier_level(level in any::<u32>()) {
        prop_assert_eq!(
            is_valid_tier_level(level),
            level >= TIER_BRONZE && level <= TIER_GOLD
        );
    }
}

// ---------------------------------------------------------------------------
// Field encoding
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    /// `u32` values encode as 32 bytes, zero-padded on the left, big-endian.
    #[test]
    fn prop_u32_field_encoding(a in any::<u32>(), b in any::<u32>()) {
        let env = Env::default();
        let field_a = u32_to_field(&env, a).to_array();
        let field_b = u32_to_field(&env, b).to_array();

        prop_assert!(field_a[..28].iter().all(|byte| *byte == 0));
        prop_assert_eq!(&field_a[28..], &a.to_be_bytes());
        prop_assert_eq!(field_a == field_b, a == b);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    /// `u64` values encode as 32 bytes, zero-padded on the left, big-endian.
    #[test]
    fn prop_u64_field_encoding(a in any::<u64>(), b in any::<u64>()) {
        let env = Env::default();
        let field_a = u64_to_field(&env, a).to_array();
        let field_b = u64_to_field(&env, b).to_array();

        prop_assert!(field_a[..24].iter().all(|byte| *byte == 0));
        prop_assert_eq!(&field_a[24..], &a.to_be_bytes());
        prop_assert_eq!(field_a == field_b, a == b);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// The threshold public-input encoding is deterministic, has exactly
    /// `NUM_PUBLIC_INPUTS` slots and maps every field to its documented slot.
    #[test]
    fn prop_public_inputs_layout(
        threshold in any::<u32>(),
        snapshot_ledger in any::<u32>(),
        current_timestamp in any::<u64>(),
        max_validity_window in any::<u64>(),
        score_commitment in any::<[u8; 32]>(),
        domain_separator in any::<[u8; 32]>(),
    ) {
        let env = Env::default();
        let subject = Address::generate(&env);
        let credit_oracle_id = Address::generate(&env);
        let inputs = ScoreRangePublicInputs {
            threshold,
            subject: subject.clone(),
            credit_oracle_id: credit_oracle_id.clone(),
            score_commitment: BytesN::from_array(&env, &score_commitment),
            snapshot_ledger,
            domain_separator: BytesN::from_array(&env, &domain_separator),
            current_timestamp,
            max_validity_window,
        };

        let fields = public_inputs_to_fields(&env, &inputs);
        let again = public_inputs_to_fields(&env, &inputs);
        prop_assert_eq!(fields.len(), NUM_PUBLIC_INPUTS);
        for i in 0..NUM_PUBLIC_INPUTS {
            prop_assert_eq!(fields.get(i).unwrap(), again.get(i).unwrap());
        }

        prop_assert_eq!(fields.get(0).unwrap(), u32_to_field(&env, threshold));
        prop_assert_eq!(fields.get(1).unwrap(), address_to_field(&env, &subject));
        prop_assert_eq!(fields.get(2).unwrap(), address_to_field(&env, &credit_oracle_id));
        prop_assert_eq!(fields.get(3).unwrap(), inputs.score_commitment);
        prop_assert_eq!(fields.get(4).unwrap(), u32_to_field(&env, snapshot_ledger));
        prop_assert_eq!(fields.get(5).unwrap(), inputs.domain_separator);
        prop_assert_eq!(fields.get(6).unwrap(), u64_to_field(&env, current_timestamp));
        prop_assert_eq!(fields.get(7).unwrap(), u64_to_field(&env, max_validity_window));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// The tier-band encoding shares the threshold layout: identical in every
    /// slot except slot 0, which carries the tier level instead of the threshold.
    #[test]
    fn prop_tier_layout_matches_threshold_layout(
        tier_level in 1u32..=3u32,
        snapshot_ledger in any::<u32>(),
        current_timestamp in any::<u64>(),
        max_validity_window in any::<u64>(),
        score_commitment in any::<[u8; 32]>(),
        domain_separator in any::<[u8; 32]>(),
    ) {
        let env = Env::default();
        let subject = Address::generate(&env);
        let credit_oracle_id = Address::generate(&env);
        let commitment = BytesN::from_array(&env, &score_commitment);
        let separator = BytesN::from_array(&env, &domain_separator);

        let tier_inputs = ScoreTierPublicInputs {
            tier_level,
            subject: subject.clone(),
            credit_oracle_id: credit_oracle_id.clone(),
            score_commitment: commitment.clone(),
            snapshot_ledger,
            domain_separator: separator.clone(),
            current_timestamp,
            max_validity_window,
        };
        let threshold_inputs = ScoreRangePublicInputs {
            threshold: tier_level,
            subject,
            credit_oracle_id,
            score_commitment: commitment,
            snapshot_ledger,
            domain_separator: separator,
            current_timestamp,
            max_validity_window,
        };

        let tier_fields = tier_public_inputs_to_fields(&env, &tier_inputs);
        let threshold_fields = public_inputs_to_fields(&env, &threshold_inputs);
        prop_assert_eq!(tier_fields.len(), NUM_PUBLIC_INPUTS);
        for i in 0..NUM_PUBLIC_INPUTS {
            prop_assert_eq!(tier_fields.get(i).unwrap(), threshold_fields.get(i).unwrap());
        }
        prop_assert_eq!(tier_fields.get(0).unwrap(), u32_to_field(&env, tier_level));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Address encoding is deterministic for a given address.
    #[test]
    fn prop_address_field_encoding_deterministic(_seed in any::<u64>()) {
        let env = Env::default();
        let address = Address::generate(&env);
        prop_assert_eq!(
            address_to_field(&env, &address),
            address_to_field(&env, &address)
        );
    }
}
