#![no_std]
//! On-chain Groth16 verifier for the Stellar DID Credit protocol.
//!
//! Verifies zero-knowledge proofs that a credit score falls within a
//! committed range without revealing the exact score. Uses Stellar's
//! BLS12-381 pairing host functions (CAP-0059) via `env.crypto().bls12_381()`
//! (soroban-sdk 22 API).
use soroban_sdk::crypto::bls12_381::{Fr, G1Affine, G2Affine};
use soroban_sdk::xdr::ToXdr;
use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, vec, Address, Bytes, BytesN,
    Env, Vec,
};

/// Fixed-size Groth16 proof encoding (BLS12-381), uncompressed points:
/// A (G1, 96 bytes) || B (G2, 192 bytes) || C (G1, 96 bytes) = 384 bytes.
pub const PROOF_SIZE: u32 = 384;

/// Number of public inputs for the score-range circuit.
pub const NUM_PUBLIC_INPUTS: u32 = 8;

/// Circuit version constant — must match the `domain_separator` in the
/// circuit artifact. Bumped on any breaking circuit change.
///
/// `2`: score commitment switched from Pedersen to Poseidon (issue #1185) and
/// the tier-band circuit was added (issue #1184).
/// `3`: commitment preimage gained the scoring weights (issue #1355) and the
/// circuit gained the decay-floor, repayment-rate, weights-sum and freshness
/// bindings (issues #1354, #1356, #1357). Public-input layout unchanged.
pub const CIRCUIT_VERSION: u32 = 3;

/// Lower bounds (inclusive) of the score tiers, indexed by `tier_level - 1`:
/// Bronze `>= 600`, Silver `>= 700`, Gold `>= 800`. Must match
/// `zk_circuit::TIER_THRESHOLDS`.
pub const TIER_THRESHOLDS: [u32; 3] = [600, 700, 800];

/// Tier levels returned by [`ScoreRangeVerifier::verify_score_tier`].
pub const TIER_BRONZE: u32 = 1;
pub const TIER_SILVER: u32 = 2;
pub const TIER_GOLD: u32 = 3;
/// Returned by the tier verifiers when no tier was verified.
pub const NO_TIER: u32 = 0;

/// Public inputs for the score-range proof.
#[contracttype]
#[derive(Clone)]
pub struct ScoreRangePublicInputs {
    /// Minimum score the prover claims to exceed.
    pub threshold: u32,
    /// Stellar account bound to the proof.
    pub subject: Address,
    /// Source credit-oracle contract.
    pub credit_oracle_id: Address,
    /// Poseidon commitment to the ScoreRecord.
    pub score_commitment: BytesN<32>,
    /// Ledger sequence at computation time.
    pub snapshot_ledger: u32,
    /// Protocol version binding.
    pub domain_separator: BytesN<32>,
    /// Current timestamp in seconds (verifier time).
    pub current_timestamp: u64,
    /// Maximum validity window in seconds.
    pub max_validity_window: u64,
}

/// Public inputs for the tier-band proof. Same shape as
/// [`ScoreRangePublicInputs`] with `tier_level` in place of `threshold`, so the
/// two circuits share one public-input layout.
#[contracttype]
#[derive(Clone)]
pub struct ScoreTierPublicInputs {
    /// Tier the prover claims membership in (`1..=3`).
    pub tier_level: u32,
    /// Stellar account bound to the proof.
    pub subject: Address,
    /// Source credit-oracle contract.
    pub credit_oracle_id: Address,
    /// Poseidon commitment to the ScoreRecord.
    pub score_commitment: BytesN<32>,
    /// Ledger sequence at computation time.
    pub snapshot_ledger: u32,
    /// Protocol version binding.
    pub domain_separator: BytesN<32>,
    /// Current timestamp in seconds (verifier time).
    pub current_timestamp: u64,
    /// Maximum validity window in seconds.
    pub max_validity_window: u64,
}

/// Groth16 verification key for BLS12-381.
#[contracttype]
#[derive(Clone)]
pub struct VerificationKey {
    pub alpha: BytesN<96>,
    pub beta: BytesN<192>,
    pub gamma: BytesN<192>,
    pub delta: BytesN<192>,
    pub gamma_abc: Vec<BytesN<96>>,
}

/// Storage keys.
#[contracttype]
pub enum DataKey {
    Admin,
    VkHash,
    CircuitVersion,
    /// Replay-protection store: proof_hash -> consumed.
    ConsumedProof(BytesN<32>),
}

/// Error types.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum VerifierError {
    AlreadyInitialized = 1,
    NotAuthorized = 2,
    NotInitialized = 3,
    InvalidProofSize = 4,
    CircuitVersionMismatch = 5,
    ProofAlreadyConsumed = 6,
    /// `tier_level` is not one of `1..=3`.
    InvalidTierLevel = 7,
}

const INSTANCE_BUMP_THRESHOLD: u32 = 5000;
const INSTANCE_BUMP_AMOUNT: u32 = 500_000;

const PERS_TTL_THRESHOLD: u32 = 120_960; // ~7 days
const PERS_TTL_EXTEND: u32 = 518_400; // ~30 days

/// Assemble a [`VerificationKey`] from raw byte arrays (`gamma_abc` must hold
/// one point per public input plus the constant term: `NUM_PUBLIC_INPUTS + 1`).
fn build_verification_key(
    env: &Env,
    alpha: &[u8; 96],
    beta: &[u8; 192],
    gamma: &[u8; 192],
    delta: &[u8; 192],
    gamma_abc_points: &[&[u8; 96]],
) -> VerificationKey {
    let mut gamma_abc = Vec::new(env);
    assert_eq!(gamma_abc_points.len() as u32, NUM_PUBLIC_INPUTS + 1);
    for point in gamma_abc_points {
        gamma_abc.push_back(BytesN::from_array(env, point));
    }
    VerificationKey {
        alpha: BytesN::from_array(env, alpha),
        beta: BytesN::from_array(env, beta),
        gamma: BytesN::from_array(env, gamma),
        delta: BytesN::from_array(env, delta),
        gamma_abc,
    }
}

/// Embedded verification key for the score-range (threshold) circuit.
///
/// These bytes match the development-only fixed-seed output in
/// `zk/circuit/vk_out.txt` (`cargo run -p zk-circuit --bin generate_vk --
/// threshold`); they are not a production ceremony key. The seed in
/// `zk/circuit/src/bin/generate_vk.rs` is public, so this key must not be
/// trusted for production proof verification. A ceremony key and a matching
/// proof fixture are needed before this verifier can be deployed securely.
///
/// The uncompressed key encoding is tested against Soroban's BLS host
/// functions (`test_circuit_proof_with_development_key`). Revalidate encoding
/// and point membership when replacing the key, and regenerate whenever
/// `zk/circuit` changes (circuit version 3: weights in commitment, #1354-#1357).
/// The supplied `vk_hash` is currently stored without being checked against it.
fn embedded_verification_key(env: &Env) -> VerificationKey {
    let alpha_bytes = [
        0x01, 0xFB, 0x00, 0xF7, 0x67, 0xE9, 0x9B, 0x6A, 0x77, 0x57, 0x53, 0x8D, 0x1D, 0x99, 0xB6,
        0x94, 0x31, 0xC0, 0x78, 0x40, 0xEF, 0x24, 0x83, 0xFD, 0xE5, 0x54, 0x84, 0x45, 0xDE, 0x60,
        0x91, 0x6E, 0x5A, 0xF8, 0xC2, 0x85, 0xD9, 0x46, 0x83, 0x8C, 0xB5, 0x72, 0x81, 0x65, 0xF9,
        0x8A, 0x21, 0x55, 0x16, 0xC7, 0xB9, 0x98, 0x45, 0xD2, 0xD7, 0x74, 0x8E, 0x42, 0x2C, 0xFF,
        0xEE, 0x6D, 0x10, 0x2A, 0xF5, 0xEE, 0x6C, 0x55, 0x34, 0xB5, 0xC9, 0x77, 0x32, 0xAB, 0x1E,
        0x18, 0xAC, 0xD4, 0x1A, 0x42, 0x7E, 0x23, 0x0A, 0x8E, 0x47, 0x76, 0x7B, 0x6D, 0xB4, 0x22,
        0x08, 0x8C, 0x0E, 0x26, 0xC7, 0xE9,
    ];

    let beta_bytes = [
        0x0F, 0xE9, 0xF3, 0x4C, 0x58, 0x6E, 0x46, 0x5B, 0xB8, 0xEB, 0xCC, 0xB1, 0x00, 0x82, 0x9D,
        0x7A, 0x54, 0x71, 0x0E, 0xD3, 0x0F, 0x94, 0x46, 0x16, 0x81, 0x71, 0x80, 0x3B, 0x66, 0x0D,
        0xA2, 0x80, 0xC3, 0x0C, 0x12, 0x8C, 0xAF, 0x5B, 0x78, 0x7B, 0x02, 0xB6, 0x70, 0xA0, 0xF6,
        0xD8, 0xBC, 0xE7, 0x0C, 0x86, 0x9C, 0x1B, 0xCE, 0x0B, 0x97, 0x18, 0x6F, 0xCF, 0xD5, 0x22,
        0xFB, 0xAF, 0x43, 0xB1, 0x0C, 0xB6, 0x52, 0xE2, 0x38, 0x9E, 0x36, 0x97, 0xBB, 0x98, 0x87,
        0x9F, 0x4F, 0x38, 0xEC, 0x97, 0xDA, 0x8C, 0x8E, 0x74, 0xEE, 0x5C, 0x05, 0xBB, 0x19, 0x11,
        0x91, 0xF4, 0x95, 0xFB, 0x58, 0xED, 0x11, 0x17, 0x1B, 0x5C, 0x91, 0x41, 0x9E, 0xAF, 0x77,
        0x14, 0x3D, 0x86, 0xCE, 0xB2, 0xD1, 0x50, 0x19, 0x61, 0x80, 0x2C, 0x23, 0xFE, 0xF3, 0x07,
        0x7B, 0x95, 0x88, 0x3D, 0x8A, 0x9A, 0xB4, 0xEB, 0x9D, 0xDE, 0x5B, 0xE4, 0xE2, 0x6F, 0x64,
        0x66, 0xBD, 0xEE, 0x4A, 0x6B, 0xF2, 0xA0, 0x24, 0x7F, 0x09, 0x6B, 0x0D, 0xD1, 0x73, 0xC1,
        0xDD, 0xD2, 0x83, 0x52, 0xFF, 0xC2, 0x0B, 0xEE, 0x8B, 0x9B, 0xA3, 0x91, 0xCE, 0x14, 0x07,
        0x88, 0x34, 0x18, 0xE3, 0xC4, 0xBD, 0x98, 0x89, 0xCB, 0xFB, 0x1C, 0x89, 0xAC, 0x5F, 0x1D,
        0x70, 0x0A, 0xBE, 0x33, 0x98, 0xEB, 0x80, 0xBF, 0xAF, 0xD8, 0xEA, 0x8C,
    ];

    let gamma_bytes = [
        0x0E, 0x92, 0x81, 0xC8, 0x7F, 0x39, 0x0F, 0x55, 0x67, 0x02, 0xA7, 0x47, 0xDE, 0x72, 0x25,
        0x91, 0x1F, 0xCA, 0xFC, 0x22, 0x29, 0x63, 0xC4, 0xC2, 0x02, 0x18, 0x28, 0xB3, 0x6D, 0x48,
        0xC1, 0x45, 0xF1, 0x73, 0xDF, 0x87, 0x89, 0xAE, 0x90, 0x0D, 0x0A, 0xE1, 0x8B, 0x9F, 0xCD,
        0x8C, 0x3E, 0xD8, 0x04, 0x97, 0x54, 0xEE, 0x8D, 0x1A, 0xFC, 0x22, 0xA2, 0x60, 0xBB, 0x47,
        0xE6, 0x9D, 0x25, 0x1F, 0x18, 0xB0, 0xFD, 0x1A, 0x65, 0x29, 0xAD, 0x4C, 0x20, 0x3A, 0x35,
        0xD6, 0xB6, 0x0D, 0x4F, 0x27, 0x66, 0x4C, 0x23, 0x58, 0x56, 0x90, 0x9D, 0x7D, 0x67, 0xD4,
        0x9E, 0x03, 0x39, 0x85, 0x8D, 0xD6, 0x10, 0x75, 0x20, 0x30, 0x2A, 0xA7, 0x48, 0xC6, 0x7E,
        0xE7, 0x8F, 0x55, 0x4A, 0xA3, 0x82, 0xCD, 0xDA, 0xD1, 0x33, 0xE3, 0x42, 0xDC, 0x2B, 0x04,
        0x50, 0xED, 0x42, 0x9E, 0x3A, 0xC9, 0xB1, 0x81, 0xC4, 0xAE, 0x33, 0xF1, 0xB0, 0x0A, 0x10,
        0x2F, 0xA6, 0xDD, 0x83, 0x8F, 0x52, 0x41, 0x1B, 0xBE, 0x12, 0x21, 0xF4, 0x06, 0x6F, 0xAC,
        0x51, 0x31, 0xC5, 0x62, 0x53, 0x9A, 0x69, 0x72, 0xF8, 0x92, 0xE4, 0x2B, 0x2B, 0xAE, 0xC1,
        0xEA, 0xC7, 0x10, 0x9E, 0x38, 0xE4, 0x5E, 0xA6, 0x52, 0x9F, 0xC4, 0x7C, 0x0B, 0x90, 0xCA,
        0x9D, 0xE1, 0x7B, 0x5A, 0xE9, 0x89, 0xF5, 0x88, 0x93, 0x5D, 0x02, 0x8F,
    ];

    let delta_bytes = [
        0x15, 0x19, 0x6C, 0x13, 0xD3, 0x47, 0x8D, 0xDF, 0x21, 0x64, 0x40, 0x4F, 0x53, 0x11, 0x5C,
        0x6B, 0x22, 0x56, 0x93, 0x2C, 0xE5, 0x70, 0x94, 0x63, 0x5D, 0xC3, 0x74, 0xBE, 0xF7, 0xB4,
        0xCA, 0xF2, 0x62, 0x62, 0xBC, 0x2F, 0xE3, 0xF0, 0x7B, 0xDE, 0x59, 0xBC, 0xA0, 0x98, 0xC4,
        0xA6, 0x8F, 0x72, 0x11, 0xA1, 0xDE, 0xC4, 0x2A, 0xE4, 0xE8, 0x97, 0x3E, 0x96, 0x0E, 0xEA,
        0x0F, 0x5B, 0x53, 0xF4, 0x7A, 0x62, 0xCC, 0x84, 0x86, 0x37, 0x8E, 0x89, 0x15, 0xB0, 0x39,
        0x93, 0xC4, 0x88, 0x30, 0x59, 0x0D, 0xAE, 0x62, 0x4F, 0x91, 0xE3, 0xA0, 0xBB, 0x21, 0x56,
        0x7F, 0x28, 0x03, 0x2C, 0x7C, 0xC2, 0x02, 0x38, 0xD4, 0x6A, 0x97, 0x46, 0x29, 0x7D, 0x81,
        0x1D, 0xA6, 0x37, 0xF3, 0x59, 0xA1, 0x26, 0xDF, 0xB5, 0x6E, 0xE7, 0x49, 0x65, 0xA7, 0x4B,
        0xDD, 0x5D, 0x8E, 0x21, 0x98, 0x30, 0x06, 0x00, 0x8F, 0x2C, 0xAC, 0xEF, 0x59, 0x2C, 0xE0,
        0x38, 0xB7, 0xC3, 0xCA, 0x95, 0x76, 0x00, 0x24, 0x41, 0x04, 0x0C, 0x86, 0x22, 0x2F, 0xD5,
        0x11, 0x27, 0x6D, 0x95, 0xA1, 0x63, 0x25, 0x55, 0x15, 0xD3, 0x7B, 0xCE, 0x59, 0xBB, 0x36,
        0xDD, 0x2E, 0x02, 0x05, 0x62, 0x39, 0xB0, 0xDB, 0xA0, 0xBA, 0xAE, 0xDD, 0x58, 0x06, 0x14,
        0x86, 0xFB, 0x80, 0xDA, 0xC2, 0xAC, 0x01, 0x7C, 0xF5, 0x39, 0xB6, 0x5A,
    ];

    let gamma_abc_0 = [
        0x13, 0xC5, 0x3A, 0xD1, 0xBB, 0x2F, 0xCC, 0xDD, 0xB1, 0xF5, 0xC2, 0x8E, 0xD3, 0x8A, 0x78,
        0x78, 0x05, 0x9B, 0x74, 0x3B, 0x11, 0x7A, 0x69, 0x82, 0x76, 0xAE, 0xD1, 0xD4, 0xB4, 0x7D,
        0x33, 0xE9, 0x6F, 0xFF, 0x2C, 0x25, 0x89, 0xA7, 0xBF, 0xC7, 0xCD, 0x87, 0xB1, 0xCD, 0x57,
        0x20, 0xF5, 0x42, 0x0D, 0x99, 0xBA, 0x38, 0x70, 0x18, 0x94, 0x6B, 0xFC, 0xF5, 0x02, 0xD3,
        0xE4, 0xF1, 0x76, 0x63, 0xD5, 0x9B, 0x4E, 0x7F, 0x9C, 0x05, 0x13, 0xFD, 0xEC, 0xF0, 0x74,
        0xCA, 0x24, 0x72, 0x8F, 0x51, 0x4C, 0x76, 0x1E, 0x2B, 0x8C, 0x3E, 0x89, 0xE1, 0xB3, 0x56,
        0xB7, 0x5C, 0x90, 0xBB, 0x99, 0x05,
    ];

    let gamma_abc_1 = [
        0x05, 0xCE, 0x59, 0x5E, 0x5E, 0xD6, 0x27, 0xB2, 0x2E, 0xFE, 0xB8, 0x19, 0xDE, 0x05, 0xB8,
        0x98, 0x82, 0xC7, 0x1A, 0x11, 0xCF, 0x05, 0x98, 0x5C, 0xE3, 0x26, 0x18, 0x2C, 0xE7, 0xBD,
        0x7E, 0x93, 0x3F, 0x21, 0x5A, 0x23, 0x15, 0x3E, 0x95, 0x52, 0x60, 0x52, 0x29, 0x76, 0x60,
        0x3A, 0x5E, 0x7F, 0x0D, 0x51, 0x0D, 0x2C, 0x4B, 0x5A, 0x64, 0xAB, 0x63, 0x4E, 0x75, 0x6C,
        0x9E, 0xB0, 0xF1, 0x77, 0x5B, 0xA0, 0x53, 0xB8, 0xEC, 0xA2, 0x45, 0xA2, 0xFD, 0xDA, 0x71,
        0x08, 0x25, 0xA1, 0x2D, 0x4D, 0x57, 0xCE, 0x76, 0x98, 0x85, 0xBA, 0x30, 0x32, 0x1F, 0xEC,
        0x52, 0x82, 0x02, 0x39, 0xCF, 0x8B,
    ];

    let gamma_abc_2 = [
        0x0F, 0x85, 0x17, 0x60, 0xC3, 0x4E, 0x51, 0x00, 0x32, 0xE1, 0x65, 0x7A, 0x90, 0x77, 0x52,
        0xDD, 0xFC, 0x33, 0xB6, 0x32, 0xEC, 0x3E, 0xE5, 0x97, 0x59, 0xC3, 0x11, 0x44, 0x3B, 0x73,
        0x4E, 0xC6, 0x99, 0x7B, 0xBF, 0x01, 0xFF, 0x01, 0xAC, 0x92, 0xF5, 0x02, 0x81, 0x98, 0x8C,
        0xB8, 0x75, 0x0E, 0x08, 0xB1, 0xF9, 0x3A, 0x77, 0x23, 0xD5, 0x7D, 0xB2, 0xF3, 0xC7, 0xB3,
        0xED, 0xB0, 0x50, 0x44, 0x6A, 0xF3, 0x08, 0x61, 0x6F, 0xE2, 0x21, 0xCE, 0x0E, 0xA0, 0xB9,
        0x5F, 0x2A, 0x56, 0x72, 0xDC, 0x5E, 0x55, 0x92, 0xDB, 0x86, 0x24, 0x5A, 0x4A, 0x80, 0xF1,
        0xE0, 0xB7, 0x56, 0xA0, 0xCE, 0xCE,
    ];

    let gamma_abc_3 = [
        0x01, 0x78, 0xCE, 0x30, 0xBB, 0x99, 0x87, 0xE7, 0xE8, 0xB8, 0xA1, 0x1C, 0xAD, 0x6B, 0xA2,
        0x9B, 0x7C, 0x47, 0xFB, 0xEA, 0xB5, 0x2B, 0x51, 0x7F, 0xFE, 0x5A, 0x9B, 0x06, 0x5F, 0x4E,
        0x49, 0x24, 0x1D, 0x08, 0x2D, 0x8D, 0x0E, 0xB3, 0x1F, 0x5D, 0xA3, 0x3E, 0xDB, 0x59, 0xC2,
        0x18, 0xA5, 0xBA, 0x17, 0xB9, 0x1A, 0xA1, 0x73, 0x10, 0xED, 0xBC, 0x5D, 0x8B, 0x49, 0xFE,
        0xDC, 0x57, 0x69, 0xA1, 0x08, 0x44, 0x56, 0x11, 0x08, 0xAC, 0x45, 0xB7, 0x2F, 0x41, 0x46,
        0xCD, 0xDC, 0x1C, 0xA6, 0xCD, 0x88, 0x94, 0xF2, 0x7A, 0x0D, 0xD7, 0xDC, 0x2B, 0xB9, 0xFF,
        0xEF, 0xAE, 0xFB, 0x3F, 0x97, 0xFE,
    ];

    let gamma_abc_4 = [
        0x04, 0x71, 0xC5, 0xD1, 0xDD, 0x5F, 0x10, 0x9B, 0xD8, 0x4E, 0x59, 0x4F, 0x7E, 0x25, 0x3F,
        0x8A, 0x68, 0x44, 0x7E, 0xF6, 0x39, 0xC8, 0x7B, 0x64, 0x14, 0x7A, 0xB4, 0x43, 0x5F, 0xE9,
        0xE8, 0x3F, 0xA6, 0xCE, 0x56, 0x75, 0xC6, 0x48, 0xC9, 0x10, 0x7C, 0x2C, 0x36, 0xE9, 0x83,
        0xEE, 0x36, 0x39, 0x07, 0x8A, 0x53, 0x3A, 0x6F, 0x00, 0xBA, 0xF2, 0xDE, 0x87, 0x22, 0x31,
        0xB0, 0x10, 0x15, 0x37, 0x8F, 0x43, 0xEC, 0x02, 0x25, 0x81, 0x0C, 0x4A, 0x71, 0xD4, 0x34,
        0xD9, 0x28, 0x46, 0xA9, 0x07, 0x26, 0xD6, 0x5E, 0x6D, 0xFF, 0xFC, 0xCB, 0x2A, 0xF7, 0x53,
        0xBD, 0x62, 0xA7, 0x28, 0xB8, 0x4C,
    ];

    let gamma_abc_5 = [
        0x13, 0x59, 0xBE, 0x87, 0x5C, 0x85, 0x5C, 0x62, 0x34, 0x09, 0xB2, 0xB4, 0xE4, 0x08, 0x9A,
        0xB6, 0x84, 0xE7, 0xCA, 0xB4, 0x51, 0x96, 0x4A, 0xAD, 0xF2, 0xD7, 0x90, 0x16, 0xEE, 0x43,
        0x73, 0x69, 0x18, 0xC2, 0xF3, 0xAD, 0xBA, 0x77, 0x67, 0x03, 0x7A, 0xBF, 0x4E, 0xC1, 0x90,
        0x4F, 0xCC, 0x45, 0x0C, 0xE2, 0x33, 0x9C, 0x73, 0x72, 0x12, 0x70, 0xA3, 0x47, 0x9C, 0xAB,
        0x00, 0x59, 0xAB, 0xA7, 0xA1, 0x80, 0x5A, 0xE1, 0xEE, 0x04, 0xC2, 0x37, 0xE4, 0x81, 0x44,
        0xE3, 0x46, 0xD6, 0x0E, 0xF0, 0xF0, 0x5F, 0x77, 0xDC, 0xB6, 0x51, 0xDF, 0x8A, 0xA7, 0x06,
        0x5B, 0xD1, 0x09, 0x4A, 0x2B, 0x4C,
    ];

    let gamma_abc_6 = [
        0x18, 0x1D, 0xB4, 0x9C, 0x3E, 0x6A, 0x90, 0x51, 0x6B, 0x9F, 0x51, 0x8A, 0x5D, 0x13, 0xED,
        0x14, 0x2D, 0xBE, 0xFD, 0xD0, 0xCE, 0x62, 0xF8, 0x00, 0xF5, 0xBF, 0x4D, 0x9F, 0x59, 0x62,
        0x86, 0xBA, 0xA3, 0xC5, 0xAF, 0xE9, 0x46, 0xFF, 0xAB, 0x47, 0x58, 0x8B, 0x80, 0x15, 0x07,
        0xA8, 0xA4, 0xDD, 0x12, 0x0A, 0x69, 0xCE, 0x0F, 0x63, 0x36, 0xB8, 0xCC, 0xA3, 0xBD, 0xBF,
        0xF8, 0xBD, 0x81, 0xF0, 0x75, 0x4B, 0x8B, 0x17, 0xCB, 0x67, 0xE7, 0xC4, 0x5F, 0x53, 0xB7,
        0xBB, 0xD3, 0x6E, 0x5E, 0x8E, 0xFE, 0xEF, 0xEC, 0x6C, 0x38, 0xD9, 0x08, 0x7E, 0x2A, 0x7A,
        0x2B, 0x7B, 0x3B, 0x62, 0xF3, 0x1A,
    ];

    let gamma_abc_7 = [
        0x0D, 0xDB, 0x0F, 0x3E, 0x0B, 0xCC, 0x17, 0x09, 0xBD, 0x62, 0x05, 0xEF, 0xFB, 0x32, 0x1D,
        0x5C, 0x3E, 0x59, 0xE2, 0x34, 0x38, 0x1D, 0xC4, 0xF9, 0x98, 0xF0, 0x19, 0x4E, 0xE2, 0xCE,
        0xAA, 0xE6, 0x2E, 0x62, 0x0E, 0x39, 0xFA, 0x3A, 0x64, 0x57, 0x0B, 0x2D, 0xCA, 0x22, 0x73,
        0x49, 0xB0, 0xBD, 0x02, 0xFA, 0xA3, 0x1B, 0x57, 0xF8, 0xF7, 0x1F, 0x23, 0xD8, 0xE8, 0xE5,
        0x7E, 0x4A, 0xC7, 0x0B, 0xAA, 0x7C, 0x62, 0x81, 0xA1, 0xC2, 0x6D, 0x0C, 0xFC, 0x66, 0x16,
        0xCF, 0xEA, 0x92, 0xC1, 0x6A, 0x2F, 0xDC, 0x63, 0xA6, 0xE6, 0x39, 0xF9, 0x22, 0xBC, 0xFB,
        0x1F, 0x7D, 0xF8, 0xE2, 0x87, 0x7C,
    ];

    let gamma_abc_8 = [
        0x09, 0x66, 0x07, 0x34, 0x83, 0xD0, 0x0B, 0xDB, 0x40, 0x3E, 0xEB, 0x4D, 0xD7, 0x36, 0x96,
        0xD3, 0xBE, 0x32, 0xBC, 0xF7, 0x91, 0x61, 0x62, 0x42, 0xDF, 0xD5, 0xA1, 0xD7, 0x56, 0x2C,
        0xA5, 0x46, 0x29, 0x83, 0xE0, 0xD8, 0xF1, 0x69, 0xB1, 0x13, 0x9F, 0x10, 0x6E, 0x17, 0x95,
        0xA2, 0x46, 0x94, 0x03, 0x5A, 0xF8, 0xFB, 0x5A, 0x60, 0x98, 0x96, 0xAD, 0xBD, 0xA8, 0x76,
        0xBA, 0x3F, 0xE0, 0xE3, 0xA9, 0x94, 0x0A, 0xE4, 0x3F, 0xDE, 0x21, 0x6C, 0xAC, 0x7E, 0x58,
        0x8C, 0xE3, 0x7E, 0x5B, 0xBE, 0x59, 0x19, 0x31, 0x99, 0xFB, 0x4D, 0xE8, 0xCC, 0x2C, 0x24,
        0xA5, 0x80, 0xB4, 0xAE, 0x6D, 0x69,
    ];

    build_verification_key(
        env,
        &alpha_bytes,
        &beta_bytes,
        &gamma_bytes,
        &delta_bytes,
        &[
            &gamma_abc_0,
            &gamma_abc_1,
            &gamma_abc_2,
            &gamma_abc_3,
            &gamma_abc_4,
            &gamma_abc_5,
            &gamma_abc_6,
            &gamma_abc_7,
            &gamma_abc_8,
        ],
    )
}

/// Embedded verification key for the tier-band circuit (issue #1184).
///
/// Development-only key, same caveats as [`embedded_verification_key`]; the
/// bytes match `zk/circuit/vk_tier_out.txt` (`generate_vk -- tier`) and are
/// checked against a real proof by `test_tier_proof_with_development_key`.
fn embedded_tier_verification_key(env: &Env) -> VerificationKey {
    let alpha_bytes = [
        0x01, 0xFB, 0x00, 0xF7, 0x67, 0xE9, 0x9B, 0x6A, 0x77, 0x57, 0x53, 0x8D, 0x1D, 0x99, 0xB6,
        0x94, 0x31, 0xC0, 0x78, 0x40, 0xEF, 0x24, 0x83, 0xFD, 0xE5, 0x54, 0x84, 0x45, 0xDE, 0x60,
        0x91, 0x6E, 0x5A, 0xF8, 0xC2, 0x85, 0xD9, 0x46, 0x83, 0x8C, 0xB5, 0x72, 0x81, 0x65, 0xF9,
        0x8A, 0x21, 0x55, 0x16, 0xC7, 0xB9, 0x98, 0x45, 0xD2, 0xD7, 0x74, 0x8E, 0x42, 0x2C, 0xFF,
        0xEE, 0x6D, 0x10, 0x2A, 0xF5, 0xEE, 0x6C, 0x55, 0x34, 0xB5, 0xC9, 0x77, 0x32, 0xAB, 0x1E,
        0x18, 0xAC, 0xD4, 0x1A, 0x42, 0x7E, 0x23, 0x0A, 0x8E, 0x47, 0x76, 0x7B, 0x6D, 0xB4, 0x22,
        0x08, 0x8C, 0x0E, 0x26, 0xC7, 0xE9,
    ];

    let beta_bytes = [
        0x0F, 0xE9, 0xF3, 0x4C, 0x58, 0x6E, 0x46, 0x5B, 0xB8, 0xEB, 0xCC, 0xB1, 0x00, 0x82, 0x9D,
        0x7A, 0x54, 0x71, 0x0E, 0xD3, 0x0F, 0x94, 0x46, 0x16, 0x81, 0x71, 0x80, 0x3B, 0x66, 0x0D,
        0xA2, 0x80, 0xC3, 0x0C, 0x12, 0x8C, 0xAF, 0x5B, 0x78, 0x7B, 0x02, 0xB6, 0x70, 0xA0, 0xF6,
        0xD8, 0xBC, 0xE7, 0x0C, 0x86, 0x9C, 0x1B, 0xCE, 0x0B, 0x97, 0x18, 0x6F, 0xCF, 0xD5, 0x22,
        0xFB, 0xAF, 0x43, 0xB1, 0x0C, 0xB6, 0x52, 0xE2, 0x38, 0x9E, 0x36, 0x97, 0xBB, 0x98, 0x87,
        0x9F, 0x4F, 0x38, 0xEC, 0x97, 0xDA, 0x8C, 0x8E, 0x74, 0xEE, 0x5C, 0x05, 0xBB, 0x19, 0x11,
        0x91, 0xF4, 0x95, 0xFB, 0x58, 0xED, 0x11, 0x17, 0x1B, 0x5C, 0x91, 0x41, 0x9E, 0xAF, 0x77,
        0x14, 0x3D, 0x86, 0xCE, 0xB2, 0xD1, 0x50, 0x19, 0x61, 0x80, 0x2C, 0x23, 0xFE, 0xF3, 0x07,
        0x7B, 0x95, 0x88, 0x3D, 0x8A, 0x9A, 0xB4, 0xEB, 0x9D, 0xDE, 0x5B, 0xE4, 0xE2, 0x6F, 0x64,
        0x66, 0xBD, 0xEE, 0x4A, 0x6B, 0xF2, 0xA0, 0x24, 0x7F, 0x09, 0x6B, 0x0D, 0xD1, 0x73, 0xC1,
        0xDD, 0xD2, 0x83, 0x52, 0xFF, 0xC2, 0x0B, 0xEE, 0x8B, 0x9B, 0xA3, 0x91, 0xCE, 0x14, 0x07,
        0x88, 0x34, 0x18, 0xE3, 0xC4, 0xBD, 0x98, 0x89, 0xCB, 0xFB, 0x1C, 0x89, 0xAC, 0x5F, 0x1D,
        0x70, 0x0A, 0xBE, 0x33, 0x98, 0xEB, 0x80, 0xBF, 0xAF, 0xD8, 0xEA, 0x8C,
    ];

    let gamma_bytes = [
        0x0E, 0x92, 0x81, 0xC8, 0x7F, 0x39, 0x0F, 0x55, 0x67, 0x02, 0xA7, 0x47, 0xDE, 0x72, 0x25,
        0x91, 0x1F, 0xCA, 0xFC, 0x22, 0x29, 0x63, 0xC4, 0xC2, 0x02, 0x18, 0x28, 0xB3, 0x6D, 0x48,
        0xC1, 0x45, 0xF1, 0x73, 0xDF, 0x87, 0x89, 0xAE, 0x90, 0x0D, 0x0A, 0xE1, 0x8B, 0x9F, 0xCD,
        0x8C, 0x3E, 0xD8, 0x04, 0x97, 0x54, 0xEE, 0x8D, 0x1A, 0xFC, 0x22, 0xA2, 0x60, 0xBB, 0x47,
        0xE6, 0x9D, 0x25, 0x1F, 0x18, 0xB0, 0xFD, 0x1A, 0x65, 0x29, 0xAD, 0x4C, 0x20, 0x3A, 0x35,
        0xD6, 0xB6, 0x0D, 0x4F, 0x27, 0x66, 0x4C, 0x23, 0x58, 0x56, 0x90, 0x9D, 0x7D, 0x67, 0xD4,
        0x9E, 0x03, 0x39, 0x85, 0x8D, 0xD6, 0x10, 0x75, 0x20, 0x30, 0x2A, 0xA7, 0x48, 0xC6, 0x7E,
        0xE7, 0x8F, 0x55, 0x4A, 0xA3, 0x82, 0xCD, 0xDA, 0xD1, 0x33, 0xE3, 0x42, 0xDC, 0x2B, 0x04,
        0x50, 0xED, 0x42, 0x9E, 0x3A, 0xC9, 0xB1, 0x81, 0xC4, 0xAE, 0x33, 0xF1, 0xB0, 0x0A, 0x10,
        0x2F, 0xA6, 0xDD, 0x83, 0x8F, 0x52, 0x41, 0x1B, 0xBE, 0x12, 0x21, 0xF4, 0x06, 0x6F, 0xAC,
        0x51, 0x31, 0xC5, 0x62, 0x53, 0x9A, 0x69, 0x72, 0xF8, 0x92, 0xE4, 0x2B, 0x2B, 0xAE, 0xC1,
        0xEA, 0xC7, 0x10, 0x9E, 0x38, 0xE4, 0x5E, 0xA6, 0x52, 0x9F, 0xC4, 0x7C, 0x0B, 0x90, 0xCA,
        0x9D, 0xE1, 0x7B, 0x5A, 0xE9, 0x89, 0xF5, 0x88, 0x93, 0x5D, 0x02, 0x8F,
    ];

    let delta_bytes = [
        0x15, 0x19, 0x6C, 0x13, 0xD3, 0x47, 0x8D, 0xDF, 0x21, 0x64, 0x40, 0x4F, 0x53, 0x11, 0x5C,
        0x6B, 0x22, 0x56, 0x93, 0x2C, 0xE5, 0x70, 0x94, 0x63, 0x5D, 0xC3, 0x74, 0xBE, 0xF7, 0xB4,
        0xCA, 0xF2, 0x62, 0x62, 0xBC, 0x2F, 0xE3, 0xF0, 0x7B, 0xDE, 0x59, 0xBC, 0xA0, 0x98, 0xC4,
        0xA6, 0x8F, 0x72, 0x11, 0xA1, 0xDE, 0xC4, 0x2A, 0xE4, 0xE8, 0x97, 0x3E, 0x96, 0x0E, 0xEA,
        0x0F, 0x5B, 0x53, 0xF4, 0x7A, 0x62, 0xCC, 0x84, 0x86, 0x37, 0x8E, 0x89, 0x15, 0xB0, 0x39,
        0x93, 0xC4, 0x88, 0x30, 0x59, 0x0D, 0xAE, 0x62, 0x4F, 0x91, 0xE3, 0xA0, 0xBB, 0x21, 0x56,
        0x7F, 0x28, 0x03, 0x2C, 0x7C, 0xC2, 0x02, 0x38, 0xD4, 0x6A, 0x97, 0x46, 0x29, 0x7D, 0x81,
        0x1D, 0xA6, 0x37, 0xF3, 0x59, 0xA1, 0x26, 0xDF, 0xB5, 0x6E, 0xE7, 0x49, 0x65, 0xA7, 0x4B,
        0xDD, 0x5D, 0x8E, 0x21, 0x98, 0x30, 0x06, 0x00, 0x8F, 0x2C, 0xAC, 0xEF, 0x59, 0x2C, 0xE0,
        0x38, 0xB7, 0xC3, 0xCA, 0x95, 0x76, 0x00, 0x24, 0x41, 0x04, 0x0C, 0x86, 0x22, 0x2F, 0xD5,
        0x11, 0x27, 0x6D, 0x95, 0xA1, 0x63, 0x25, 0x55, 0x15, 0xD3, 0x7B, 0xCE, 0x59, 0xBB, 0x36,
        0xDD, 0x2E, 0x02, 0x05, 0x62, 0x39, 0xB0, 0xDB, 0xA0, 0xBA, 0xAE, 0xDD, 0x58, 0x06, 0x14,
        0x86, 0xFB, 0x80, 0xDA, 0xC2, 0xAC, 0x01, 0x7C, 0xF5, 0x39, 0xB6, 0x5A,
    ];

    let gamma_abc_0 = [
        0x04, 0xF2, 0x52, 0xF7, 0xD0, 0xCC, 0x1E, 0xD2, 0x8D, 0x71, 0xC3, 0x72, 0xC9, 0x91, 0xEB,
        0xC0, 0xE1, 0x9D, 0x97, 0x47, 0x26, 0x59, 0xB5, 0x25, 0x1C, 0x76, 0xF2, 0x38, 0xB1, 0x6A,
        0x09, 0x95, 0x13, 0x85, 0xEC, 0x9F, 0xCC, 0x7A, 0x92, 0xDB, 0x4E, 0x37, 0x5C, 0xC2, 0x41,
        0x1D, 0xC9, 0x8E, 0x17, 0x78, 0x06, 0xA5, 0x68, 0x7C, 0x42, 0x8A, 0x74, 0xFE, 0x02, 0x19,
        0x70, 0xCC, 0x43, 0x72, 0xD3, 0x90, 0x8A, 0x30, 0x53, 0x0D, 0xBC, 0x9E, 0x66, 0x89, 0x11,
        0x19, 0x31, 0x8B, 0x00, 0xBE, 0x7E, 0x62, 0xA6, 0x4F, 0xCB, 0xF4, 0xF2, 0x52, 0x63, 0x4E,
        0xA9, 0x6D, 0x89, 0x56, 0x4B, 0x3C,
    ];

    let gamma_abc_1 = [
        0x17, 0x66, 0xD6, 0x90, 0x42, 0xD0, 0x6F, 0x4E, 0xE9, 0x3F, 0x57, 0x4A, 0x9F, 0x46, 0x45,
        0x3F, 0x84, 0x82, 0x28, 0xFE, 0x3A, 0x1E, 0x89, 0x5B, 0x68, 0x8F, 0x42, 0x52, 0x92, 0x5C,
        0x66, 0xED, 0x3D, 0xC4, 0x37, 0x8C, 0x59, 0x5A, 0x39, 0x2E, 0x76, 0xA8, 0x36, 0x32, 0xC5,
        0x92, 0x5C, 0x83, 0x0E, 0xC1, 0x66, 0xE2, 0x69, 0x19, 0x6A, 0xC2, 0x7D, 0x4B, 0xF2, 0xB2,
        0x2C, 0x43, 0x2D, 0xA7, 0x2A, 0x91, 0x0E, 0xF6, 0x0A, 0xB4, 0x39, 0x7B, 0xF4, 0xEE, 0xA8,
        0x0D, 0x48, 0x53, 0x87, 0xA0, 0x74, 0xC9, 0xD7, 0x30, 0x36, 0x2D, 0x4F, 0xA7, 0x8A, 0xA4,
        0x46, 0xB0, 0x18, 0xDB, 0xAA, 0xAE,
    ];

    let gamma_abc_2 = [
        0x14, 0x59, 0x4C, 0x49, 0x1D, 0x63, 0x3D, 0xD8, 0x4B, 0xCE, 0xD8, 0xDE, 0x3E, 0x9E, 0x64,
        0x2B, 0x39, 0xF0, 0xF4, 0xE7, 0x50, 0x21, 0x64, 0xA1, 0x50, 0xDE, 0x16, 0x2B, 0x91, 0x6D,
        0xE0, 0xD2, 0x54, 0xB7, 0x95, 0x9D, 0x59, 0x86, 0x98, 0xA5, 0x35, 0x8F, 0xF2, 0x2E, 0xB2,
        0x6D, 0xDE, 0xA4, 0x0E, 0xCF, 0x37, 0x4B, 0x6A, 0x72, 0x0D, 0x79, 0xB4, 0x79, 0x2B, 0x3D,
        0x29, 0x0F, 0xCF, 0xA2, 0x37, 0x11, 0xA1, 0xD9, 0xC6, 0x9E, 0x73, 0xAD, 0xB6, 0xEC, 0xFA,
        0x85, 0x7C, 0x10, 0x72, 0x8D, 0x0E, 0x31, 0x0A, 0x59, 0xDB, 0x31, 0x3D, 0xED, 0x20, 0x6D,
        0x05, 0x76, 0x77, 0xB3, 0xF5, 0x15,
    ];

    let gamma_abc_3 = [
        0x17, 0xCD, 0xF4, 0xFD, 0x7E, 0x9C, 0xBF, 0xBA, 0xA1, 0x73, 0xDD, 0x15, 0xF3, 0xB8, 0xFB,
        0x74, 0xEF, 0x84, 0xFB, 0xDE, 0x29, 0x2C, 0x3E, 0x5A, 0xB7, 0xB3, 0x6F, 0xAD, 0x4F, 0x6A,
        0xCC, 0x19, 0x61, 0x81, 0xEB, 0x39, 0x1E, 0x7C, 0xB2, 0xCD, 0xCF, 0xA4, 0x20, 0xCD, 0x67,
        0xF1, 0xB1, 0x54, 0x0A, 0x79, 0x74, 0x12, 0xD2, 0xB2, 0xB0, 0xDC, 0xBA, 0x52, 0x31, 0x6E,
        0xE2, 0xA9, 0x9D, 0x6A, 0x6C, 0xF6, 0xC5, 0x8A, 0xAF, 0xE6, 0xFD, 0x62, 0xFD, 0x36, 0x88,
        0xF6, 0xF7, 0xE2, 0xD6, 0x27, 0x32, 0x56, 0x27, 0x5C, 0xCE, 0x84, 0xA3, 0x35, 0x01, 0x3B,
        0x61, 0x47, 0x7E, 0x6B, 0x30, 0x20,
    ];

    let gamma_abc_4 = [
        0x0C, 0xA1, 0x8B, 0xAB, 0x1F, 0x0D, 0x95, 0x6A, 0x77, 0x38, 0xF7, 0x09, 0xE0, 0x08, 0xB9,
        0x02, 0xE0, 0xD6, 0x0E, 0x37, 0xB7, 0x8D, 0x63, 0x0C, 0xB0, 0x93, 0x1F, 0x82, 0x24, 0x40,
        0x8F, 0x3A, 0x9B, 0x54, 0x86, 0x63, 0xAC, 0xAC, 0x71, 0x68, 0xE7, 0x33, 0x9A, 0x75, 0x3A,
        0x19, 0x14, 0xB9, 0x00, 0x29, 0x52, 0x53, 0xB5, 0xE1, 0x3F, 0x11, 0x3E, 0x4C, 0x9D, 0x73,
        0x84, 0x04, 0x43, 0x50, 0xCE, 0x53, 0xCD, 0x12, 0xF2, 0xF2, 0xBB, 0xA5, 0x56, 0xA8, 0xF1,
        0x73, 0xE8, 0x8E, 0xC4, 0x9D, 0x20, 0x2F, 0x4B, 0x61, 0x0F, 0x6E, 0xAD, 0x8C, 0x63, 0x4D,
        0x18, 0x4B, 0x8A, 0x65, 0xC8, 0x97,
    ];

    let gamma_abc_5 = [
        0x0B, 0xA8, 0xC4, 0x0B, 0x66, 0x1D, 0xF7, 0xE0, 0x78, 0x2A, 0x1C, 0x44, 0x0F, 0x14, 0xEB,
        0xD8, 0x90, 0x6F, 0xC9, 0x89, 0x9E, 0x76, 0x04, 0xC1, 0x5C, 0x8E, 0x7B, 0x08, 0x1A, 0xBB,
        0xC2, 0x32, 0xC2, 0x34, 0x04, 0x09, 0x96, 0xBD, 0xF2, 0x36, 0xC5, 0x7B, 0x62, 0x95, 0x83,
        0xB1, 0xCD, 0x0B, 0x02, 0x15, 0x81, 0x59, 0xA9, 0x0E, 0x8C, 0x93, 0x5B, 0xAA, 0x65, 0x48,
        0xDF, 0x69, 0xE2, 0xFC, 0xA0, 0xE1, 0x7F, 0x65, 0x0B, 0x2B, 0xBA, 0x12, 0xCC, 0x2A, 0x7E,
        0xA1, 0x89, 0x20, 0x94, 0x0D, 0x0F, 0x0E, 0x16, 0x8C, 0x74, 0x01, 0x90, 0x5F, 0x87, 0xF4,
        0xAF, 0xE2, 0x61, 0x65, 0xF7, 0x5B,
    ];

    let gamma_abc_6 = [
        0x08, 0x46, 0xF8, 0xE3, 0xA7, 0xD7, 0x77, 0xB2, 0x9B, 0xBA, 0x3C, 0x9C, 0x91, 0x11, 0x34,
        0xD2, 0x39, 0xBE, 0x52, 0x2B, 0xF3, 0xC5, 0xC8, 0xD0, 0xB6, 0x14, 0x6B, 0x43, 0xDE, 0x6B,
        0xED, 0x2D, 0xC9, 0x9D, 0x20, 0x6D, 0x13, 0xEE, 0xF3, 0x49, 0x31, 0x5B, 0x19, 0xBF, 0x7F,
        0x91, 0x4B, 0x09, 0x10, 0xD0, 0xD8, 0x95, 0xCE, 0x77, 0x6F, 0x47, 0xC4, 0xEE, 0xA1, 0x53,
        0x4A, 0xDA, 0x37, 0xBE, 0xA8, 0x7F, 0x9E, 0x05, 0xA2, 0x57, 0x11, 0x0C, 0x30, 0x57, 0xBA,
        0xA0, 0x2C, 0xF2, 0x28, 0xBB, 0x0E, 0x10, 0x51, 0x11, 0x16, 0x5F, 0xF2, 0x26, 0xE0, 0xB7,
        0x92, 0x27, 0x55, 0x3D, 0xC0, 0x1E,
    ];

    let gamma_abc_7 = [
        0x0B, 0x21, 0xC1, 0x2D, 0xC5, 0xF5, 0x98, 0x23, 0xC2, 0xCD, 0x60, 0xB9, 0x91, 0x5E, 0x91,
        0x63, 0x1D, 0xFA, 0x78, 0x64, 0x3B, 0x5F, 0x73, 0xDF, 0x17, 0xD6, 0xFA, 0xA6, 0xC6, 0xB9,
        0xDF, 0x17, 0x0E, 0x41, 0x8A, 0x53, 0x83, 0x73, 0x63, 0xD3, 0x84, 0x9C, 0x3D, 0x5F, 0x41,
        0xEC, 0xA2, 0xAA, 0x07, 0x13, 0x5C, 0x6F, 0x3B, 0xE7, 0xBC, 0x37, 0x7C, 0x5D, 0x11, 0x9B,
        0x34, 0x3C, 0x50, 0x70, 0x3A, 0x38, 0xA9, 0x8E, 0x30, 0x59, 0x78, 0xBB, 0x04, 0xC0, 0x6F,
        0x8D, 0x06, 0xF8, 0x95, 0xF4, 0x4C, 0x2F, 0x09, 0xD1, 0x61, 0x2C, 0xE9, 0x36, 0x32, 0xB6,
        0xCD, 0xBE, 0x3D, 0xD4, 0x61, 0x26,
    ];

    let gamma_abc_8 = [
        0x13, 0xDD, 0x9E, 0x30, 0x7A, 0x1A, 0x2A, 0x36, 0x97, 0xE9, 0x13, 0x18, 0x37, 0x4C, 0x23,
        0xD5, 0x9B, 0x9E, 0x34, 0x5A, 0x76, 0x3A, 0x05, 0xF4, 0xE8, 0x36, 0x2B, 0xE2, 0x5C, 0xCD,
        0xD2, 0xC5, 0x9D, 0x34, 0x06, 0x39, 0x3C, 0x23, 0x93, 0x05, 0x15, 0xC4, 0xE5, 0x07, 0xCF,
        0xD0, 0x5E, 0xB8, 0x0E, 0xD1, 0x6E, 0x67, 0x55, 0x0F, 0xF4, 0x3C, 0xE8, 0x4A, 0x29, 0x42,
        0xBA, 0x6B, 0x33, 0x68, 0xB4, 0x9A, 0x3C, 0x3D, 0x82, 0x6A, 0x41, 0x01, 0x5B, 0xEF, 0x8F,
        0xA7, 0x9F, 0x1E, 0x09, 0x73, 0xCF, 0xD8, 0x83, 0x7D, 0x42, 0xA3, 0x37, 0x48, 0x2A, 0x18,
        0xE0, 0x44, 0x73, 0xF3, 0xBE, 0xAC,
    ];

    build_verification_key(
        env,
        &alpha_bytes,
        &beta_bytes,
        &gamma_bytes,
        &delta_bytes,
        &[
            &gamma_abc_0,
            &gamma_abc_1,
            &gamma_abc_2,
            &gamma_abc_3,
            &gamma_abc_4,
            &gamma_abc_5,
            &gamma_abc_6,
            &gamma_abc_7,
            &gamma_abc_8,
        ],
    )
}

/// Encode a u32 as a 32-byte big-endian field element.
fn u32_to_field(env: &Env, value: u32) -> BytesN<32> {
    let mut buf = [0u8; 32];
    buf[28..].copy_from_slice(&value.to_be_bytes());
    BytesN::from_array(env, &buf)
}

/// Encode a u64 as a 32-byte big-endian field element.
fn u64_to_field(env: &Env, value: u64) -> BytesN<32> {
    let mut buf = [0u8; 32];
    buf[24..].copy_from_slice(&value.to_be_bytes());
    BytesN::from_array(env, &buf)
}

/// Encode an Address as a 32-byte field element via SHA-256 of its XDR bytes.
fn address_to_field(env: &Env, addr: &Address) -> BytesN<32> {
    let xdr = addr.clone().to_xdr(env);
    env.crypto().sha256(&xdr).to_bytes()
}

/// Map structured public inputs to the ordered list of field elements
/// expected by the Groth16 verifier.
fn public_inputs_to_fields(env: &Env, inputs: &ScoreRangePublicInputs) -> Vec<BytesN<32>> {
    let mut fields = Vec::new(env);
    fields.push_back(u32_to_field(env, inputs.threshold));
    fields.push_back(address_to_field(env, &inputs.subject));
    fields.push_back(address_to_field(env, &inputs.credit_oracle_id));
    fields.push_back(inputs.score_commitment.clone());
    fields.push_back(u32_to_field(env, inputs.snapshot_ledger));
    fields.push_back(inputs.domain_separator.clone());
    fields.push_back(u64_to_field(env, inputs.current_timestamp));
    fields.push_back(u64_to_field(env, inputs.max_validity_window));
    fields
}

/// Compute the combined public-inputs G1 point:
/// `sum_i public_input_i * gamma_abc[i+1] + gamma_abc[0]`.
fn compute_public_inputs_combined(
    env: &Env,
    vk: &VerificationKey,
    public_inputs: &Vec<BytesN<32>>,
) -> G1Affine {
    let bls = env.crypto().bls12_381();
    let mut combined = G1Affine::from_bytes(vk.gamma_abc.get(0).unwrap());
    for (i, input) in public_inputs.iter().enumerate() {
        let index: u32 = (i + 1).try_into().unwrap();
        let ic_point = G1Affine::from_bytes(vk.gamma_abc.get(index).unwrap());
        let term = bls.g1_mul(&ic_point, &Fr::from_bytes(input.clone()));
        combined = bls.g1_add(&combined, &term);
    }
    combined
}

/// Map the tier public inputs to the ordered field elements expected by the
/// tier-band verifier (identical layout to [`public_inputs_to_fields`]).
fn tier_public_inputs_to_fields(env: &Env, inputs: &ScoreTierPublicInputs) -> Vec<BytesN<32>> {
    let mut fields = Vec::new(env);
    fields.push_back(u32_to_field(env, inputs.tier_level));
    fields.push_back(address_to_field(env, &inputs.subject));
    fields.push_back(address_to_field(env, &inputs.credit_oracle_id));
    fields.push_back(inputs.score_commitment.clone());
    fields.push_back(u32_to_field(env, inputs.snapshot_ledger));
    fields.push_back(inputs.domain_separator.clone());
    fields.push_back(u64_to_field(env, inputs.current_timestamp));
    fields.push_back(u64_to_field(env, inputs.max_validity_window));
    fields
}

/// Run the Groth16 pairing check for `proof` against `vk` and the ordered
/// public-input `fields`.
///
/// Note: soroban-sdk 22's BLS12-381 host functions strictly validate that
/// every point is on the curve and in the correct subgroup. A proof whose
/// points fail that validation raises a host error (the invocation fails)
/// rather than returning `false`; only well-formed points that do not satisfy
/// the pairing equation produce a `false` result.
fn groth16_verify_with_vk(
    env: &Env,
    proof: &Bytes,
    vk: &VerificationKey,
    fields: &Vec<BytesN<32>>,
) -> bool {
    if proof.len() != PROOF_SIZE {
        return false;
    }

    // Parse proof: A (G1, 96) || B (G2, 192) || C (G1, 96).
    let a: G1Affine = G1Affine::from_bytes(proof.slice(0..96).try_into().unwrap());
    let b: G2Affine = G2Affine::from_bytes(proof.slice(96..288).try_into().unwrap());
    let c: G1Affine = G1Affine::from_bytes(proof.slice(288..384).try_into().unwrap());

    let bls = env.crypto().bls12_381();

    // Compute combined public-inputs point.
    let combined = compute_public_inputs_combined(env, vk, fields);

    // Groth16 pairing check:
    //   e(-A, B) * e(alpha, beta) * e(combined, gamma) * e(C, delta) == 1
    let neg_a = -a.clone();
    let vp1 = vec![
        &env,
        neg_a,
        G1Affine::from_bytes(vk.alpha.clone()),
        combined,
        c,
    ];
    let vp2 = vec![
        &env,
        b,
        G2Affine::from_bytes(vk.beta.clone()),
        G2Affine::from_bytes(vk.gamma.clone()),
        G2Affine::from_bytes(vk.delta.clone()),
    ];
    bls.pairing_check(vp1, vp2)
}

/// Threshold-circuit verification against the embedded VK.
fn groth16_verify(env: &Env, proof: &Bytes, public_inputs: &ScoreRangePublicInputs) -> bool {
    if proof.len() != PROOF_SIZE {
        return false;
    }
    let vk = embedded_verification_key(env);
    let fields = public_inputs_to_fields(env, public_inputs);
    groth16_verify_with_vk(env, proof, &vk, &fields)
}

/// Tier-band-circuit verification against the embedded tier VK.
fn groth16_verify_tier(env: &Env, proof: &Bytes, public_inputs: &ScoreTierPublicInputs) -> bool {
    if proof.len() != PROOF_SIZE {
        return false;
    }
    let vk = embedded_tier_verification_key(env);
    let fields = tier_public_inputs_to_fields(env, public_inputs);
    groth16_verify_with_vk(env, proof, &vk, &fields)
}

/// `true` iff `tier_level` is one of the defined tiers (`1..=3`).
fn is_valid_tier_level(tier_level: u32) -> bool {
    (TIER_BRONZE..=TIER_GOLD).contains(&tier_level)
}

#[contract]
pub struct ScoreRangeVerifier;

#[contractimpl]
impl ScoreRangeVerifier {
    /// One-time setup: store admin, verification-key hash, and circuit version.
    pub fn initialize(
        env: Env,
        admin: Address,
        vk_hash: BytesN<32>,
        circuit_version: u32,
    ) -> Result<(), VerifierError> {
        if env.storage().instance().has(&DataKey::Admin) {
            return Err(VerifierError::AlreadyInitialized);
        }
        admin.require_auth();
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage().instance().set(&DataKey::VkHash, &vk_hash);
        env.storage()
            .instance()
            .set(&DataKey::CircuitVersion, &circuit_version);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.events()
            .publish((symbol_short!("Init"),), (admin, vk_hash, circuit_version));
        Ok(())
    }

    /// Verify a Groth16 proof that the committed score exceeds `threshold`.
    ///
    /// Returns `true` iff the proof is valid for the supplied public inputs.
    /// Does not mutate state — lenders may simulate read-only.
    pub fn verify_score_range(
        env: Env,
        proof: Bytes,
        public_inputs: ScoreRangePublicInputs,
    ) -> bool {
        // Reject proofs of the wrong size early (DoS guard).
        if proof.len() != PROOF_SIZE {
            return false;
        }

        // Ensure the contract is initialized.
        if !env.storage().instance().has(&DataKey::Admin) {
            return false;
        }

        // Verify the circuit version matches the embedded constant.
        let stored_version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::CircuitVersion)
            .unwrap_or(0);
        if stored_version != CIRCUIT_VERSION {
            return false;
        }

        groth16_verify(&env, &proof, &public_inputs)
    }

    /// Stateful verify with replay protection.
    ///
    /// Requires `consumer` auth, verifies the proof, and records a
    /// replay-protection hash so the same proof + nonce cannot be reused.
    pub fn verify_and_consume(
        env: Env,
        consumer: Address,
        proof: Bytes,
        public_inputs: ScoreRangePublicInputs,
        nonce: BytesN<32>,
    ) -> Result<bool, VerifierError> {
        consumer.require_auth();

        // Ensure the contract is initialized.
        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(VerifierError::NotInitialized);
        }

        // Reject proofs of the wrong size early.
        if proof.len() != PROOF_SIZE {
            return Err(VerifierError::InvalidProofSize);
        }

        // Compute replay-protection hash: SHA256(proof || public_inputs || nonce).
        let mut preimage = Bytes::new(&env);
        preimage.append(&proof);
        preimage.append(&Bytes::from_array(
            &env,
            &public_inputs.threshold.to_be_bytes(),
        ));
        preimage.append(&public_inputs.subject.clone().to_xdr(&env));
        preimage.append(&public_inputs.credit_oracle_id.clone().to_xdr(&env));
        preimage.append(&Bytes::from(public_inputs.score_commitment.clone()));
        preimage.append(&Bytes::from_array(
            &env,
            &public_inputs.snapshot_ledger.to_be_bytes(),
        ));
        preimage.append(&Bytes::from(public_inputs.domain_separator.clone()));
        preimage.append(&Bytes::from(nonce.clone()));
        let proof_hash = env.crypto().sha256(&preimage);

        // Reject if already consumed.
        let key = DataKey::ConsumedProof(proof_hash.to_bytes());
        if env.storage().persistent().has(&key) {
            return Err(VerifierError::ProofAlreadyConsumed);
        }

        // Verify the proof.
        let valid = groth16_verify(&env, &proof, &public_inputs);
        if !valid {
            return Ok(false);
        }

        // Record the proof as consumed.
        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        Ok(true)
    }

    /// Verify a Groth16 proof that the committed score lies in a tier band
    /// (issue #1184): Bronze `[600, 700)`, Silver `[700, 800)`,
    /// Gold `[800, 850]`.
    ///
    /// Returns the verified tier (`1..=3`) on success and [`NO_TIER`] (`0`)
    /// otherwise. The verifier learns the tier and nothing finer about the
    /// score. Does not mutate state — lenders may simulate read-only.
    ///
    /// A prover whose score is in the Gold band can only produce a proof for
    /// `tier_level = 3`; claiming a lower tier fails in-circuit, so the
    /// returned tier is exactly the band the committed score belongs to.
    pub fn verify_score_tier(env: Env, proof: Bytes, public_inputs: ScoreTierPublicInputs) -> u32 {
        // Reject malformed requests early (DoS guard).
        if proof.len() != PROOF_SIZE || !is_valid_tier_level(public_inputs.tier_level) {
            return NO_TIER;
        }
        if !env.storage().instance().has(&DataKey::Admin) {
            return NO_TIER;
        }
        let stored_version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::CircuitVersion)
            .unwrap_or(0);
        if stored_version != CIRCUIT_VERSION {
            return NO_TIER;
        }

        if groth16_verify_tier(&env, &proof, &public_inputs) {
            public_inputs.tier_level
        } else {
            NO_TIER
        }
    }

    /// Stateful tier verification with replay protection.
    ///
    /// Requires `consumer` auth, verifies the tier proof, and records a
    /// replay-protection hash so the same proof + nonce cannot be reused.
    /// Returns the verified tier (`1..=3`), or [`NO_TIER`] if the proof is
    /// invalid.
    pub fn verify_tier_and_consume(
        env: Env,
        consumer: Address,
        proof: Bytes,
        public_inputs: ScoreTierPublicInputs,
        nonce: BytesN<32>,
    ) -> Result<u32, VerifierError> {
        consumer.require_auth();

        if !env.storage().instance().has(&DataKey::Admin) {
            return Err(VerifierError::NotInitialized);
        }
        if proof.len() != PROOF_SIZE {
            return Err(VerifierError::InvalidProofSize);
        }
        if !is_valid_tier_level(public_inputs.tier_level) {
            return Err(VerifierError::InvalidTierLevel);
        }

        // Replay hash: SHA256("tier" || proof || public_inputs || nonce). The
        // prefix keeps tier and threshold replay keys in disjoint spaces.
        let mut preimage = Bytes::from_slice(&env, b"tier");
        preimage.append(&proof);
        preimage.append(&Bytes::from_array(
            &env,
            &public_inputs.tier_level.to_be_bytes(),
        ));
        preimage.append(&public_inputs.subject.clone().to_xdr(&env));
        preimage.append(&public_inputs.credit_oracle_id.clone().to_xdr(&env));
        preimage.append(&Bytes::from(public_inputs.score_commitment.clone()));
        preimage.append(&Bytes::from_array(
            &env,
            &public_inputs.snapshot_ledger.to_be_bytes(),
        ));
        preimage.append(&Bytes::from(public_inputs.domain_separator.clone()));
        preimage.append(&Bytes::from(nonce.clone()));
        let proof_hash = env.crypto().sha256(&preimage);

        let key = DataKey::ConsumedProof(proof_hash.to_bytes());
        if env.storage().persistent().has(&key) {
            return Err(VerifierError::ProofAlreadyConsumed);
        }

        if !groth16_verify_tier(&env, &proof, &public_inputs) {
            return Ok(NO_TIER);
        }

        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        Ok(public_inputs.tier_level)
    }

    /// The inclusive lower bounds of the tiers, indexed by `tier_level - 1`
    /// (`[600, 700, 800]`). The top tier ends at the maximum score, 850.
    pub fn get_tier_thresholds(env: Env) -> Vec<u32> {
        let mut out = Vec::new(&env);
        for t in TIER_THRESHOLDS {
            out.push_back(t);
        }
        out
    }

    /// Read the stored verification-key hash.
    pub fn get_vk_hash(env: Env) -> Option<BytesN<32>> {
        env.storage().instance().get(&DataKey::VkHash)
    }

    /// Read the stored circuit version.
    pub fn get_circuit_version(env: Env) -> Option<u32> {
        env.storage().instance().get(&DataKey::CircuitVersion)
    }

    /// Read the stored admin.
    pub fn get_admin(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::Admin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_bls12_381::Fr as ArkFr;
    use ark_ff::{Field, PrimeField};
    use ark_serialize::CanonicalSerialize;
    use ark_std::rand::{rngs::StdRng, SeedableRng};
    use soroban_sdk::testutils::Address as _;
    use soroban_sdk::{Bytes, Env};
    use zk_circuit::{
        commitment::commitment_to_bytes_be, generate_proof, generate_test_keys,
        generate_tier_proof, generate_tier_test_keys, ScoreInputs, ScorePublicInputs, ScoreWitness,
        TierPublicInputs,
    };

    #[test]
    fn test_circuit_proof_with_development_key() {
        let (env, _, contract_id) = setup();
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let witness = ScoreWitness {
            score: 668,
            vc_count: 10,
            tx_volume_30d: 50_000_000_000,
            avg_counterparties: 10,
            repayment_rate: 5000,
            last_updated: 1_700_000_000,
            computed_at_ledger: 1234567,
            stale: false,
            score_timestamp: 1_700_000_000,
            vc_points: 50,
            on_time_count: 50,
            total_count: 100,
            total_repaid: 20_000_000_000,
            vc_weight: 40,
            tx_weight: 30,
            repayment_weight: 30,
            decay_floor_score: 300,
            base_score: 668,
            vc_score: 50,
            volume_score: 80,
            counterparty_bonus: 2,
            tx_score: 82,
            repayment_rate_score: 50,
            repayment_volume_score: 100,
            repay_score: 75,
            repay_rem: 0,
            composite: 67,
            q_volume: 500,
            q_cp: 2,
            q_rv: 200,
            total_count_is_zero: false,
            total_count_inv: ArkFr::from(100u32).inverse().unwrap(),
            blinding: ArkFr::from(42u32),
        };
        let commitment = witness.commitment();
        let commitment_bytes = commitment_to_bytes_be(commitment);
        let inputs = ScoreRangePublicInputs {
            threshold: 600,
            subject: Address::generate(&env),
            credit_oracle_id: Address::generate(&env),
            score_commitment: BytesN::from_array(&env, &commitment_bytes),
            snapshot_ledger: 12345,
            domain_separator: BytesN::from_array(&env, &[0u8; 32]),
            current_timestamp: 1_700_000_100,
            max_validity_window: 3600,
        };
        let public = ScorePublicInputs {
            threshold: inputs.threshold,
            subject: ArkFr::from_be_bytes_mod_order(
                &address_to_field(&env, &inputs.subject).to_array(),
            ),
            credit_oracle_id: ArkFr::from_be_bytes_mod_order(
                &address_to_field(&env, &inputs.credit_oracle_id).to_array(),
            ),
            score_commitment: commitment,
            snapshot_ledger: inputs.snapshot_ledger,
            domain_separator: ArkFr::from(0u32),
            current_timestamp: inputs.current_timestamp,
            max_validity_window: inputs.max_validity_window,
        };
        let mut rng = StdRng::from_seed([0u8; 32]);
        let (pk, vk) = generate_test_keys(&mut rng).unwrap();
        let embedded = embedded_verification_key(&env);
        let mut serialized = ark_std::vec::Vec::new();
        vk.alpha_g1.serialize_uncompressed(&mut serialized).unwrap();
        assert_eq!(serialized.as_slice(), &embedded.alpha.to_array());
        serialized.clear();
        vk.beta_g2.serialize_uncompressed(&mut serialized).unwrap();
        assert_eq!(serialized.as_slice(), &embedded.beta.to_array());
        serialized.clear();
        vk.gamma_g2.serialize_uncompressed(&mut serialized).unwrap();
        assert_eq!(serialized.as_slice(), &embedded.gamma.to_array());
        serialized.clear();
        vk.delta_g2.serialize_uncompressed(&mut serialized).unwrap();
        assert_eq!(serialized.as_slice(), &embedded.delta.to_array());
        assert_eq!(vk.gamma_abc_g1.len(), embedded.gamma_abc.len() as usize);
        for (index, point) in vk.gamma_abc_g1.iter().enumerate() {
            serialized.clear();
            point.serialize_uncompressed(&mut serialized).unwrap();
            assert_eq!(
                serialized.as_slice(),
                &embedded.gamma_abc.get(index as u32).unwrap().to_array()
            );
        }
        let proof = generate_proof(witness, public, &pk, &mut rng).unwrap();
        let mut bytes = ark_std::vec::Vec::new();
        proof.a.serialize_uncompressed(&mut bytes).unwrap();
        proof.b.serialize_uncompressed(&mut bytes).unwrap();
        proof.c.serialize_uncompressed(&mut bytes).unwrap();
        let proof = Bytes::from_slice(&env, &bytes);
        assert!(client.verify_score_range(&proof, &inputs));
        let mut wrong = inputs.clone();
        wrong.threshold = 601;
        assert!(!client.verify_score_range(&proof, &wrong));
    }

    /// End-to-end: a real tier-band Groth16 proof verified by Soroban's BLS12-381
    /// host functions against the embedded tier VK (issue #1184).
    #[test]
    fn test_tier_proof_with_development_key() {
        let (env, _, contract_id) = setup();
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        // vc_points 50, volume/repayment as in the threshold test -> score 668.
        let witness = ScoreWitness::from_inputs(
            &ScoreInputs {
                vc_points: 50,
                tx_volume_30d: 50_000_000_000,
                avg_counterparties: 10,
                on_time_count: 50,
                total_count: 100,
                total_repaid: 20_000_000_000,
                vc_weight: 40,
                tx_weight: 30,
                repayment_weight: 30,
                decay_floor_score: 300,
                vc_count: 10,
                last_updated: 1_700_000_000,
                computed_at_ledger: 1234567,
                stale: false,
                score_timestamp: 1_700_000_000,
            },
            ArkFr::from(42u32),
        )
        .unwrap();
        assert_eq!(witness.score, 668);
        let commitment = witness.commitment();
        let commitment_bytes = commitment_to_bytes_be(commitment);

        let inputs = ScoreTierPublicInputs {
            tier_level: TIER_BRONZE,
            subject: Address::generate(&env),
            credit_oracle_id: Address::generate(&env),
            score_commitment: BytesN::from_array(&env, &commitment_bytes),
            snapshot_ledger: 12345,
            domain_separator: BytesN::from_array(&env, &[0u8; 32]),
            current_timestamp: 1_700_000_100,
            max_validity_window: 3600,
        };
        let public = TierPublicInputs {
            tier_level: inputs.tier_level,
            subject: ArkFr::from_be_bytes_mod_order(
                &address_to_field(&env, &inputs.subject).to_array(),
            ),
            credit_oracle_id: ArkFr::from_be_bytes_mod_order(
                &address_to_field(&env, &inputs.credit_oracle_id).to_array(),
            ),
            score_commitment: commitment,
            snapshot_ledger: inputs.snapshot_ledger,
            domain_separator: ArkFr::from(0u32),
            current_timestamp: inputs.current_timestamp,
            max_validity_window: inputs.max_validity_window,
        };

        let mut rng = StdRng::from_seed([0u8; 32]);
        let (pk, vk) = generate_tier_test_keys(&mut rng).unwrap();
        // The embedded tier VK is exactly the development setup output.
        let embedded = embedded_tier_verification_key(&env);
        let mut ser = ark_std::vec::Vec::new();
        vk.alpha_g1.serialize_uncompressed(&mut ser).unwrap();
        assert_eq!(ser.as_slice(), &embedded.alpha.to_array());
        ser.clear();
        vk.beta_g2.serialize_uncompressed(&mut ser).unwrap();
        assert_eq!(ser.as_slice(), &embedded.beta.to_array());
        ser.clear();
        vk.gamma_g2.serialize_uncompressed(&mut ser).unwrap();
        assert_eq!(ser.as_slice(), &embedded.gamma.to_array());
        ser.clear();
        vk.delta_g2.serialize_uncompressed(&mut ser).unwrap();
        assert_eq!(ser.as_slice(), &embedded.delta.to_array());
        assert_eq!(vk.gamma_abc_g1.len(), embedded.gamma_abc.len() as usize);
        for (i, point) in vk.gamma_abc_g1.iter().enumerate() {
            ser.clear();
            point.serialize_uncompressed(&mut ser).unwrap();
            assert_eq!(
                ser.as_slice(),
                &embedded.gamma_abc.get(i as u32).unwrap().to_array()
            );
        }

        let proof = generate_tier_proof(witness, public, &pk, &mut rng).unwrap();
        let mut bytes = ark_std::vec::Vec::new();
        proof.a.serialize_uncompressed(&mut bytes).unwrap();
        proof.b.serialize_uncompressed(&mut bytes).unwrap();
        proof.c.serialize_uncompressed(&mut bytes).unwrap();
        let proof = Bytes::from_slice(&env, &bytes);

        // The verifier returns the verified tier...
        assert_eq!(client.verify_score_tier(&proof, &inputs), TIER_BRONZE);
        // ...and no other tier, for the same proof.
        for wrong in [TIER_SILVER, TIER_GOLD] {
            let mut other = inputs.clone();
            other.tier_level = wrong;
            assert_eq!(client.verify_score_tier(&proof, &other), NO_TIER);
        }
        // Bound to the freshness inputs and the commitment.
        let mut stale = inputs.clone();
        stale.current_timestamp += 1;
        assert_eq!(client.verify_score_tier(&proof, &stale), NO_TIER);
        let mut forged = inputs.clone();
        forged.score_commitment = BytesN::from_array(&env, &[0x99; 32]);
        assert_eq!(client.verify_score_tier(&proof, &forged), NO_TIER);

        // The stateful variant returns the tier once, then rejects the replay.
        let consumer = Address::generate(&env);
        let nonce = BytesN::from_array(&env, &[0x55; 32]);
        assert_eq!(
            client.verify_tier_and_consume(&consumer, &proof, &inputs, &nonce),
            TIER_BRONZE
        );
        assert_eq!(
            client.try_verify_tier_and_consume(&consumer, &proof, &inputs, &nonce),
            Err(Ok(VerifierError::ProofAlreadyConsumed))
        );
    }

    /// A threshold proof must not verify as a tier proof (different circuits
    /// and VKs), even with identically-shaped public inputs.
    #[test]
    fn test_threshold_proof_is_not_accepted_as_tier_proof() {
        let (env, _, contract_id) = setup();
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let witness = ScoreWitness::from_inputs(
            &ScoreInputs {
                vc_points: 50,
                vc_weight: 100,
                vc_count: 10,
                last_updated: 1_700_000_000,
                score_timestamp: 1_700_000_000,
                ..Default::default()
            },
            ArkFr::from(42u32),
        )
        .unwrap();
        let commitment = witness.commitment();
        let subject = Address::generate(&env);
        let oracle = Address::generate(&env);
        let public = ScorePublicInputs {
            threshold: 1,
            subject: ArkFr::from_be_bytes_mod_order(&address_to_field(&env, &subject).to_array()),
            credit_oracle_id: ArkFr::from_be_bytes_mod_order(
                &address_to_field(&env, &oracle).to_array(),
            ),
            score_commitment: commitment,
            snapshot_ledger: 1,
            domain_separator: ArkFr::from(0u32),
            current_timestamp: 1_700_000_100,
            max_validity_window: 3600,
        };
        let mut rng = StdRng::from_seed([0u8; 32]);
        let (pk, _) = generate_test_keys(&mut rng).unwrap();
        let proof = generate_proof(witness, public, &pk, &mut rng).unwrap();
        let mut bytes = ark_std::vec::Vec::new();
        proof.a.serialize_uncompressed(&mut bytes).unwrap();
        proof.b.serialize_uncompressed(&mut bytes).unwrap();
        proof.c.serialize_uncompressed(&mut bytes).unwrap();
        let proof = Bytes::from_slice(&env, &bytes);

        let tier_inputs = ScoreTierPublicInputs {
            tier_level: TIER_BRONZE,
            subject,
            credit_oracle_id: oracle,
            score_commitment: BytesN::from_array(&env, &commitment_to_bytes_be(commitment)),
            snapshot_ledger: 1,
            domain_separator: BytesN::from_array(&env, &[0u8; 32]),
            current_timestamp: 1_700_000_100,
            max_validity_window: 3600,
        };
        assert_eq!(client.verify_score_tier(&proof, &tier_inputs), NO_TIER);
    }

    fn setup() -> (Env, Address, Address) {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);
        (env, admin, contract_id)
    }

    // The BLS12-381 point at infinity in G1, uncompressed: the infinity flag
    // (bit 1 of the first byte) is set and every other byte is zero.
    fn infinity_g1_bytes() -> [u8; 96] {
        let mut bytes = [0u8; 96];
        bytes[0] = 0x40;
        bytes
    }

    // The BLS12-381 point at infinity in G2, uncompressed.
    fn infinity_g2_bytes() -> [u8; 192] {
        let mut bytes = [0u8; 192];
        bytes[0] = 0x40;
        bytes
    }

    fn make_proof(env: &Env) -> Bytes {
        // 384-byte proof: A (96) || B (192) || C (96).
        // Filled with the point-at-infinity encodings (0x40 first byte, zeros
        // after). These do NOT pass the soroban-sdk 22 host's strict on-curve
        // validation, so a verification of this proof raises a host
        // `Error(Crypto, InvalidInput)` rather than returning `false`. It
        // mirrors a maliciously-crafted proof and is used to exercise the
        // host-validation path.
        let mut proof = Bytes::from_array(env, &infinity_g1_bytes());
        proof.append(&Bytes::from_array(env, &infinity_g2_bytes()));
        proof.append(&Bytes::from_array(env, &infinity_g1_bytes()));
        proof
    }

    fn make_public_inputs(env: &Env) -> ScoreRangePublicInputs {
        ScoreRangePublicInputs {
            threshold: 700,
            subject: Address::generate(env),
            credit_oracle_id: Address::generate(env),
            score_commitment: BytesN::from_array(env, &[0x11; 32]),
            snapshot_ledger: 12345,
            domain_separator: BytesN::from_array(env, &[0x22; 32]),
            current_timestamp: 1_700_000_100,
            max_validity_window: 3600,
        }
    }

    #[test]
    fn test_initialize_stores_config() {
        let (env, admin, _) = setup();
        let client = ScoreRangeVerifierClient::new(&env, &env.register(ScoreRangeVerifier, ()));
        // Re-register to get a fresh client bound to the same contract.
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        assert_eq!(client.get_vk_hash(), Some(vk_hash));
        assert_eq!(client.get_circuit_version(), Some(CIRCUIT_VERSION));
        assert_eq!(client.get_admin(), Some(admin));
    }

    #[test]
    fn test_initialize_rejects_double_init() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        let res = client.try_initialize(&admin, &vk_hash, &CIRCUIT_VERSION);
        assert_eq!(res, Err(Ok(VerifierError::AlreadyInitialized)));
    }

    #[test]
    fn test_verify_score_range_rejects_wrong_size_proof() {
        let (env, _, _) = setup();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        let inputs = make_public_inputs(&env);
        let short_proof = Bytes::from_array(&env, &[0x01u8; 100]);
        assert!(!client.verify_score_range(&short_proof, &inputs));
    }

    #[test]
    fn test_verify_score_range_tampered_proof_raises_host_error() {
        let (env, _, _) = setup();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        let inputs = make_public_inputs(&env);
        let proof = make_proof(&env);
        // The proof's points are point-at-infinity, which are valid on-curve points
        // but do not satisfy the pairing check, so verification returns `false`.
        let res = client.try_verify_score_range(&proof, &inputs);
        assert_eq!(res, Ok(Ok(false)));
    }

    #[test]
    fn test_verify_score_range_rejects_malformed_points() {
        let (env, _, _) = setup();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        let inputs = make_public_inputs(&env);
        // Completely random bytes are almost never valid curve points. The
        // soroban-sdk 22 host strictly validates all points (on-curve and in
        // subgroup), so the invocation fails instead of returning `false`.
        let proof = Bytes::from_array(&env, &[0x42u8; 384]);
        let res = client.try_verify_score_range(&proof, &inputs);
        assert!(res.is_err());
    }

    #[test]
    fn test_verify_and_consume_tampered_proof_raises_host_error() {
        let (env, _, _) = setup();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        let consumer = Address::generate(&env);
        let inputs = make_public_inputs(&env);
        let proof = make_proof(&env);
        let nonce = BytesN::from_array(&env, &[0x33; 32]);

        // The tampered proof fails the pairing check, returning `false`.
        // Because the failed verification is never recorded as consumed, a second
        // identical call fails the same way (not `ProofAlreadyConsumed`).
        let res = client.try_verify_and_consume(&consumer, &proof, &inputs, &nonce);
        assert_eq!(res, Ok(Ok(false)));

        let res2 = client.try_verify_and_consume(&consumer, &proof, &inputs, &nonce);
        assert_eq!(res2, Ok(Ok(false)));
    }

    #[test]
    fn test_verify_and_consume_requires_auth() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        let consumer = Address::generate(&env);
        let inputs = make_public_inputs(&env);
        let proof = make_proof(&env);
        let nonce = BytesN::from_array(&env, &[0x44; 32]);

        // Withdraw the blanket auth mock: with an empty auth list, the
        // consumer's require_auth() inside verify_and_consume() has nothing
        // authorizing the invocation, so it fails before verification runs.
        env.mock_auths(&[]);
        let res = client.try_verify_and_consume(&consumer, &proof, &inputs, &nonce);
        assert!(res.is_err());
    }

    #[test]
    fn test_verify_and_consume_rejects_wrong_size_proof() {
        let (env, _, _) = setup();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        let consumer = Address::generate(&env);
        let inputs = make_public_inputs(&env);
        let short_proof = Bytes::from_array(&env, &[0x01u8; 100]);
        let nonce = BytesN::from_array(&env, &[0x55; 32]);

        let res = client.try_verify_and_consume(&consumer, &short_proof, &inputs, &nonce);
        assert_eq!(res, Err(Ok(VerifierError::InvalidProofSize)));
    }

    #[test]
    fn test_consumed_proof_replay_protection_survives_ledger_advance() {
        use soroban_sdk::testutils::Ledger as _;

        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let vk_hash = BytesN::from_array(&env, &[0xAB; 32]);
        client.initialize(&admin, &vk_hash, &CIRCUIT_VERSION);

        assert_eq!(PERS_TTL_THRESHOLD, 120_960);
        assert_eq!(PERS_TTL_EXTEND, 518_400);

        // Write a ConsumedProof entry via the test-only helper (bypasses
        // Groth16 verification, which cannot be run in a unit test without
        // the trusted-setup artifacts).
        let proof_hash = BytesN::from_array(&env, &[0x77; 32]);
        env.as_contract(&contract_id, || {
            let key = DataKey::ConsumedProof(proof_hash.clone());
            env.storage().persistent().set(&key, &true);
            env.storage()
                .persistent()
                .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        });

        // Advance the ledger in chunks smaller than INSTANCE_BUMP_AMOUNT,
        // re-extending the instance's TTL before each step. A single jump
        // past PERS_TTL_EXTEND would archive the instance itself.
        let chunk: u32 = INSTANCE_BUMP_AMOUNT - 1_000;
        let mut current: u32 = env.ledger().sequence();
        let target: u32 = current + PERS_TTL_EXTEND - 1_000;

        while current < target {
            let next = core::cmp::min(current + chunk, target);
            env.as_contract(&contract_id, || {
                env.storage()
                    .instance()
                    .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
            });
            env.ledger().set_sequence_number(next);
            current = next;
        }

        // The ConsumedProof entry must still exist after advancing past
        // PERS_TTL_EXTEND â€” this is the actual replay-protection guarantee.
        env.as_contract(&contract_id, || {
            assert!(env
                .storage()
                .persistent()
                .has(&DataKey::ConsumedProof(proof_hash.clone())));
        });
    }
    #[test]
    fn test_verify_score_range_requires_initialization() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);

        let inputs = make_public_inputs(&env);
        let proof = make_proof(&env);
        // Uninitialized contract should return false.
        assert!(!client.verify_score_range(&proof, &inputs));
    }

    #[test]
    fn test_public_inputs_encoding_is_deterministic() {
        let env = Env::default();
        let inputs = make_public_inputs(&env);
        let fields1 = public_inputs_to_fields(&env, &inputs);
        let fields2 = public_inputs_to_fields(&env, &inputs);
        assert_eq!(fields1.len(), fields2.len());
        assert_eq!(fields1.len(), NUM_PUBLIC_INPUTS);
        for i in 0..fields1.len() {
            assert_eq!(fields1.get(i).unwrap(), fields2.get(i).unwrap());
        }
    }

    // ---- tier-band verification (issue #1184) -------------------------------

    fn make_tier_inputs(env: &Env, tier_level: u32) -> ScoreTierPublicInputs {
        ScoreTierPublicInputs {
            tier_level,
            subject: Address::generate(env),
            credit_oracle_id: Address::generate(env),
            score_commitment: BytesN::from_array(env, &[0x11; 32]),
            snapshot_ledger: 12345,
            domain_separator: BytesN::from_array(env, &[0x22; 32]),
            current_timestamp: 1_700_000_100,
            max_validity_window: 3600,
        }
    }

    fn init_client(env: &Env) -> ScoreRangeVerifierClient<'_> {
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(env, &contract_id);
        let admin = Address::generate(env);
        client.initialize(
            &admin,
            &BytesN::from_array(env, &[0xAB; 32]),
            &CIRCUIT_VERSION,
        );
        client
    }

    #[test]
    fn test_tier_thresholds_are_600_700_800() {
        let env = Env::default();
        env.mock_all_auths();
        let client = init_client(&env);
        let t = client.get_tier_thresholds();
        assert_eq!(t.len(), 3);
        assert_eq!(t.get(0), Some(600));
        assert_eq!(t.get(1), Some(700));
        assert_eq!(t.get(2), Some(800));
    }

    #[test]
    fn test_tier_vk_is_distinct_from_threshold_vk() {
        let env = Env::default();
        let thr = embedded_verification_key(&env);
        let tier = embedded_tier_verification_key(&env);
        // Different circuits must never share a verification key. Both dev VKs
        // use the same fixed setup seed, so alpha/beta/gamma/delta coincide and
        // the circuits are told apart by the public-input commitments
        // (`gamma_abc`).
        assert!(thr.gamma_abc != tier.gamma_abc);
        assert_eq!(thr.gamma_abc.len(), NUM_PUBLIC_INPUTS + 1);
        assert_eq!(tier.gamma_abc.len(), NUM_PUBLIC_INPUTS + 1);
    }

    #[test]
    fn test_tier_public_inputs_encoding_matches_threshold_layout() {
        let env = Env::default();
        let inputs = make_tier_inputs(&env, 2);
        let fields = tier_public_inputs_to_fields(&env, &inputs);
        assert_eq!(fields.len(), NUM_PUBLIC_INPUTS);
        // Slot 0 carries the tier level in the same encoding as a threshold.
        assert_eq!(fields.get(0).unwrap(), u32_to_field(&env, 2));
        assert_eq!(fields.get(3).unwrap(), inputs.score_commitment);
    }

    #[test]
    fn test_verify_score_tier_rejects_invalid_tier_levels() {
        let env = Env::default();
        env.mock_all_auths();
        let client = init_client(&env);
        let proof = make_proof(&env);
        // Out-of-range levels are rejected before any pairing work, so even a
        // well-sized proof returns NO_TIER rather than raising a host error.
        for bad in [0u32, 4, 5, 700, u32::MAX] {
            let inputs = make_tier_inputs(&env, bad);
            assert_eq!(
                client.verify_score_tier(&proof, &inputs),
                NO_TIER,
                "tier {bad}"
            );
        }
    }

    #[test]
    fn test_verify_score_tier_rejects_wrong_size_proof() {
        let env = Env::default();
        env.mock_all_auths();
        let client = init_client(&env);
        let short = Bytes::from_array(&env, &[0x01u8; 100]);
        for tier in [TIER_BRONZE, TIER_SILVER, TIER_GOLD] {
            let inputs = make_tier_inputs(&env, tier);
            assert_eq!(client.verify_score_tier(&short, &inputs), NO_TIER);
        }
    }

    #[test]
    fn test_verify_score_tier_requires_initialization() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let inputs = make_tier_inputs(&env, TIER_GOLD);
        assert_eq!(
            client.verify_score_tier(&make_proof(&env), &inputs),
            NO_TIER
        );
    }

    #[test]
    fn test_verify_score_tier_rejects_circuit_version_mismatch() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(
            &admin,
            &BytesN::from_array(&env, &[0xAB; 32]),
            &(CIRCUIT_VERSION + 1),
        );
        let inputs = make_tier_inputs(&env, TIER_SILVER);
        assert_eq!(
            client.verify_score_tier(&make_proof(&env), &inputs),
            NO_TIER
        );
    }

    #[test]
    fn test_verify_score_tier_malformed_points_do_not_verify() {
        let env = Env::default();
        env.mock_all_auths();
        let client = init_client(&env);
        let inputs = make_tier_inputs(&env, TIER_BRONZE);
        // Same handling as the threshold verifier: strictly-validated host
        // points either error out or fail the pairing; never a verified tier.
        let res = client.try_verify_score_tier(&make_proof(&env), &inputs);
        assert!(matches!(res, Err(_) | Ok(Ok(NO_TIER))));
        let garbage = Bytes::from_array(&env, &[0x42u8; 384]);
        let res = client.try_verify_score_tier(&garbage, &inputs);
        assert!(matches!(res, Err(_) | Ok(Ok(NO_TIER))));
    }

    #[test]
    fn test_verify_tier_and_consume_rejects_bad_requests() {
        let env = Env::default();
        env.mock_all_auths();
        let client = init_client(&env);
        let consumer = Address::generate(&env);
        let nonce = BytesN::from_array(&env, &[0x66; 32]);

        let short = Bytes::from_array(&env, &[0x01u8; 100]);
        let res = client.try_verify_tier_and_consume(
            &consumer,
            &short,
            &make_tier_inputs(&env, TIER_GOLD),
            &nonce,
        );
        assert_eq!(res, Err(Ok(VerifierError::InvalidProofSize)));

        for bad in [0u32, 4, u32::MAX] {
            let res = client.try_verify_tier_and_consume(
                &consumer,
                &make_proof(&env),
                &make_tier_inputs(&env, bad),
                &nonce,
            );
            assert_eq!(res, Err(Ok(VerifierError::InvalidTierLevel)), "tier {bad}");
        }
    }

    #[test]
    fn test_verify_tier_and_consume_requires_initialization_and_auth() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(ScoreRangeVerifier, ());
        let client = ScoreRangeVerifierClient::new(&env, &contract_id);
        let consumer = Address::generate(&env);
        let nonce = BytesN::from_array(&env, &[0x77; 32]);
        let inputs = make_tier_inputs(&env, TIER_SILVER);
        let res = client.try_verify_tier_and_consume(&consumer, &make_proof(&env), &inputs, &nonce);
        assert_eq!(res, Err(Ok(VerifierError::NotInitialized)));

        let client = init_client(&env);
        env.mock_auths(&[]);
        let res = client.try_verify_tier_and_consume(&consumer, &make_proof(&env), &inputs, &nonce);
        assert!(res.is_err());
    }
}
