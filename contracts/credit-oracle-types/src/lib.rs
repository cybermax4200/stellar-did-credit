#![no_std]
//! Shared types for the credit-oracle contract.
//!
//! This crate defines types that are used by both the credit-oracle
//! contract and its consumers (e.g. the governance contract).
//! Keeping them in a separate non-cdylib crate avoids WASM linker
//! symbol collisions when both contracts are compiled for deployment.

use soroban_sdk::{contracterror, contracttype, Address, BytesN, Env, IntoVal, Symbol};

/// An on-chain anchor record for a verifiable credential in the identity oracle.
///
/// This is the single definition shared by both contracts: the identity-oracle
/// stores it and returns it from `get_vc_details`, and the credit-oracle decodes
/// it from that same cross-contract call (it needs `anchored_at` for recency
/// decay). Keeping one type means the two sides cannot drift apart.
#[contracttype]
#[derive(Clone)]
pub struct IdentityVCRecord {
    /// SHA-256 hash of the off-chain verifiable credential JSON.
    pub vc_hash: BytesN<32>,
    /// Address of the issuer who anchored this credential.
    pub issuer: Address,
    /// Ledger timestamp (Unix seconds) when this credential was anchored.
    pub anchored_at: u64,
    /// Whether this credential has been revoked by the issuer.
    pub revoked: bool,
}

/// Minimum weight allowed for any individual scoring weight component (10%).
/// Every component must contribute at least 10% to prevent degenerate scoring
/// (e.g., setting a component weight to 0 silently disables that metric).
pub const MIN_COMPONENT_WEIGHT: u32 = 10;

/// The label a credential carries for scoring purposes (e.g. `kyc`,
/// `employment`), stored on-chain as a `Symbol`.
///
/// The identity-oracle returns this from `get_vc_credential_type`, and the
/// credit-oracle uses it to look up the per-type weight when computing a
/// score. Both contracts import the alias from here so the cross-contract
/// call signature has a single definition instead of agreeing on a bare
/// `Symbol` written out twice.
pub type CredentialType = Symbol;

/// Error types for the credit-oracle contract.
///
/// Shared between the credit-oracle contract and its consumers (e.g. the
/// governance contract) so that cross-contract invocations can observe and
/// propagate typed errors instead of raw panics.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum CreditOracleError {
    /// Contract is already initialized.
    AlreadyInitialized = 1,
    /// Caller is not authorized to perform this action.
    NotAuthorized = 2,
    /// Feeder is not registered.
    FeederNotRegistered = 3,
    /// Lender is not registered.
    LenderNotRegistered = 4,
    /// Proposed weights do not sum to 100 or a component is below MIN_COMPONENT_WEIGHT (10).
    InvalidWeights = 5,
    /// No pending admin proposal exists.
    NoPendingAdmin = 6,
    /// Compute score called too soon — cooldown has not elapsed.
    ComputeCooldownActive = 7,
    /// A dispute is already pending for this subject and input key.
    DisputeAlreadyPending = 8,
    /// No dispute was found for the given subject and input key.
    DisputeNotFound = 9,
    /// The provided input key is not a valid score input name.
    InvalidInputKey = 10,
    /// The provided identity oracle contract is invalid or did not respond.
    InvalidIdentityOracle = 11,
    /// The contract is currently paused and cannot accept writes.
    ContractPaused = 12,
    /// Recency decay parameters are invalid: `min_recency_bps` exceeds
    /// `BPS_DENOMINATOR` (10_000), which would make the floor larger than a
    /// full-weight, brand-new credential.
    InvalidRecencyConfig = 13,
    /// Weight application timelock has not yet expired.
    TimelockNotExpired = 14,
    /// No pending weights exist to apply.
    NoPendingWeights = 15,
    /// Contract has not been initialized (config missing).
    NotInitialized = 16,
    /// Repayment amount must be positive.
    InvalidAmount = 17,
    /// Compute-score cooldown must be between one ledger and the supported maximum.
    InvalidComputeCooldown = 18,
    /// Batch size exceeds maximum allowed.
    BatchTooLarge = 19,
    /// Dispute bond amount must not be negative.
    InvalidDisputeBondAmount = 20,
    /// A positive dispute bond is configured but no bond token has been set.
    DisputeBondTokenNotConfigured = 21,
    /// Dispute review timeout must be greater than zero.
    InvalidDisputeTimeout = 22,
    /// The dispute's review timeout has not elapsed yet.
    DisputeNotExpired = 23,
    /// Withdrawal amount must be positive.
    ForfeitedBondAmountInvalid = 24,
    /// Requested amount exceeds the forfeited balance for the token.
    ForfeitedBondsInsufficient = 25,
    /// The subject's anchored VC list has reached the maximum size allowed.
    VCLimitReached = 26,
    /// The dispute reason exceeds the maximum allowed length.
    ReasonTooLong = 27,
    /// Computing a future ledger sequence would overflow `u32`.
    LedgerSequenceOverflow = 28,
    /// Cross-contract invocation failed without a typed oracle error.
    InvocationFailed = 29,
}

/// Weights used in credit score calculation.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScoringWeights {
    /// Weight for verified credentials component.
    pub vc_weight: u32,
    /// Weight for transaction history component.
    pub tx_weight: u32,
    /// Weight for repayment history component.
    pub repayment_weight: u32,
}

impl ScoringWeights {
    /// Validates that scoring weights sum to 100 and that each component is at least `MIN_COMPONENT_WEIGHT`.
    pub fn is_valid(&self) -> bool {
        self.vc_weight >= MIN_COMPONENT_WEIGHT
            && self.tx_weight >= MIN_COMPONENT_WEIGHT
            && self.repayment_weight >= MIN_COMPONENT_WEIGHT
            && self
                .vc_weight
                .checked_add(self.tx_weight)
                .and_then(|sum| sum.checked_add(self.repayment_weight))
                == Some(100)
    }
}

/// Pending weights proposal with timelock.
#[contracttype]
#[derive(Clone)]
pub struct PendingWeightsRecord {
    /// Proposed weights.
    pub weights: ScoringWeights,
    /// Ledger number when these weights become effective.
    pub effective_ledger: u32,
}

/// Cross-contract client for the credit-oracle contract.
///
/// This manual client replaces the auto-generated `CreditOracleClient`
/// so that the governance contract does not need to depend on the
/// credit-oracle `cdylib` crate directly, avoiding WASM linker
/// symbol collisions.
pub struct CreditOracleClient;

impl CreditOracleClient {
    /// Queue new scoring weights in the credit-oracle (starts timelock).
    pub fn propose_weights(env: &Env, contract_id: &Address, weights: &ScoringWeights) {
        let _: () = env.invoke_contract(
            contract_id,
            &Symbol::new(env, "propose_weights"),
            soroban_sdk::vec![env, weights.clone().into_val(env)],
        );
    }

    /// Apply pending weights after the timelock expires.
    ///
    /// Returns a typed [`CreditOracleError`] so callers can distinguish "too
    /// early" (`TimelockNotExpired`) from "nothing to apply"
    /// (`NoPendingWeights`) instead of catching a raw panic.
    pub fn apply_weights(env: &Env, contract_id: &Address) -> Result<(), CreditOracleError> {
        match env.try_invoke_contract::<(), CreditOracleError>(
            contract_id,
            &Symbol::new(env, "apply_weights"),
            soroban_sdk::vec![env],
        ) {
            Ok(Ok(())) => Ok(()),
            // `Err(Ok(e))` is the typed `CreditOracleError` returned by the
            // credit-oracle (e.g. `TimelockNotExpired`, `NoPendingWeights`,
            // `ContractPaused`) and is re-returned verbatim so callers can
            // distinguish those cases. Everything else is an aborted/unknown
            // invocation failure: surface it as `InvocationFailed` rather
            // than masking it as a specific contract error the oracle never
            // returned.
            Err(Ok(e)) => Err(e),
            _ => Err(CreditOracleError::InvocationFailed),
        }
    }

    /// Accept admin role on the credit-oracle contract.
    pub fn accept_admin(env: &Env, contract_id: &Address, new_admin: &Address) {
        let _: () = env.invoke_contract(
            contract_id,
            &Symbol::new(env, "accept_admin"),
            soroban_sdk::vec![env, new_admin.clone().into_val(env)],
        );
    }

    /// Get pending weights from the credit-oracle.
    pub fn get_pending_weights(env: &Env, contract_id: &Address) -> Option<PendingWeightsRecord> {
        env.invoke_contract(
            contract_id,
            &Symbol::new(env, "get_pending_weights"),
            soroban_sdk::vec![env],
        )
    }

    /// Get the current scoring weights from the credit-oracle.
    pub fn get_scoring_weights(
        env: &Env,
        contract_id: &Address,
    ) -> Result<ScoringWeights, CreditOracleError> {
        match env.try_invoke_contract::<ScoringWeights, CreditOracleError>(
            contract_id,
            &Symbol::new(env, "get_scoring_weights"),
            soroban_sdk::vec![env],
        ) {
            Ok(Ok(weights)) => Ok(weights),
            Err(Ok(e)) => Err(e),
            _ => Err(CreditOracleError::NotInitialized),
        }
    }
}

/// Cross-contract client for the identity-oracle calls the credit-oracle
/// makes while scoring.
///
/// Kept here for the same reason as [`CreditOracleClient`]: the credit-oracle
/// depends on the identity-oracle only through this shared, non-cdylib crate,
/// so the two contracts never link each other's WASM. It also puts the
/// [`CredentialType`] return type of `get_vc_credential_type` next to its
/// cross-contract definition.
pub struct IdentityOracleClient;

impl IdentityOracleClient {
    /// Read the credential type label for an anchored VC.
    ///
    /// Matches `identity-oracle`'s `get_vc_credential_type(subject, vc_hash)`,
    /// which defaults to `generic` when no type was recorded at anchor time.
    pub fn get_vc_credential_type(
        env: &Env,
        contract_id: &Address,
        subject: &Address,
        vc_hash: &BytesN<32>,
    ) -> CredentialType {
        env.invoke_contract(
            contract_id,
            &Symbol::new(env, "get_vc_credential_type"),
            soroban_sdk::vec![
                env,
                subject.clone().into_val(env),
                vc_hash.clone().into_val(env)
            ],
        )
    }

    /// Read the issuer trust tier in basis points (100 = 1x, 200 = 2x, 300 = 3x).
    ///
    /// Matches `identity-oracle`'s `get_issuer_tier(issuer)`, which defaults to
    /// `100` (1x) when no tier has been set for the issuer (issue #1324).
    pub fn get_issuer_tier(env: &Env, contract_id: &Address, issuer: &Address) -> u32 {
        env.invoke_contract(
            contract_id,
            &Symbol::new(env, "get_issuer_tier"),
            soroban_sdk::vec![env, issuer.clone().into_val(env)],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weights(vc_weight: u32, tx_weight: u32, repayment_weight: u32) -> ScoringWeights {
        ScoringWeights {
            vc_weight,
            tx_weight,
            repayment_weight,
        }
    }

    #[test]
    fn test_is_valid_accepts_weights_summing_to_100() {
        assert!(weights(40, 30, 30).is_valid());
        assert!(weights(10, 10, 80).is_valid());
    }

    #[test]
    fn test_is_valid_rejects_overflow_without_panicking() {
        // Each of these overflowed the previous unchecked `u32` addition
        // (panicking under `overflow-checks = true`); they must simply be
        // invalid. See issue #1350.
        assert!(!weights(u32::MAX, 10, 10).is_valid());
        assert!(!weights(10, u32::MAX, 10).is_valid());
        assert!(!weights(10, 10, u32::MAX).is_valid());
        assert!(!weights(u32::MAX, u32::MAX, u32::MAX).is_valid());
    }

    #[test]
    fn test_is_valid_rejects_wrong_sum_and_small_components() {
        assert!(!weights(40, 30, 29).is_valid());
        assert!(!weights(40, 30, 31).is_valid());
        assert!(!weights(9, 41, 50).is_valid());
    }
}
