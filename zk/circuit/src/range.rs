//! Range-proof helpers for the score circuit.
//!
//! These implement bit-decomposition range checks as R1CS constraints using
//! arkworks' `UInt32` / `UInt64` gadgets.

use ark_ff::PrimeField;
use ark_r1cs_std::fields::fp::FpVar;
use ark_r1cs_std::prelude::*;
use ark_r1cs_std::uint32::UInt32;
use ark_r1cs_std::uint64::UInt64;
use ark_relations::r1cs::{ConstraintSystemRef, SynthesisError};

/// Convert a little-endian bit vector into an `FpVar` field element.
///
/// The `Boolean`s are each converted into an `FpVar` (0 or 1) and combined as
/// `sum_i bit_i * 2^i`.
pub(crate) fn fp_from_bits<F: PrimeField>(bits: &[Boolean<F>]) -> FpVar<F> {
    let two = FpVar::<F>::constant(F::from(2u32));
    let mut acc = FpVar::<F>::constant(F::zero());
    let mut pow = FpVar::<F>::constant(F::one());
    for bit in bits {
        let term: FpVar<F> = FpVar::from(bit.clone());
        acc += term * pow.clone();
        pow *= two.clone();
    }
    acc
}

/// Convert a `UInt32` gadget into an `FpVar` field element.
pub(crate) fn uint32_to_fp<F: PrimeField>(value: &UInt32<F>) -> FpVar<F> {
    fp_from_bits(&value.to_bits_le())
}

/// Convert a `UInt64` gadget into an `FpVar` field element.
pub(crate) fn uint64_to_fp<F: PrimeField>(value: &UInt64<F>) -> FpVar<F> {
    fp_from_bits(&value.to_bits_le())
}

/// Convert a `Boolean` gadget into an `FpVar` field element (0 or 1).
pub(crate) fn boolean_to_fp<F: PrimeField>(value: &Boolean<F>) -> FpVar<F> {
    FpVar::from(value.clone())
}

/// Convert a little-endian bit vector into an `FpVar` field element.
/// Public wrapper used by the score circuit.
pub fn fp_from_bits_le<F: PrimeField>(bits: &[Boolean<F>]) -> FpVar<F> {
    fp_from_bits(bits)
}

/// The tracked value of `var` as a `u128`, if it is known at synthesis time
/// and fits. Used only to fill in witness assignments for auxiliary
/// variables; the constraints themselves never trust it (a wrong or missing
/// value simply makes the system unsatisfiable, it cannot make a false
/// statement satisfiable).
fn fp_value_as_u128<F: PrimeField>(var: &FpVar<F>) -> Option<u128> {
    let value = var.value().ok()?;
    let bigint = value.into_bigint();
    let limbs: &[u64] = bigint.as_ref();
    if limbs.iter().skip(2).any(|&limb| limb != 0) {
        return None;
    }
    Some(
        limbs.first().copied().unwrap_or(0) as u128
            | (limbs.get(1).copied().unwrap_or(0) as u128) << 64,
    )
}

fn uint32_witness<F: PrimeField>(
    cs: ConstraintSystemRef<F>,
    value: u32,
) -> Result<UInt32<F>, SynthesisError> {
    UInt32::new_witness(cs, || Ok(value))
}

/// Enforce that `value < bound` exactly for a 32-bit value (issue #1352).
///
/// A fresh `UInt32` slack witness is constrained by
/// `value + slack == bound - 1`. Both summands lie in `[0, 2^32)`, so their
/// sum cannot wrap the field and the equation holds iff
/// `value <= bound - 1` over the integers. This is exact, unlike masking a
/// field-element bit decomposition to the next power of two (which admitted
/// e.g. remainders in `[100, 128)` for a divisor of 100).
pub fn enforce_u32_less_than<F: PrimeField>(
    value: &UInt32<F>,
    bound: u32,
) -> Result<(), SynthesisError> {
    let cs = value.cs();
    if cs.is_none() {
        // Constant value: nothing to constrain, just check it.
        return match value.value() {
            Ok(v) if v < bound => Ok(()),
            _ => Err(SynthesisError::Unsatisfiable),
        };
    }
    let slack_value = bound
        .checked_sub(1)
        .and_then(|bound_minus_one| bound_minus_one.checked_sub(value.value().unwrap_or(0)))
        .unwrap_or(0);
    let slack = uint32_witness(cs, slack_value)?;
    // For bound == 0 the target is -1, which no pair of UInt32s sums to.
    let target = FpVar::<F>::constant(F::from(bound as u64) - F::one());
    (uint32_to_fp(value) + uint32_to_fp(&slack)).enforce_equal(&target)
}

/// Enforce that `value >= bound` exactly for a 32-bit value.
///
/// Mirror of [`enforce_u32_less_than`]: a `UInt32` slack witness with
/// `bound + slack == value` exists iff `value >= bound`.
pub fn enforce_u32_gte<F: PrimeField>(value: &UInt32<F>, bound: u32) -> Result<(), SynthesisError> {
    let cs = value.cs();
    if cs.is_none() {
        return match value.value() {
            Ok(v) if v >= bound => Ok(()),
            _ => Err(SynthesisError::Unsatisfiable),
        };
    }
    let slack_value = value
        .value()
        .ok()
        .and_then(|v| v.checked_sub(bound))
        .unwrap_or(0);
    let slack = uint32_witness(cs, slack_value)?;
    let bound_fp = FpVar::<F>::constant(F::from(bound as u64));
    (bound_fp + uint32_to_fp(&slack)).enforce_equal(&uint32_to_fp(value))
}

/// Enforce that a field element `value` (e.g. an integer-division remainder
/// computed as an `FpVar` difference) satisfies `0 <= value < bound`
/// exactly (issue #1352).
///
/// The remainder is bound to a fresh `UInt32` witness by equality, which
/// pins it to `[0, 2^32)` and rules out negative (field-wrapped) values,
/// and [`enforce_u32_less_than`] then applies the exact bound. A remainder
/// equal to the divisor, or any larger/negative value, is unsatisfiable.
pub fn enforce_fp_less_than<F: PrimeField>(
    cs: ConstraintSystemRef<F>,
    value: &FpVar<F>,
    bound: u32,
) -> Result<(), SynthesisError> {
    let witness_value = fp_value_as_u128(value)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let value_u32 = uint32_witness(cs, witness_value)?;
    uint32_to_fp(&value_u32).enforce_equal(value)?;
    enforce_u32_less_than(&value_u32, bound)
}

/// Enforce `out == min(a, cap)` where `out` is an existing witness variable
/// (issue #1351).
///
/// The previous encoding, `(out - a) * (out - cap) == 0` plus a bit mask on
/// `out`, only proved `out` equals one of the two operands; a prover could
/// pick `out == cap` even when `a == 0`. Here a boolean selector `b`
/// (`b == 1` iff `a <= cap`) ties the choice to the ordering:
///
/// * `b * (out - a) == 0`        — if `b == 1` then `out == a`;
/// * `(1 - b) * (out - cap) == 0` — if `b == 0` then `out == cap`;
/// * a `UInt32` witness `diff` with `diff == (cap - a) * (2b - 1)`, i.e.
///   `diff == cap - a` when `b == 1` and `diff == a - cap` when `b == 0`.
///   Since `diff` lies in `[0, 2^32)`, the `b == 1` branch is only
///   satisfiable when `cap - a >= 0` and the `b == 0` branch only when
///   `a - cap >= 0` (a negative difference is a field element near the
///   modulus, never a `UInt32`).
///
/// Together these force `out == min(a, cap)` for every field element `a`;
/// completeness holds for integer `a` in `[0, cap + 2^32)`, which covers
/// every call site (`a` is a `UInt32` or a sum of two capped scores).
pub fn enforce_min_u32<F: PrimeField>(
    cs: ConstraintSystemRef<F>,
    a: &FpVar<F>,
    cap: u32,
    out: &UInt32<F>,
) -> Result<(), SynthesisError> {
    let a_value = fp_value_as_u128(a);
    let selector_value = a_value.map(|a| a <= cap as u128).unwrap_or(true);
    let diff_value = a_value
        .and_then(|a| u32::try_from(a.abs_diff(cap as u128)).ok())
        .unwrap_or(if selector_value { cap } else { 0 });

    let selector = Boolean::new_witness(cs.clone(), || Ok(selector_value))?;
    let diff = uint32_witness(cs, diff_value)?;

    let b = boolean_to_fp(&selector);
    let one = FpVar::<F>::constant(F::one());
    let cap_fp = FpVar::<F>::constant(F::from(cap as u64));
    let out_fp = uint32_to_fp(out);

    // b * (out - a) == 0
    (b.clone() * (out_fp.clone() - a.clone())).enforce_equal(&FpVar::<F>::constant(F::zero()))?;
    // (1 - b) * (out - cap) == 0
    ((one.clone() - b.clone()) * (out_fp - cap_fp.clone()))
        .enforce_equal(&FpVar::<F>::constant(F::zero()))?;
    // diff == (cap - a) * (2b - 1): cap - a if b == 1, a - cap if b == 0.
    let two_b_minus_one = b.clone() + b - one;
    uint32_to_fp(&diff).enforce_equal(&((cap_fp - a.clone()) * two_b_minus_one))
}

/// Enforce that `value > bound` for a 32-bit value.
pub fn enforce_u32_gt<F: PrimeField>(value: &UInt32<F>, bound: u32) -> Result<(), SynthesisError> {
    // value > bound  <=>  value >= bound + 1
    enforce_u32_gte(value, bound.saturating_add(1))
}

/// Enforce that `value > bound` for a 32-bit value where `bound` is itself a
/// field-element gadget (e.g. a public input).
///
/// `value > bound` iff `value - bound - 1` is in `[0, 2^32)`.
pub fn enforce_u32_gt_fp<F: PrimeField>(
    value: &UInt32<F>,
    bound: &FpVar<F>,
) -> Result<(), SynthesisError> {
    let value_fp = uint32_to_fp(value);
    let diff = value_fp - bound - FpVar::<F>::constant(F::one());
    let diff_bits = diff.to_bits_le()?;
    for b in diff_bits.iter().skip(32) {
        b.enforce_equal(&Boolean::constant(false))?;
    }
    Ok(())
}

/// Enforce that `value < bound` for a 32-bit value where `bound` is a
/// field-element gadget (e.g. a value selected from public input).
///
/// `value < bound` iff `bound - value - 1` is in `[0, 2^32)`.
pub fn enforce_u32_lt_fp<F: PrimeField>(
    value: &UInt32<F>,
    bound: &FpVar<F>,
) -> Result<(), SynthesisError> {
    let value_fp = uint32_to_fp(value);
    let diff = bound - value_fp - FpVar::<F>::constant(F::one());
    let diff_bits = diff.to_bits_le()?;
    for b in diff_bits.iter().skip(32) {
        b.enforce_equal(&Boolean::constant(false))?;
    }
    Ok(())
}

/// Enforce that `value` is in `[0, 2^bits)` via bit decomposition.
pub fn enforce_u32_range<F: PrimeField>(
    value: &UInt32<F>,
    bits: usize,
) -> Result<(), SynthesisError> {
    let value_bits = value.to_bits_le();
    for b in value_bits.iter().skip(bits) {
        b.enforce_equal(&Boolean::constant(false))?;
    }
    Ok(())
}

/// Enforce that a 64-bit value is in `[0, 2^bits)`.
pub fn enforce_u64_range<F: PrimeField>(
    value: &UInt64<F>,
    bits: usize,
) -> Result<(), SynthesisError> {
    let value_bits = value.to_bits_le();
    for b in value_bits.iter().skip(bits) {
        b.enforce_equal(&Boolean::constant(false))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_bls12_381::Fr;
    use ark_relations::r1cs::{ConstraintSystem, SynthesisMode};

    #[test]
    fn test_enforce_u32_gt() -> Result<(), SynthesisError> {
        let cs = ConstraintSystem::<Fr>::new_ref();
        cs.set_mode(SynthesisMode::Prove {
            construct_matrices: true,
        });
        let value = UInt32::new_witness(cs.clone(), || Ok(650u32))?;
        enforce_u32_gt(&value, 600)?;
        assert!(cs.is_satisfied()?);
        Ok(())
    }

    #[test]
    fn test_enforce_u32_gt_fails() -> Result<(), SynthesisError> {
        let cs = ConstraintSystem::<Fr>::new_ref();
        cs.set_mode(SynthesisMode::Prove {
            construct_matrices: true,
        });
        let value = UInt32::new_witness(cs.clone(), || Ok(500u32))?;
        enforce_u32_gt(&value, 600)?;
        assert!(!cs.is_satisfied()?);
        Ok(())
    }

    fn satisfied_with(
        f: impl FnOnce(ConstraintSystemRef<Fr>) -> Result<(), SynthesisError>,
    ) -> bool {
        let cs = ConstraintSystem::<Fr>::new_ref();
        cs.set_mode(SynthesisMode::Prove {
            construct_matrices: true,
        });
        match f(cs.clone()) {
            Ok(()) => cs.is_satisfied().unwrap(),
            Err(_) => false,
        }
    }

    /// Issue #1352: the bound is exact — `bound - 1` passes, `bound` and
    /// values the old power-of-two mask admitted (e.g. 127 for bound 100)
    /// fail. Covers the composite (<= 100) and score (<= 850) bounds.
    #[test]
    fn test_enforce_u32_less_than_is_exact() {
        for (value, bound, expected) in [
            (0u32, 100u32, true),
            (99, 100, true),
            (100, 100, false),
            (101, 101, false),
            (100, 101, true),
            (127, 100, false),
            (850, 851, true),
            (851, 851, false),
            (4, 5, true),
            (5, 5, false),
            (99_999_999, 100_000_000, true),
            (100_000_000, 100_000_000, false),
        ] {
            let sat = satisfied_with(|cs| {
                let v = UInt32::new_witness(cs, || Ok(value))?;
                enforce_u32_less_than(&v, bound)
            });
            assert_eq!(sat, expected, "{value} < {bound}");
        }
    }

    /// Issue #1352: `value >= bound` is exact at the boundary (score >= 300).
    #[test]
    fn test_enforce_u32_gte_is_exact() {
        for (value, bound, expected) in [
            (299u32, 300u32, false),
            (300, 300, true),
            (850, 300, true),
            (0, 0, true),
        ] {
            let sat = satisfied_with(|cs| {
                let v = UInt32::new_witness(cs, || Ok(value))?;
                enforce_u32_gte(&v, bound)
            });
            assert_eq!(sat, expected, "{value} >= {bound}");
        }
    }

    /// Issue #1352: an `FpVar` remainder must lie in `[0, divisor)`; the
    /// divisor itself, larger values the old mask admitted, and negative
    /// (field-wrapped) values all fail.
    #[test]
    fn test_enforce_fp_less_than_is_exact() {
        for (value, bound, expected) in [
            (Fr::from(0u32), 100u32, true),
            (Fr::from(99u32), 100, true),
            (Fr::from(100u32), 100, false),
            (Fr::from(127u32), 100, false),
            (Fr::from(5u32), 5, false),
            (Fr::from(100_000_000u64), 100_000_000, false),
            (-Fr::from(1u32), 100, false),
        ] {
            let sat = satisfied_with(|cs| {
                let v = FpVar::new_witness(cs.clone(), || Ok(value))?;
                enforce_fp_less_than(cs, &v, bound)
            });
            assert_eq!(sat, expected, "remainder {value} < {bound}");
        }
    }

    /// Issue #1351: `out == min(a, cap)` at, below and above the cap, and
    /// the forgeries the old `(out - a) * (out - cap) == 0` encoding
    /// admitted (`a == 0, out == cap` and `a == out > cap`) fail.
    #[test]
    fn test_enforce_min_u32() {
        for (a, out, expected) in [
            (0u32, 0u32, true),
            (0, 100, false),
            (50, 50, true),
            (50, 100, false),
            (99, 99, true),
            (100, 100, true),
            (101, 100, true),
            (120, 100, true),
            (120, 120, false),
            (u32::MAX, 100, true),
        ] {
            let sat = satisfied_with(|cs| {
                let a_var = FpVar::new_witness(cs.clone(), || Ok(Fr::from(a)))?;
                let out_var = UInt32::new_witness(cs.clone(), || Ok(out))?;
                enforce_min_u32(cs, &a_var, 100, &out_var)
            });
            assert_eq!(sat, expected, "min({a}, 100) == {out}");
        }
    }
}
