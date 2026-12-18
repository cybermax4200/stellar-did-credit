#![no_std]
#[cfg(test)]
extern crate std;
pub use credit_oracle_types::{
    CredentialType, CreditOracleError, IdentityOracleClient, IdentityVCRecord,
    PendingWeightsRecord, ScoringWeights,
};
use soroban_sdk::{
    contract, contractimpl, contracttype, symbol_short, token, Address, BytesN, Env, IntoVal,
    String, Symbol, TryFromVal, Val, Vec,
};

pub const MIN_SCORE: u32 = 300;
pub const MAX_SCORE: u32 = 850;

/// Aggregate protocol-level counters stored in instance storage.
///
/// Updated on every write operation to provide on-chain operational metrics
/// without requiring an external indexer.
#[contracttype]
#[derive(Clone, Default)]
pub struct ProtocolStats {
    /// Total number of unique subjects that have had a credit score computed.
    pub total_subjects_scored: u64,
    /// Total number of repayment events recorded across all subjects.
    pub total_repayments_recorded: u64,
}

/// Protocol-wide aggregate metrics for DeFi protocols and ecosystem dashboards.
#[contracttype]
#[derive(Clone, Default, Debug, Eq, PartialEq)]
pub struct ProtocolMetrics {
    /// Total cumulative transaction volume scored across all unique borrowers.
    pub total_volume_scored: i128,
    /// Total number of unique borrowers scored.
    pub total_borrowers: u64,
    /// Total count of repayments recorded in the protocol.
    pub total_repayments_count: u64,
}

/// Single backing store for the aggregate protocol counters.
///
/// `ProtocolStats` and `ProtocolMetrics` duplicated two counters
/// (`total_subjects_scored`/`total_borrowers` and
/// `total_repayments_recorded`/`total_repayments_count`) across two instance
/// entries, so every score/repayment paid two counter writes that could
/// drift apart. Both public getters now derive their view from this one
/// struct; the legacy entries are merged into it by `migrate()`.
#[contracttype]
#[derive(Clone, Default, Debug, Eq, PartialEq)]
pub struct ProtocolCounters {
    /// Total number of unique subjects that have had a credit score computed.
    pub total_subjects_scored: u64,
    /// Total cumulative transaction volume scored across all unique borrowers.
    pub total_volume_scored: i128,
    /// Total number of repayment events recorded across all subjects.
    pub total_repayments_recorded: u64,
}

/// Aggregate dispute counts, stored independently from individual records.
#[contracttype]
#[derive(Clone, Default, Debug, Eq, PartialEq)]
pub struct DisputeStats {
    /// Number of disputes awaiting resolution or expiration.
    pub pending: u64,
    /// Cumulative number of accepted disputes.
    pub accepted: u64,
    /// Cumulative number of rejected disputes.
    pub rejected: u64,
}

/// Storage keys for the credit oracle contract
#[contracttype]
pub enum DataKey {
    /// Contract administrator address
    Admin,
    /// Pending contract admin address for two-step transfer
    PendingAdmin,
    /// Storage layout version.
    StorageVersion,
    /// Global configuration
    Config,
    /// Registered weight for a VC credential type (default 100 when unset).
    /// Stored in persistent storage so registering many credential types
    /// does not bloat the instance entry loaded on every invocation.
    /// Pre-v3 deployments hold these in instance storage; reads fall back
    /// to the legacy location and write paths promote entries on access.
    VcWeight(CredentialType),
    /// Whether the given address is a *currently* trusted transaction-stats
    /// feeder. Present and `true` while registered; present and `false` once
    /// deregistered (a tombstone, not removed) so re-registration can be told
    /// apart from first-time registration without rescanning `FeedersIndex`;
    /// absent if never registered.
    TrustedFeeder(Address),
    /// Whether the given address is a *currently* trusted repayment-recording
    /// lender. Tombstone semantics are identical to `TrustedFeeder`.
    TrustedLender(Address),
    /// Transaction statistics for a user
    TxStats(Address),
    /// Repayment record for a user
    RepaymentRecord(Address),
    /// Credit score for a user
    Score(Address),
    /// Bounded history of computed scores for a user
    ScoreHistory(Address),
    /// Cached VC count for a user
    VcCount(Address),
    /// Stored VC list per user with type tags
    VcList(Address),
    /// Pending weights awaiting timelock
    PendingWeights,
    /// Ledger number when pending weights become effective
    PendingWeightsEffectiveLedger,
    /// Identity oracle contract ID for cross-contract lookups
    IdentityOracleId,
    /// Number of ledgers to wait before recomputing score
    ComputeCooldownLedgers,
    /// Legacy aggregate protocol-level counters. Superseded by
    /// `ProtocolCounters`; retained only so `migrate()` can merge pre-v3
    /// state. Never written by current code and removed by migration.
    ProtocolStats,
    /// Legacy protocol-wide aggregate metrics. Superseded by
    /// `ProtocolCounters`; retained only so `migrate()` can merge pre-v3
    /// state. Never written by current code and removed by migration.
    ProtocolMetrics,
    /// Single backing store for the aggregate protocol counters backing
    /// both `get_protocol_stats` and `get_protocol_metrics`.
    ProtocolCounters,
    /// Append-only index of every address ever registered as a trusted
    /// feeder. Entries are never removed on deregistration (that would
    /// require an O(n) rewrite on every `deregister_feeder` call) â€” a
    /// deregistered feeder's entry is left in place and its `TrustedFeeder`
    /// flag is set to `false` instead. Use `list_feeders` (which filters
    /// this index against `TrustedFeeder`) to get the currently-active set.
    FeedersIndex,
    /// Append-only index of every address ever registered as a trusted
    /// lender. Entries are never removed on deregistration; use
    /// `list_lenders` (which filters this index against `TrustedLender`)
    /// to get the currently-active set.
    LendersIndex,
    /// Dispute record for a (subject, input_key) pair
    Dispute(Address, Symbol),
    /// Index of all disputed input keys for a subject
    DisputeIndex(Address),
    /// Number of ledgers a dispute may remain `Pending` before anyone can
    /// expire it. Absent means [`DEFAULT_DISPUTE_TIMEOUT_LEDGERS`].
    DisputeTimeoutLedgers,
    /// Escrowed bond paid for a specific pending dispute
    DisputeBond(Address, Symbol),
    /// Forfeited dispute bonds per token (bond tokens locked in the contract
    /// when a dispute is rejected). Withdrawable only by the admin via
    /// `withdraw_forfeited_bonds`. Keyed by token address.
    ForfeitedBonds(Address),
    /// Bond amount (in `DisputeBondToken`) required to file a dispute.
    /// Zero (the default) disables bonds.
    DisputeBondAmount,
    /// SEP-41 token contract used to collect and refund dispute bonds
    /// (typically the native XLM Stellar Asset Contract).
    DisputeBondToken,
    /// Whether the contract is currently paused for writes.
    Paused,
    /// Issue #530: whether VC recency decay is applied inside `compute_score`.
    /// Absent or `false` reproduces the pre-#530 scoring behavior exactly.
    RecencyDecayEnabled,
    /// Issue #530: basis points of recency multiplier lost per day of VC age.
    DecayBpsPerDay,
    /// Issue #530: lower bound (bps) the recency multiplier may decay to.
    MinRecencyBps,
    /// Issue #1167: minimum score for subjects with repayment history during decay.
    DecayFloorScore,
    /// Issue #933: governance contract that currently holds the admin role.
    /// Written by `accept_admin` when the accepting address is a contract and
    /// removed when an account address accepts. Read via `get_governance`.
    GovernanceId,
    /// Aggregate dispute status counters
    DisputeCounts,
}

/// Basis-point denominator: 10_000 bps == 1.00x multiplier.
pub const BPS_DENOMINATOR: u32 = 10_000;

/// Seconds in one day. `IdentityVCRecord.anchored_at` is a ledger timestamp in Unix
/// seconds, so credential age must be divided by this to obtain whole days.
pub const SECONDS_PER_DAY: u64 = 86_400;

/// Default decay rate from docs/vc-weighting-design.md: 5 bps/day (0.05%).
pub const DEFAULT_DECAY_BPS_PER_DAY: u32 = 5;

/// Default recency floor from docs/vc-weighting-design.md: 5_000 bps (50%).
pub const DEFAULT_MIN_RECENCY_BPS: u32 = 5_000;

/// Default score floor preserves the existing minimum score of 300.
pub const DEFAULT_DECAY_FLOOR_SCORE: u32 = MIN_SCORE;

/// Recency decay configuration for the VC component of the score (issue #530).
///
/// Returned by `get_recency_decay` and written by `set_recency_decay`. When
/// `enabled` is `false` the recency fields are ignored and `compute_score`
/// behaves exactly as it did before recency decay existed.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecencyDecayConfig {
    /// Whether `compute_score` applies the recency multiplier.
    pub enabled: bool,
    /// Basis points of multiplier lost per whole day of credential age.
    pub decay_bps_per_day: u32,
    /// Floor (bps) below which the multiplier never falls, e.g. 5_000 = 50%.
    pub min_recency_bps: u32,
    /// Minimum score to preserve for subjects with repayment history.
    pub decay_floor_score: u32,
}

/// Recency multiplier in basis points for a credential anchored at `anchored_at`.
///
/// Implements the model documented in docs/vc-weighting-design.md:
///
/// ```text
/// recency_multiplier = max(min_recency_bps, 10_000 - age_days * decay_bps_per_day)
/// ```
///
/// `anchored_at` and `now` are ledger timestamps in **Unix seconds**; the age is
/// converted to whole days by integer division by `SECONDS_PER_DAY`, so a
/// credential keeps full weight for its first 24 hours.
///
/// Saturating arithmetic throughout: a credential anchored in the future (clock
/// skew, or a replayed ledger) yields age 0 rather than underflowing, and an
/// arbitrarily large `decay_bps_per_day` clamps to the floor instead of
/// panicking under `overflow-checks`. `min_recency_bps` is also clamped to
/// `BPS_DENOMINATOR` so a mis-set floor can never *increase* a VC contribution.
///
/// The result is monotonically non-decreasing in `anchored_at`: a younger
/// credential always yields a multiplier greater than or equal to an older one.
pub fn recency_multiplier_bps(
    anchored_at: u64,
    now: u64,
    decay_bps_per_day: u32,
    min_recency_bps: u32,
) -> u32 {
    let age_days = now.saturating_sub(anchored_at) / SECONDS_PER_DAY;
    let decay = age_days.saturating_mul(decay_bps_per_day as u64);
    let multiplier = (BPS_DENOMINATOR as u64).saturating_sub(decay);
    let floor = (min_recency_bps as u64).min(BPS_DENOMINATOR as u64);
    multiplier.max(floor) as u32
}

/// Scale `points` by a basis-point multiplier, rounding down.
///
/// Widened to `u64` before multiplying: `points` is already type-weighted and
/// `recency_bps` can be up to 10_000, so the product overflows `u32` for any
/// non-trivial input and would panic under `overflow-checks`.
pub fn apply_recency_bps(points: u32, recency_bps: u32) -> u32 {
    ((points as u64).saturating_mul(recency_bps as u64) / BPS_DENOMINATOR as u64) as u32
}

/// Pure scoring function that computes a credit score from input parameters.
///
/// This function contains no Soroban environment dependencies, making it
/// suitable for fuzz testing and property-based testing.
/// Score is always clamped to [MIN_SCORE, MAX_SCORE] range.
///
/// Every intermediate step uses saturating arithmetic (or `checked_div` where
/// the divisor may be zero) so that malformed feeder inputs â€” `u32::MAX`
/// counterparty counts, `i128::MAX` volumes, skewed weights â€” can never panic
/// under the workspace's `overflow-checks = true` release profile. The inputs
/// are otherwise clamped (`vc_points`/`volume_score`/`counterparty_bonus`) so
/// the composite stays far inside the `u128` range even in the worst case.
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
    // Clamped to 100 before widening, so the later multiply cannot overflow.
    let vc_score = vc_points.min(100) as u128;

    // `i128` division by a non-zero constant cannot overflow; `max(0)` makes the
    // widening cast to `u128` lossless for negative (malformed) volumes too.
    let volume_score = ((volume_30d / 100_000_000i128).max(0) as u128).min(80);

    // `saturating_div` documents the intent: the counterparty term must stay
    // well-defined for any feeder-supplied `avg_counterparties`, up to and
    // including `u32::MAX`, before the `min(20)` clamp caps the bonus.
    let counterparty_bonus = avg_counterparties.saturating_div(5).min(20) as u128;
    let tx_score = volume_score.saturating_add(counterparty_bonus).min(100);

    // `total_count` may legitimately be 0 (a brand-new subject), so the only
    // divisor that can be zero uses `checked_div`; the fixed divisors below do
    // not need it but stay saturating for uniformity.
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

/// Number of ledgers after which a score is considered stale.
/// Roughly 30 days at 5-second ledgers (~86,400 ledgers).
const STALE_LEDGER_AGE: u32 = 86_400;

fn validate_contract_function<T>(
    env: &Env,
    contract_id: &Address,
    func: Symbol,
    args: Vec<Val>,
) -> bool
where
    T: TryFromVal<Env, Val>,
{
    matches!(
        env.try_invoke_contract::<T, soroban_sdk::InvokeError>(contract_id, &func, args),
        Ok(Ok(_))
    )
}

/// Returns `true` when `addr` is a contract address (strkey prefix `C`) and
/// `false` for an account address (prefix `G`).
///
/// `soroban-sdk` 22 has no `Address::executable()`, and an `Address` carries no
/// public discriminant, so the strkey form is inspected instead.
fn is_contract_address(addr: &Address) -> bool {
    let strkey = addr.to_string();
    // G... and C... strkeys are both 56 characters.
    if strkey.len() != 56 {
        return false;
    }
    let mut buf = [0u8; 56];
    strkey.copy_into_slice(&mut buf);
    buf[0] == b'C'
}

fn validate_identity_oracle_ref(env: &Env, identity_oracle_id: &Address) -> bool {
    let dummy_subject = env.current_contract_address();
    validate_contract_function::<u32>(
        env,
        identity_oracle_id,
        Symbol::new(env, "get_active_vc_count"),
        soroban_sdk::vec![env, dummy_subject.clone().into_val(env)],
    )
}

/// Whether a score recorded at `last_updated` is older than `max_age_seconds`
/// at time `now` (both Unix seconds).
///
/// A score is expired only when its age is **strictly greater** than
/// `max_age_seconds`: a score exactly `max_age_seconds` old is still valid.
/// A `last_updated` in the future (clock skew) counts as age 0, never as
/// expired.
pub(crate) fn is_age_expired(last_updated: u64, now: u64, max_age_seconds: u64) -> bool {
    now.saturating_sub(last_updated) > max_age_seconds
}

/// Credit score record with metadata
#[contracttype]
#[derive(Clone)]
pub struct ScoreRecord {
    /// Credit score value
    pub score: u32,
    /// Timestamp of last update (Unix seconds)
    pub last_updated: u64,
    /// Number of verified credentials
    pub vc_count: u32,
    /// Repayment rate in basis points (0-10000)
    pub repayment_rate: u32,
    /// Transaction volume in last 30 days
    pub tx_volume_30d: i128,
    /// Previous credit score, if one exists
    pub previous_score: Option<u32>,
    /// Ledger sequence number when this score was last computed.
    /// Consumers can compare this against the current ledger sequence
    /// to determine freshness without relying solely on wall-clock time.
    pub computed_at_ledger: u32,
    /// Whether the stored score is considered stale based on
    /// `STALE_LEDGER_AGE`. Computed at read time in `get_score` by
    /// comparing `computed_at_ledger` against the current ledger
    /// sequence. Always `false` for a freshly computed score.
    pub stale: bool,
}

/// A score computation retained for historical progression queries.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoricalScore {
    /// Credit score value.
    pub score: u32,
    /// Ledger sequence at which the score was computed.
    pub computed_at_ledger: u32,
    /// Unix timestamp at which the score was computed.
    pub computed_at_timestamp: u64,
}

const MAX_SCORE_HISTORY: u32 = 6;

/// Transaction statistics for a user
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TxStats {
    /// Total transaction volume in last 30 days
    pub volume_30d: i128,
    /// Transaction count in last 30 days
    pub tx_count_30d: u32,
    /// Average number of counterparties
    pub avg_counterparties: u32,
}

/// A batch entry pairing a subject address with its transaction statistics.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubjectTxStatsEntry {
    /// Target subject address whose transaction stats are being updated.
    pub subject: Address,
    /// 30-day transaction statistics for the subject.
    pub stats: TxStats,
}

/// Internal repayment counters for a subject
#[contracttype]
#[derive(Clone)]
pub struct RepaymentRecord {
    pub on_time_count: u32,
    pub total_count: u32,
    /// Cumulative amount repaid across all recorded repayments.
    pub total_repaid: i128,
}

/// A repayment to record for a subject in a batch operation.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepaymentEntry {
    /// Subject whose repayment history is updated.
    pub subject: Address,
    /// Positive repayment amount.
    pub amount: i128,
    /// Whether the repayment was made on time.
    pub on_time: bool,
}

/// Legacy repayment counters stored by V1 of the contract.
///
/// Preserved as a distinct type so the `migrate` function can deserialise
/// pre-upgrade storage entries and convert them to [`RepaymentRecord`].
#[contracttype]
#[derive(Clone)]
pub struct RepaymentRecordV1 {
    /// Number of repayments made on time.
    pub on_time_count: u32,
    /// Total number of repayments recorded.
    pub total_count: u32,
}
/// A verifiable credential entry stored per-user with an optional type tag.
#[contracttype]
#[derive(Clone)]
pub struct VcEntry {
    /// VC hash (e.g., SHA-256 of the off-chain VC document).
    pub vc_id: BytesN<32>,
    /// Optional credential type label (e.g., "kyc", "employment").
    /// `None` defaults to weight 100.
    pub vc_type: Option<Symbol>,
}

/// Status of an on-chain score input dispute.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DisputeStatus {
    /// Dispute filed; awaiting admin review.
    Pending,
    /// Admin accepted the dispute; feeder re-sync requested.
    Resolved,
    /// Admin rejected the dispute; input deemed correct.
    Rejected,
    /// The dispute passed its review deadline without a resolution.
    Expired,
}

/// A subject's on-chain record disputing a specific score input.
///
/// Filed via `flag_score_input`; resolved by the admin via `resolve_dispute`.
/// The `input_key` is one of `tx_stats`, `repayment`, or `vc_count`.
#[contracttype]
#[derive(Clone)]
pub struct DisputeRecord {
    /// The subject who filed the dispute.
    pub subject: Address,
    /// Which input is disputed: `tx_stats`, `repayment`, or `vc_count`.
    pub input_key: Symbol,
    /// Free-text reason provided by the subject.
    pub reason: String,
    /// Ledger sequence number when the dispute was filed.
    pub created_at_ledger: u32,
    /// Current resolution status.
    pub status: DisputeStatus,
}

/// Escrowed bond recorded for a pending dispute.
///
/// Stored separately from [`DisputeRecord`] so the bond can be refunded using
/// the exact token and amount that were paid, even if the admin later changes
/// the bond configuration.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisputeBondRecord {
    /// Token contract the bond was paid in.
    pub token: Address,
    /// Amount escrowed.
    pub amount: i128,
    /// Subject that paid the bond and receives the refund if accepted.
    pub depositor: Address,
}

const TIMELOCK_LEDGERS: u32 = 17_280; // approximately 24 hours
const DEFAULT_COMPUTE_COOLDOWN_LEDGERS: u32 = 1;
/// Longest supported compute-score cooldown (approximately five days).
pub const MAX_COMPUTE_COOLDOWN_LEDGERS: u32 = 86_400;
/// Persistent-entry TTL threshold (â‰ˆ 7 days at 5 s/ledger).
const PERS_TTL_THRESHOLD: u32 = 120_960;
/// Persistent-entry TTL extension (â‰ˆ 30 days at 5 s/ledger).
const PERS_TTL_EXTEND: u32 = 518_400;
/// Retain disputes beyond their deadline so they can be explicitly expired.
const DISPUTE_RECORD_TTL_LEDGERS: u32 = PERS_TTL_EXTEND * 2;
/// Instance-storage TTL bump threshold (ledgers).
const INSTANCE_BUMP_THRESHOLD: u32 = 5_000;
/// Instance-storage TTL bump amount (â‰ˆ 29 days at 5 s/ledger).
const INSTANCE_BUMP_AMOUNT: u32 = 500_000;
/// Maximum number of entries allowed in a single batch operation.
pub const MAX_BATCH_SIZE: u32 = 50;
/// Maximum number of VCs stored in a subject's `VcList` (issue #1326).
///
/// Mirrors the identity-oracle's per-subject VC cap
/// (`MAX_VCS_PER_SUBJECT = 100`): without a bound, `anchor_vc` could grow
/// the stored vector without limit and every read/scoring path that scans
/// it would eventually exhaust gas. Anchoring a new VC beyond this cap is
/// rejected; re-anchoring an already-listed `vc_id` stays a no-op.
pub const MAX_VC_LIST_SIZE: u32 = 100;
/// Maximum dispute reason length in bytes (issue #1329).
///
/// Mirrors the identity-oracle's 256-byte reason cap: the reason is stored
/// verbatim in the `DisputeRecord`, so an unbounded string would let a
/// subject bloat persistent storage at negligible cost.
pub const MAX_REASON_LEN: u32 = 256;
/// Maximum page size returned by `get_feeders_paginated` (issue #1327).
pub const MAX_FEEDER_PAGE_LIMIT: u32 = 50;
/// Maximum page size returned by `get_lenders_paginated` (issue #1327).
pub const MAX_LENDER_PAGE_LIMIT: u32 = 50;
/// Default dispute review timeout (≈ 10 days at 5 s/ledger).
///
/// After this many ledgers a `Pending` dispute can be expired by anyone via
/// `expire_dispute`, so an abandoned review cannot lock the subject's input
/// indefinitely.
pub const DEFAULT_DISPUTE_TIMEOUT_LEDGERS: u32 = 172_800;

/// Return `true` once `current_ledger` has reached a dispute's expiry ledger
/// (`created_at_ledger + timeout_ledgers`).
///
/// Uses saturating addition so an extreme timeout cannot overflow. A dispute is
/// never considered expired before its timeout has fully elapsed.
pub fn is_dispute_expired(
    created_at_ledger: u32,
    timeout_ledgers: u32,
    current_ledger: u32,
) -> bool {
    current_ledger >= created_at_ledger.saturating_add(timeout_ledgers)
}

#[contract]
pub struct CreditOracle;

/// Load the unified protocol counters.
///
/// Pre-v3 deployments that have not run `migrate()` yet have no
/// `ProtocolCounters` entry; their legacy `ProtocolStats` /
/// `ProtocolMetrics` entries are merged on read (taking the larger of each
/// duplicated pair, so a drifted counter never loses recorded events) and
/// the next counter write persists the merged value.
fn load_protocol_counters(env: &Env) -> ProtocolCounters {
    if let Some(counters) = env
        .storage()
        .instance()
        .get::<_, ProtocolCounters>(&DataKey::ProtocolCounters)
    {
        return counters;
    }
    let stats: ProtocolStats = env
        .storage()
        .instance()
        .get(&DataKey::ProtocolStats)
        .unwrap_or_default();
    let metrics: ProtocolMetrics = env
        .storage()
        .instance()
        .get(&DataKey::ProtocolMetrics)
        .unwrap_or_default();
    ProtocolCounters {
        total_subjects_scored: stats.total_subjects_scored.max(metrics.total_borrowers),
        total_volume_scored: metrics.total_volume_scored,
        total_repayments_recorded: stats
            .total_repayments_recorded
            .max(metrics.total_repayments_count),
    }
}

fn save_protocol_counters(env: &Env, counters: &ProtocolCounters) {
    env.storage()
        .instance()
        .set(&DataKey::ProtocolCounters, counters);
}

fn load_protocol_stats(env: &Env) -> ProtocolStats {
    let counters = load_protocol_counters(env);
    ProtocolStats {
        total_subjects_scored: counters.total_subjects_scored,
        total_repayments_recorded: counters.total_repayments_recorded,
    }
}

fn load_protocol_metrics(env: &Env) -> ProtocolMetrics {
    let counters = load_protocol_counters(env);
    ProtocolMetrics {
        total_volume_scored: counters.total_volume_scored,
        total_borrowers: counters.total_subjects_scored,
        total_repayments_count: counters.total_repayments_recorded,
    }
}

/// Default VC type weight (1x) for unregistered credential types.
const DEFAULT_VC_WEIGHT: u32 = 100;

/// Read a credential type's weight from persistent storage, falling back to
/// the legacy instance-storage location on pre-v3 deployments. Instance
/// keys cannot be enumerated, so legacy weights cannot be bulk-migrated;
/// they are promoted lazily by [`load_vc_weight_and_promote`] on write
/// paths and overwritten in place by `set_vc_type_weight`.
fn load_vc_weight(env: &Env, credential_type: &CredentialType) -> u32 {
    let key = DataKey::VcWeight(credential_type.clone());
    if let Some(weight) = env.storage().persistent().get::<_, u32>(&key) {
        return weight;
    }
    env.storage()
        .instance()
        .get(&key)
        .unwrap_or(DEFAULT_VC_WEIGHT)
}

/// [`load_vc_weight`] for write paths: a legacy instance-storage entry is
/// copied to persistent storage (with TTL extension) and removed from the
/// instance entry, so each type migrates the first time it is scored.
fn load_vc_weight_and_promote(env: &Env, credential_type: &CredentialType) -> u32 {
    let key = DataKey::VcWeight(credential_type.clone());
    if let Some(weight) = env.storage().persistent().get::<_, u32>(&key) {
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        return weight;
    }
    match env.storage().instance().get::<_, u32>(&key) {
        Some(weight) => {
            env.storage().persistent().set(&key, &weight);
            env.storage()
                .persistent()
                .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            env.storage().instance().remove(&key);
            weight
        }
        None => DEFAULT_VC_WEIGHT,
    }
}

fn load_dispute_stats(env: &Env) -> DisputeStats {
    env.storage()
        .instance()
        .get(&DataKey::DisputeCounts)
        .unwrap_or_default()
}

fn save_dispute_stats(env: &Env, stats: &DisputeStats) {
    env.storage().instance().set(&DataKey::DisputeCounts, stats);
}

fn bump_dispute_stats_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_BUMP_THRESHOLD, DISPUTE_RECORD_TTL_LEDGERS);
}

/// Extend the instance entry TTL when it falls below
/// `INSTANCE_BUMP_THRESHOLD`, restoring it to `INSTANCE_BUMP_AMOUNT` ledgers
/// from the current ledger. The instance entry holds `Admin`, `Config`,
/// `IdentityOracleId`, `GovernanceId` and the other singletons, so letting it
/// archive would brick the oracle even while persistent entries survive.
fn extend_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
}

/// Require authorization from the stored admin (matching `maintain_storage`
/// in `identity-oracle` and `revocation-registry`). Returns
/// `NotAuthorized` before initialization instead of panicking.
fn require_admin(env: &Env) -> Result<Address, CreditOracleError> {
    let admin: Address = env
        .storage()
        .instance()
        .get(&DataKey::Admin)
        .ok_or(CreditOracleError::NotAuthorized)?;
    admin.require_auth();
    Ok(admin)
}

/// Record a subject's first score computation in the unified counters:
/// one subject/borrower increment plus their scored volume, in a single
/// load/save instead of the two duplicated counter writes this replaces.
fn record_first_score(env: &Env, volume: i128) {
    let mut counters = load_protocol_counters(env);
    counters.total_subjects_scored = counters
        .total_subjects_scored
        .checked_add(1)
        .expect("total_subjects_scored overflow");
    if volume > 0 {
        counters.total_volume_scored = counters.total_volume_scored.saturating_add(volume);
    }
    save_protocol_counters(env, &counters);
}

fn append_score_history(env: &Env, subject: &Address, score: u32) {
    let history_key = DataKey::ScoreHistory(subject.clone());
    let mut history: Vec<HistoricalScore> = env
        .storage()
        .persistent()
        .get(&history_key)
        .unwrap_or(Vec::new(env));

    while history.len() >= MAX_SCORE_HISTORY {
        history.remove(0);
    }

    history.push_back(HistoricalScore {
        score,
        computed_at_ledger: env.ledger().sequence(),
        computed_at_timestamp: env.ledger().timestamp(),
    });
    env.storage().persistent().set(&history_key, &history);
    env.storage()
        .persistent()
        .extend_ttl(&history_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
}

/// Read the recency decay configuration from instance storage (issue #530).
///
/// Every key is optional: a contract deployed before #530 (or one whose admin
/// never called `set_recency_decay`) reads back `enabled: false` plus the
/// documented defaults, which keeps `compute_score` backward compatible with
/// no storage migration.
fn load_recency_config(env: &Env) -> RecencyDecayConfig {
    RecencyDecayConfig {
        enabled: env
            .storage()
            .instance()
            .get(&DataKey::RecencyDecayEnabled)
            .unwrap_or(false),
        decay_bps_per_day: env
            .storage()
            .instance()
            .get(&DataKey::DecayBpsPerDay)
            .unwrap_or(DEFAULT_DECAY_BPS_PER_DAY),
        min_recency_bps: env
            .storage()
            .instance()
            .get(&DataKey::MinRecencyBps)
            .unwrap_or(DEFAULT_MIN_RECENCY_BPS),
        decay_floor_score: env
            .storage()
            .instance()
            .get(&DataKey::DecayFloorScore)
            .unwrap_or(DEFAULT_DECAY_FLOOR_SCORE),
    }
}

fn ensure_not_paused(env: &Env) -> Result<(), CreditOracleError> {
    if env
        .storage()
        .instance()
        .get(&DataKey::Paused)
        .unwrap_or(false)
    {
        Err(CreditOracleError::ContractPaused)
    } else {
        Ok(())
    }
}

/// Load the stored admin address, or `NotInitialized` before `initialize`
/// has run (issue #1329: typed error instead of an `expect` panic).
fn load_admin(env: &Env) -> Result<Address, CreditOracleError> {
    env.storage()
        .instance()
        .get(&DataKey::Admin)
        .ok_or(CreditOracleError::NotInitialized)
}

/// Verify `admin` is the stored admin without authenticating it yet.
///
/// Split from [`require_admin`] for the few entrypoints that historically
/// validated their other arguments between the admin-identity check and
/// `require_auth()`; they call this, validate, then `admin.require_auth()`
/// themselves so the observable error ordering is unchanged.
fn check_admin(env: &Env, admin: &Address) -> Result<Address, CreditOracleError> {
    let stored_admin = load_admin(env)?;
    if admin != &stored_admin {
        return Err(CreditOracleError::NotAuthorized);
    }
    Ok(stored_admin)
}

/// Canonical admin-auth pattern for entrypoints that take an explicit
/// `admin: Address` parameter (issue #1329, mirroring the identity-oracle's
/// `require_admin`): `NotInitialized` if no admin is stored,
/// `NotAuthorized` if `admin` is not the stored admin, then
/// `admin.require_auth()` so Soroban validates the invoker's signature.
/// The mismatch check deliberately runs before `require_auth()`, exactly
/// as the inline code this replaces did.
fn require_admin(env: &Env, admin: &Address) -> Result<Address, CreditOracleError> {
    let stored_admin = check_admin(env, admin)?;
    admin.require_auth();
    Ok(stored_admin)
}

/// Admin-auth pattern for entrypoints with no `admin` parameter: load the
/// stored admin (`NotInitialized` if unset) and `require_auth()` on it.
fn require_stored_admin(env: &Env) -> Result<Address, CreditOracleError> {
    let admin = load_admin(env)?;
    admin.require_auth();
    Ok(admin)
}

/// Currently-active feeders: `FeedersIndex` filtered against the
/// `TrustedFeeder` tombstone flags, in registration order. This is the
/// single definition behind `list_feeders`, `get_feeder_count`, and
/// `get_feeders_paginated`, so the three views can never disagree.
fn active_feeders(env: &Env) -> Vec<Address> {
    let feeders: Vec<Address> = env
        .storage()
        .persistent()
        .get(&DataKey::FeedersIndex)
        .unwrap_or(Vec::new(env));

    let mut active = Vec::new(env);
    for feeder in feeders.iter() {
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedFeeder(feeder.clone()))
            .unwrap_or(false);
        if is_trusted {
            active.push_back(feeder);
        }
    }
    active
}

/// Currently-active lenders: `LendersIndex` filtered against the
/// `TrustedLender` tombstone flags, in registration order. Single
/// definition behind `list_lenders`, `get_lender_count`, and
/// `get_lenders_paginated`.
fn active_lenders(env: &Env) -> Vec<Address> {
    let lenders: Vec<Address> = env
        .storage()
        .persistent()
        .get(&DataKey::LendersIndex)
        .unwrap_or(Vec::new(env));

    let mut active = Vec::new(env);
    for lender in lenders.iter() {
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedLender(lender.clone()))
            .unwrap_or(false);
        if is_trusted {
            active.push_back(lender);
        }
    }
    active
}

/// Slice one page out of an already-filtered active list: entries
/// `[start_index, start_index + min(limit, max_limit))`, empty when
/// `start_index` is at or beyond the end.
///
/// Unlike the identity-oracle (which stores issuers in per-index entries
/// and reads only the requested page), feeder/lender indexes here are a
/// single append-only `Vec` with tombstone flags, so the active set must
/// be materialised by scanning the index before slicing; pagination
/// bounds the *returned* vector, not the scan. Filtering before slicing
/// keeps pages, `get_*_count`, and the deprecated `list_*` views mutually
/// consistent: concatenating all pages yields exactly `list_*`.
fn paginate_addresses(
    env: &Env,
    active: &Vec<Address>,
    start_index: u32,
    limit: u32,
    max_limit: u32,
) -> Vec<Address> {
    let bounded_limit = limit.min(max_limit);
    let mut result = Vec::new(env);
    if start_index < active.len() {
        let end_index = start_index.saturating_add(bounded_limit).min(active.len());
        for i in start_index..end_index {
            result.push_back(active.get(i).unwrap());
        }
    }
    result
}

fn increment_repayments_recorded(env: &Env, count: u64) {
    let mut counters = load_protocol_counters(env);
    counters.total_repayments_recorded = counters
        .total_repayments_recorded
        .checked_add(count)
        .expect("total_repayments_recorded overflow");
    save_protocol_counters(env, &counters);
}

fn apply_repayment(env: &Env, entry: &RepaymentEntry, storage_version: u32) {
    let key = DataKey::RepaymentRecord(entry.subject.clone());
    if storage_version < 2 {
        let mut record: RepaymentRecordV1 =
            env.storage()
                .persistent()
                .get(&key)
                .unwrap_or(RepaymentRecordV1 {
                    on_time_count: 0,
                    total_count: 0,
                });
        if entry.on_time {
            record.on_time_count = record.on_time_count.saturating_add(1);
        }
        record.total_count = record.total_count.saturating_add(1);
        env.storage().persistent().set(&key, &record);
    } else {
        let mut record: RepaymentRecord =
            env.storage()
                .persistent()
                .get(&key)
                .unwrap_or(RepaymentRecord {
                    on_time_count: 0,
                    total_count: 0,
                    total_repaid: 0,
                });
        if entry.on_time {
            record.on_time_count = record.on_time_count.saturating_add(1);
        }
        record.total_count = record.total_count.saturating_add(1);
        record.total_repaid = record.total_repaid.saturating_add(entry.amount);
        env.storage().persistent().set(&key, &record);
    }

    env.storage()
        .persistent()
        .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
}

#[contractimpl]
impl CreditOracle {
    /// Initialize the contract with admin and default scoring weights
    pub fn initialize(env: Env, admin: Address) -> Result<(), CreditOracleError> {
        if env.storage().instance().has(&DataKey::Admin) {
            return Err(CreditOracleError::AlreadyInitialized);
        }
        admin.require_auth();

        env.storage().instance().set(&DataKey::Admin, &admin);

        let default_weights = ScoringWeights {
            vc_weight: 40,
            tx_weight: 30,
            repayment_weight: 30,
        };
        env.storage()
            .instance()
            .set(&DataKey::Config, &default_weights);
        env.storage().instance().set(
            &DataKey::ComputeCooldownLedgers,
            &DEFAULT_COMPUTE_COOLDOWN_LEDGERS,
        );
        // New deployments start at storage layout V3 â€” no migration needed.
        env.storage()
            .instance()
            .set(&DataKey::StorageVersion, &3u32);
        save_dispute_stats(&env, &DisputeStats::default());
        // Keep the instance entry (Admin, Config, singletons) from archiving
        // after the default instance TTL window.
        extend_instance_ttl(&env);
        env.events()
            .publish((Symbol::new(&env, "Initialized"),), admin.clone());
        Ok(())
    }

    /// Admin-only maintenance: extend instance storage TTL so critical
    /// configuration (`Admin`, `Config`, `IdentityOracleId`, `GovernanceId`,
    /// protocol counters, `StorageVersion`) does not archive on an idle
    /// contract with no dispute activity to bump it.
    ///
    /// Auth: admin only — verified via `require_admin`, matching
    /// `identity-oracle` and `revocation-registry`.
    pub fn maintain_storage(env: Env) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        require_admin(&env)?;
        extend_instance_ttl(&env);
        Ok(())
    }

    /// Return the number of ledgers a subject must wait between score computations.
    pub fn get_compute_cooldown_ledgers(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&DataKey::ComputeCooldownLedgers)
            .unwrap_or(DEFAULT_COMPUTE_COOLDOWN_LEDGERS)
    }

    /// Update the compute-score cooldown. Admin only.
    ///
    /// `ledgers` must be in `1..=86_400`, allowing up to approximately five days.
    pub fn set_compute_cooldown_ledgers(
        env: Env,
        admin: Address,
        ledgers: u32,
    ) -> Result<(), CreditOracleError> {
        check_admin(&env, &admin)?;
        if ledgers == 0 || ledgers > MAX_COMPUTE_COOLDOWN_LEDGERS {
            return Err(CreditOracleError::InvalidComputeCooldown);
        }
        admin.require_auth();
        env.storage()
            .instance()
            .set(&DataKey::ComputeCooldownLedgers, &ledgers);
        extend_instance_ttl(&env);
        env.events()
            .publish((Symbol::new(&env, "CooldownUpdated"),), ledgers);
        Ok(())
    }

    /// Register a trusted feeder address.
    ///
    /// `FeedersIndex` is append-only: the address is pushed only when it is
    /// not already in the index, so a deregister â†’ re-register cycle never
    /// duplicates the entry. The flag key is then set to `true`, which both
    /// activates a fresh registration and clears a deregistration tombstone.
    ///
    /// Auth: admin only.
    pub fn register_feeder(
        env: Env,
        admin: Address,
        feeder: Address,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;

        let index_key = DataKey::FeedersIndex;
        let feeders: Vec<Address> = env
            .storage()
            .persistent()
            .get(&index_key)
            .unwrap_or(Vec::new(&env));

        // Append-only dedup: check index membership rather than flag-key
        // presence. A tombstoned (deregistered) feeder still has its flag key,
        // and a long-dormant flag can outlive â€” or predecease â€” its index
        // entry as the two keys' TTLs are bumped independently, so `has()` on
        // the flag is not a reliable "already indexed" test.
        let mut already_indexed = false;
        for addr in feeders.iter() {
            if addr == feeder {
                already_indexed = true;
                break;
            }
        }
        if !already_indexed {
            let mut feeders = feeders;
            feeders.push_back(feeder.clone());
            env.storage().persistent().set(&index_key, &feeders);
        }
        env.storage()
            .persistent()
            .extend_ttl(&index_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        let feeder_key = DataKey::TrustedFeeder(feeder.clone());
        env.storage().persistent().set(&feeder_key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&feeder_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        extend_instance_ttl(&env);
        env.events().publish((symbol_short!("FdrReg"),), feeder);
        Ok(())
    }

    /// Deregister a trusted feeder address.
    ///
    /// Tombstones `TrustedFeeder` (sets it to `false`) instead of removing
    /// the key, and leaves `FeedersIndex` untouched, so deregistration is a
    /// single storage write instead of an O(n) scan + rewrite. The index
    /// stays append-only; `list_feeders` returns the currently-active set by
    /// filtering it against the flag.
    ///
    /// Auth: admin only.
    pub fn deregister_feeder(
        env: Env,
        admin: Address,
        feeder: Address,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;

        let feeder_key = DataKey::TrustedFeeder(feeder.clone());
        env.storage().persistent().set(&feeder_key, &false);
        env.storage()
            .persistent()
            .extend_ttl(&feeder_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        env.events().publish((symbol_short!("FdrDeReg"),), feeder);
        Ok(())
    }

    /// Register a trusted lender address.
    ///
    /// `LendersIndex` is append-only: the address is pushed only when it is
    /// not already in the index, so a deregister â†’ re-register cycle never
    /// duplicates the entry. The flag key is then set to `true`, which both
    /// activates a fresh registration and clears a deregistration tombstone.
    ///
    /// Auth: admin only.
    pub fn register_lender(
        env: Env,
        admin: Address,
        lender: Address,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;

        let index_key = DataKey::LendersIndex;
        let lenders: Vec<Address> = env
            .storage()
            .persistent()
            .get(&index_key)
            .unwrap_or(Vec::new(&env));

        // Append-only dedup â€” see `register_feeder` for why index membership,
        // not flag-key presence, is the reliable "already indexed" test.
        let mut already_indexed = false;
        for addr in lenders.iter() {
            if addr == lender {
                already_indexed = true;
                break;
            }
        }
        if !already_indexed {
            let mut lenders = lenders;
            lenders.push_back(lender.clone());
            env.storage().persistent().set(&index_key, &lenders);
        }
        env.storage()
            .persistent()
            .extend_ttl(&index_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        let lender_key = DataKey::TrustedLender(lender.clone());
        env.storage().persistent().set(&lender_key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&lender_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        extend_instance_ttl(&env);
        env.events().publish((symbol_short!("LndReg"),), lender);
        Ok(())
    }

    /// Deregister a trusted lender address.
    ///
    /// Tombstones `TrustedLender` (sets it to `false`) instead of removing
    /// the key, and leaves `LendersIndex` untouched, so deregistration is a
    /// single storage write instead of an O(n) scan + rewrite. The index
    /// stays append-only; `list_lenders` returns the currently-active set by
    /// filtering it against the flag.
    ///
    /// Auth: admin only.
    pub fn deregister_lender(
        env: Env,
        admin: Address,
        lender: Address,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;

        let lender_key = DataKey::TrustedLender(lender.clone());
        env.storage().persistent().set(&lender_key, &false);
        env.storage()
            .persistent()
            .extend_ttl(&lender_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        env.events().publish((symbol_short!("LndDeReg"),), lender);
        Ok(())
    }

    /// Update transaction statistics for a user
    /// Pause all writes on the contract.
    ///
    /// Auth: admin only.
    pub fn pause(env: Env, admin: Address) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;
        env.storage().instance().set(&DataKey::Paused, &true);
        env.events().publish((symbol_short!("Paused"),), ());
        Ok(())
    }

    /// Resume the contract and allow writes again.
    ///
    /// Auth: admin only.
    pub fn unpause(env: Env, admin: Address) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;
        env.storage().instance().set(&DataKey::Paused, &false);
        env.events().publish((symbol_short!("Unpaused"),), ());
        Ok(())
    }

    /// Returns true if the contract is paused.
    pub fn is_paused(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::Paused)
            .unwrap_or(false)
    }

    pub fn update_tx_stats(
        env: Env,
        feeder: Address,
        subject: Address,
        stats: TxStats,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        feeder.require_auth();
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedFeeder(feeder.clone()))
            .unwrap_or(false);
        if !is_trusted {
            return Err(CreditOracleError::FeederNotRegistered);
        }
        if stats.volume_30d < 0 {
            return Err(CreditOracleError::InvalidAmount);
        }
        env.storage()
            .persistent()
            .set(&DataKey::TxStats(subject.clone()), &stats);
        env.storage().persistent().extend_ttl(
            &DataKey::TxStats(subject.clone()),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        env.events().publish(
            (Symbol::new(&env, "TxStatsUpdated"), subject, feeder),
            (
                stats.volume_30d,
                stats.tx_count_30d,
                stats.avg_counterparties,
            ),
        );
        Ok(())
    }

    /// Update transaction statistics for multiple subjects in a single atomic invocation.
    ///
    /// Feeder authorization is checked once at the entrypoint. Enforces a maximum
    /// batch size of `MAX_BATCH_SIZE` (50 entries) and updates persistent storage
    /// and TTL for all subjects. Emits one `TxStatsUpdated` event per entry with
    /// the same topic/payload schema as `update_tx_stats`, so indexers need only
    /// one parser for both entrypoints.
    pub fn batch_update_tx_stats(
        env: Env,
        feeder: Address,
        entries: Vec<SubjectTxStatsEntry>,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        feeder.require_auth();
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedFeeder(feeder.clone()))
            .unwrap_or(false);
        if !is_trusted {
            return Err(CreditOracleError::FeederNotRegistered);
        }
        if entries.len() > MAX_BATCH_SIZE {
            return Err(CreditOracleError::BatchTooLarge);
        }
        // Validate every entry before writing any of them, so one negative
        // volume rejects the whole batch (mirrors `batch_record_repayments`).
        for entry in entries.iter() {
            if entry.stats.volume_30d < 0 {
                return Err(CreditOracleError::InvalidAmount);
            }
        }
        for entry in entries.iter() {
            let key = DataKey::TxStats(entry.subject.clone());
            env.storage().persistent().set(&key, &entry.stats);
            env.storage()
                .persistent()
                .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            env.events().publish(
                (
                    Symbol::new(&env, "TxStatsUpdated"),
                    entry.subject.clone(),
                    feeder.clone(),
                ),
                (
                    entry.stats.volume_30d,
                    entry.stats.tx_count_30d,
                    entry.stats.avg_counterparties,
                ),
            );
        }
        Ok(())
    }

    /// Record a repayment event for a user
    pub fn record_repayment(
        env: Env,
        lender: Address,
        subject: Address,
        amount: i128,
        on_time: bool,
    ) -> Result<(), CreditOracleError> {
        if amount <= 0 {
            return Err(CreditOracleError::InvalidAmount);
        }
        ensure_not_paused(&env)?;
        lender.require_auth();
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedLender(lender.clone()))
            .unwrap_or(false);
        if !is_trusted {
            return Err(CreditOracleError::LenderNotRegistered);
        }
        let current_version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::StorageVersion)
            .unwrap_or(1);

        apply_repayment(
            &env,
            &RepaymentEntry {
                subject: subject.clone(),
                amount,
                on_time,
            },
            current_version,
        );
        env.events().publish(
            (Symbol::new(&env, "RepaymentRecorded"), subject, lender),
            (amount, on_time),
        );
        increment_repayments_recorded(&env, 1);
        Ok(())
    }

    /// Record repayments for multiple subjects in one authorized invocation.
    ///
    /// Validates all amounts before writing, and enforces a maximum batch size
    /// of `MAX_BATCH_SIZE` (50 entries). Emits one `RepaymentRecorded` event per
    /// entry with the same topic/payload schema as `record_repayment`, so
    /// indexers need only one parser for both entrypoints.
    pub fn batch_record_repayments(
        env: Env,
        lender: Address,
        entries: Vec<RepaymentEntry>,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        lender.require_auth();
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedLender(lender.clone()))
            .unwrap_or(false);
        if !is_trusted {
            return Err(CreditOracleError::LenderNotRegistered);
        }
        if entries.len() > MAX_BATCH_SIZE {
            return Err(CreditOracleError::BatchTooLarge);
        }
        for entry in entries.iter() {
            if entry.amount <= 0 {
                return Err(CreditOracleError::InvalidAmount);
            }
        }

        let current_version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::StorageVersion)
            .unwrap_or(1);
        for entry in entries.iter() {
            apply_repayment(&env, &entry, current_version);
            env.events().publish(
                (
                    Symbol::new(&env, "RepaymentRecorded"),
                    entry.subject.clone(),
                    lender.clone(),
                ),
                (entry.amount, entry.on_time),
            );
        }
        if !entries.is_empty() {
            increment_repayments_recorded(&env, entries.len() as u64);
        }
        Ok(())
    }

    /// Migrate stored state to the latest layout.
    ///
    /// Call this once after upgrading the contract WASM. Pass every subject
    /// whose V1 (2-field) repayment history must be converted to the V2
    /// (3-field) layout. The v3 step additionally merges the legacy
    /// `ProtocolStats` / `ProtocolMetrics` counters into the unified
    /// `ProtocolCounters` entry and removes the legacy entries.
    /// `VcWeight` entries move from instance to persistent storage lazily
    /// (instance keys cannot be enumerated): reads fall back to the legacy
    /// location and write paths promote each type on first access.
    ///
    /// **Authentication:** only the current admin may call this function.
    pub fn migrate(env: Env, subjects: soroban_sdk::Vec<Address>) -> Result<(), CreditOracleError> {
        require_stored_admin(&env)?;

        for i in 0..subjects.len() {
            let subject = subjects.get(i).unwrap();
            let key = DataKey::RepaymentRecord(subject.clone());
            if let Some(v1) = env
                .storage()
                .persistent()
                .get::<DataKey, RepaymentRecordV1>(&key)
            {
                let v2 = RepaymentRecord {
                    on_time_count: v1.on_time_count,
                    total_count: v1.total_count,
                    total_repaid: 0,
                };
                env.storage().persistent().set(&key, &v2);
                env.storage()
                    .persistent()
                    .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            }
        }

        let version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::StorageVersion)
            .unwrap_or(1);
        if version < 3 {
            // Persist the merged counters (load merges the legacy pair when
            // no unified entry exists yet), then drop the legacy entries so
            // the duplicated writes cannot resume.
            let counters = load_protocol_counters(&env);
            save_protocol_counters(&env, &counters);
            env.storage().instance().remove(&DataKey::ProtocolStats);
            env.storage().instance().remove(&DataKey::ProtocolMetrics);
            env.storage()
                .instance()
                .set(&DataKey::StorageVersion, &3u32);
        }
        Ok(())
    }

    /// Cache VC count for a subject (feeder-only)
    ///
    /// Deprecated: prefer configuring the identity-oracle via
    /// `set_identity_oracle` so `compute_score` reads the live VC count
    /// cross-contract instead of this feeder-cached value.
    #[deprecated(note = "Use cross-contract lookup via set_identity_oracle instead")]
    pub fn set_vc_count(
        env: Env,
        feeder: Address,
        subject: Address,
        count: u32,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        feeder.require_auth();
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedFeeder(feeder.clone()))
            .unwrap_or(false);
        if !is_trusted {
            return Err(CreditOracleError::FeederNotRegistered);
        }

        // Emit deprecation warning if identity oracle is configured
        if env.storage().instance().has(&DataKey::IdentityOracleId) {
            env.events()
                .publish((symbol_short!("VcCntDep"),), (subject.clone(), count));
        }

        let key = DataKey::VcCount(subject);
        env.storage().persistent().set(&key, &count);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        Ok(())
    }

    /// Register a weight for a VC credential type.
    ///
    /// When `compute_score` processes a VC, its type weight (in basis points)
    /// determines how many score points that VC contributes:
    ///   `points = 20 Ã— weight / 100`
    /// Default weight for unregistered types (or VCs with no type) is 100 (1Ã—).
    ///
    /// Auth: admin only.
    pub fn set_vc_type_weight(
        env: Env,
        admin: Address,
        type_name: Symbol,
        weight: u32,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;
        let key = DataKey::VcWeight(type_name.clone());
        env.storage().persistent().set(&key, &weight);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        // Drop any legacy instance-storage entry for this type so the
        // instance entry stops carrying per-type weights.
        env.storage().instance().remove(&key);
        extend_instance_ttl(&env);
        env.events()
            .publish((symbol_short!("VcWtSet"),), (type_name, weight));
        Ok(())
    }

    /// Return the registered weight for a credential type (default 100).
    pub fn get_vc_type_weight(env: Env, type_name: Symbol) -> u32 {
        load_vc_weight(&env, &type_name)
    }

    /// Configure VC recency decay for the score's VC component (issue #530).
    ///
    /// When `enabled`, `compute_score` multiplies each credential's weighted
    /// points by
    ///   `max(min_recency_bps, 10_000 - age_days * decay_bps_per_day) / 10_000`
    /// where `age_days` derives from `IdentityVCRecord.anchored_at`. Decay therefore
    /// only applies on the cross-contract path, which requires
    /// `set_identity_oracle` to have been called - `anchored_at` is only
    /// available from `get_vc_details`.
    ///
    /// Decay is **opt-in**: the feature ships disabled, so existing deployments
    /// score identically until an admin turns it on. Disabling it again
    /// restores the previous behavior on the next `compute_score`.
    ///
    /// Suggested values from docs/vc-weighting-design.md: `decay_bps_per_day =
    /// 5` (0.05%/day), `min_recency_bps = 5_000` (50% floor), and a
    /// `decay_floor_score` of 300 (the base score).
    ///
    /// Auth: admin only.
    ///
    /// Errors with `InvalidRecencyConfig` when `min_recency_bps` exceeds
    /// `BPS_DENOMINATOR` or `decay_floor_score` exceeds `MAX_SCORE`.
    pub fn set_recency_decay(
        env: Env,
        admin: Address,
        enabled: bool,
        decay_bps_per_day: u32,
        min_recency_bps: u32,
        decay_floor_score: u32,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;
        if min_recency_bps > BPS_DENOMINATOR || decay_floor_score > MAX_SCORE {
            return Err(CreditOracleError::InvalidRecencyConfig);
        }

        env.storage()
            .instance()
            .set(&DataKey::RecencyDecayEnabled, &enabled);
        env.storage()
            .instance()
            .set(&DataKey::DecayBpsPerDay, &decay_bps_per_day);
        env.storage()
            .instance()
            .set(&DataKey::MinRecencyBps, &min_recency_bps);
        env.storage()
            .instance()
            .set(&DataKey::DecayFloorScore, &decay_floor_score);
        extend_instance_ttl(&env);

        env.events().publish(
            (symbol_short!("RecDecay"),),
            (
                enabled,
                decay_bps_per_day,
                min_recency_bps,
                decay_floor_score,
            ),
        );
        Ok(())
    }

    /// Return the current recency decay configuration (issue #530).
    ///
    /// Defaults to `enabled: false` with the documented suggested parameters
    /// when the admin has never called `set_recency_decay`.
    pub fn get_recency_decay(env: Env) -> RecencyDecayConfig {
        load_recency_config(&env)
    }

    /// Anchor a verifiable credential for a user with an optional type tag.
    ///
    /// The `vc_type` can later be looked up by `compute_score` to apply
    /// per-type weights.  Duplicate `vc_id`s are silently ignored (even at
    /// the cap).  A user's list is capped at `MAX_VC_LIST_SIZE` entries;
    /// anchoring a new `vc_id` beyond the cap is rejected.
    ///
    /// Auth: registered feeder.
    pub fn anchor_vc(
        env: Env,
        feeder: Address,
        user: Address,
        vc_id: BytesN<32>,
        vc_type: Option<Symbol>,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        feeder.require_auth();
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedFeeder(feeder.clone()))
            .unwrap_or(false);
        if !is_trusted {
            return Err(CreditOracleError::FeederNotRegistered);
        }
        let list_key = DataKey::VcList(user.clone());
        let mut list: Vec<VcEntry> = env
            .storage()
            .persistent()
            .get(&list_key)
            .unwrap_or(Vec::new(&env));
        for entry in list.iter() {
            if entry.vc_id == vc_id {
                return Ok(());
            }
        }
        if list.len() >= MAX_VC_LIST_SIZE {
            return Err(CreditOracleError::VCLimitReached);
        }
        list.push_back(VcEntry {
            vc_id,
            vc_type: vc_type.clone(),
        });
        env.storage().persistent().set(&list_key, &list);
        env.storage()
            .persistent()
            .extend_ttl(&list_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        env.events()
            .publish((symbol_short!("VcAnchCr"),), (user, vc_type));
        Ok(())
    }

    /// Return the stored VC list for a user.
    pub fn get_vc_list(env: Env, user: Address) -> Vec<VcEntry> {
        env.storage()
            .persistent()
            .get(&DataKey::VcList(user))
            .unwrap_or(Vec::new(&env))
    }

    /// Compute and store credit score for a user
    pub fn compute_score(env: Env, subject: Address) -> Result<u32, CreditOracleError> {
        ensure_not_paused(&env)?;
        // Reject if last computation was within the cooldown window
        Self::check_compute_cooldown(&env, &subject)?;

        let tx_stats: TxStats = env
            .storage()
            .persistent()
            .get(&DataKey::TxStats(subject.clone()))
            .unwrap_or(TxStats {
                volume_30d: 0,
                tx_count_30d: 0,
                avg_counterparties: 0,
            });

        let storage_version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::StorageVersion)
            .unwrap_or(1);

        let repayment: RepaymentRecord = if storage_version < 2 {
            // V1 layout: two-field struct. Convert to V2 with total_repaid = 0.
            let v1: RepaymentRecordV1 = env
                .storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject.clone()))
                .unwrap_or(RepaymentRecordV1 {
                    on_time_count: 0,
                    total_count: 0,
                });
            RepaymentRecord {
                on_time_count: v1.on_time_count,
                total_count: v1.total_count,
                total_repaid: 0,
            }
        } else {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject.clone()))
                .unwrap_or(RepaymentRecord {
                    on_time_count: 0,
                    total_count: 0,
                    total_repaid: 0,
                })
        };

        let mut vc_points: u32 = 0;
        let mut vc_count: u32 = 0;

        // Issue #530: recency decay is opt-in. `None` here means the multiplier
        // is never computed, so the per-VC arithmetic below is identical to the
        // pre-#530 code path.
        let recency_config = load_recency_config(&env);
        let decay_floor_score =
            if recency_config.enabled && env.storage().instance().has(&DataKey::IdentityOracleId) {
                recency_config.decay_floor_score
            } else {
                MIN_SCORE
            };
        let recency = if recency_config.enabled {
            Some(recency_config)
        } else {
            None
        };
        let now = env.ledger().timestamp();

        // Check if identity-oracle is configured
        if let Some(identity_oracle_id) = env
            .storage()
            .instance()
            .get::<_, Address>(&DataKey::IdentityOracleId)
        {
            let is_deactivated: bool = env.invoke_contract(
                &identity_oracle_id,
                &Symbol::new(&env, "is_deactivated"),
                soroban_sdk::vec![&env, subject.clone().into_val(&env)],
            );
            if is_deactivated {
                // Issue #1321: overwrite any stale stored score so
                // `get_score` reflects the drop to MIN_SCORE instead of a
                // pre-deactivation high score, and stamp
                // `computed_at_ledger` so the cooldown check at the top of
                // `compute_score` applies to subsequent calls (otherwise a
                // deactivated subject could append to `ScoreHistory` on
                // every ledger).
                let previous_score = env
                    .storage()
                    .persistent()
                    .get::<_, ScoreRecord>(&DataKey::Score(subject.clone()))
                    .map(|prev| prev.score);
                let score_key = DataKey::Score(subject.clone());
                env.storage().persistent().set(
                    &score_key,
                    &ScoreRecord {
                        score: MIN_SCORE,
                        last_updated: env.ledger().timestamp(),
                        vc_count: 0,
                        repayment_rate: 0,
                        tx_volume_30d: 0,
                        previous_score,
                        computed_at_ledger: env.ledger().sequence(),
                        stale: false,
                    },
                );
                env.storage()
                    .persistent()
                    .extend_ttl(&score_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
                append_score_history(&env, &subject, MIN_SCORE);
                env.events()
                    .publish((symbol_short!("Score"),), (subject.clone(), MIN_SCORE));
                return Ok(MIN_SCORE);
            }

            let identity_vcs = env.invoke_contract::<Vec<IdentityVCRecord>>(
                &identity_oracle_id,
                &Symbol::new(&env, "get_vc_details"),
                soroban_sdk::vec![&env, subject.clone().into_val(&env)],
            );

            for record in identity_vcs.iter() {
                // Issue #1325: `get_vc_details` already returns only active,
                // non-revoked VCs, so the per-VC `verify_vc` cross-contract call
                // is redundant and removed here.
                vc_count += 1;
                let vc_type = IdentityOracleClient::get_vc_credential_type(
                    &env,
                    &identity_oracle_id,
                    &subject,
                    &record.vc_hash,
                );
                let weight = load_vc_weight_and_promote(&env, &vc_type);
                let mut points = 20u32.saturating_mul(weight) / 100;
                // Issue #530: decay this credential by its age. `anchored_at` is
                // only reachable on this cross-contract path, which is why decay
                // requires a configured identity-oracle. Computed per VC inside
                // the loop, alongside the existing per-VC type-weight lookup.
                if let Some(ref cfg) = recency {
                    let recency_bps = recency_multiplier_bps(
                        record.anchored_at,
                        now,
                        cfg.decay_bps_per_day,
                        cfg.min_recency_bps,
                    );
                    points = apply_recency_bps(points, recency_bps);
                }
                vc_points = vc_points.saturating_add(points);
            }
        } else {
            // Compute weighted VC points from stored VC list
            let vc_list_key = DataKey::VcList(subject.clone());
            let vc_list: Vec<VcEntry> = env
                .storage()
                .persistent()
                .get(&vc_list_key)
                .unwrap_or(Vec::new(&env));

            if !vc_list.is_empty() {
                vc_count = vc_list.len();
                for entry in vc_list.iter() {
                    let weight = match entry.vc_type {
                        Some(ref t) => load_vc_weight_and_promote(&env, t),
                        None => DEFAULT_VC_WEIGHT,
                    };
                    vc_points = vc_points.saturating_add(20u32.saturating_mul(weight) / 100);
                }
            } else {
                // Fall back to cached VcCount
                vc_count = env
                    .storage()
                    .persistent()
                    .get(&DataKey::VcCount(subject.clone()))
                    .unwrap_or(0u32);
                vc_points = vc_count.saturating_mul(20).min(100);
            }
        }
        let vc_points = vc_points.min(100);

        let weights: ScoringWeights = env
            .storage()
            .instance()
            .get(&DataKey::Config)
            .ok_or(CreditOracleError::NotInitialized)?;

        let score = compute_score_pure(
            vc_points,
            tx_stats.volume_30d,
            tx_stats.avg_counterparties,
            repayment.on_time_count,
            repayment.total_count,
            repayment.total_repaid,
            weights.vc_weight,
            weights.tx_weight,
            weights.repayment_weight,
            decay_floor_score,
        );

        // Compute the repayment rate in basis points. The counters are u32, so
        // the product must be widened to u64: `on_time_count * 10000` overflows
        // u32 once a subject passes ~429k on-time repayments, which would panic
        // (overflow-checks are enabled) and permanently brick compute_score.
        let repayment_rate = (repayment.on_time_count as u64 * 10_000)
            .checked_div(repayment.total_count as u64)
            .unwrap_or(0) as u32;

        // Issue #1322: always rewrite the score record and extend its
        // persistent TTL, even when the tracked inputs are unchanged.
        // Skipping the write left `last_updated`/`computed_at_ledger`
        // frozen, so an expired or stale score could never become fresh
        // again (and its storage entry could be archived) unless one of
        // the tracked fields happened to change.
        let mut previous_score: Option<u32> = None;
        let mut is_first_computation = true;
        if let Some(prev) = env
            .storage()
            .persistent()
            .get::<_, ScoreRecord>(&DataKey::Score(subject.clone()))
        {
            // Preserve the recorded previous score on an unchanged-input
            // refresh; only a changed computation rolls it forward.
            previous_score = if prev.score == score
                && prev.vc_count == vc_count
                && prev.repayment_rate == repayment_rate
                && prev.tx_volume_30d == tx_stats.volume_30d
            {
                prev.previous_score
            } else {
                Some(prev.score)
            };
            is_first_computation = false;
        }

        if is_first_computation {
            record_first_score(&env, tx_stats.volume_30d);
        }
        let score_key = DataKey::Score(subject.clone());
        env.storage().persistent().set(
            &score_key,
            &ScoreRecord {
                score,
                last_updated: env.ledger().timestamp(),
                vc_count,
                repayment_rate,
                tx_volume_30d: tx_stats.volume_30d,
                previous_score,
                computed_at_ledger: env.ledger().sequence(),
                stale: false,
            },
        );
        env.storage()
            .persistent()
            .extend_ttl(&score_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        append_score_history(&env, &subject, score);

        env.events()
            .publish((symbol_short!("Score"),), (subject.clone(), score));

        Ok(score)
    }

    /// Check cooldown â€” reject if the last computation was within the cooldown window.
    fn check_compute_cooldown(env: &Env, subject: &Address) -> Result<(), CreditOracleError> {
        let cooldown: u32 = env
            .storage()
            .instance()
            .get(&DataKey::ComputeCooldownLedgers)
            .unwrap_or(0);

        if cooldown > 0 {
            if let Some(record) = env
                .storage()
                .persistent()
                .get::<_, ScoreRecord>(&DataKey::Score(subject.clone()))
            {
                let current_ledger = env.ledger().sequence();
                if current_ledger.saturating_sub(record.computed_at_ledger) < cooldown {
                    return Err(CreditOracleError::ComputeCooldownActive);
                }
            }
        }
        Ok(())
    }

    /// Get credit score for a user; returns None if score has not been computed yet.
    ///
    /// The returned `ScoreRecord` includes a `stale` flag computed
    /// at read time by comparing `computed_at_ledger` against the
    /// current ledger sequence. A score is considered stale when the
    /// ledger delta exceeds `STALE_LEDGER_AGE` (~30 days).
    ///
    /// When an identity-oracle is configured, the record is additionally
    /// marked stale if the subject's identity state changed *after* the score
    /// was computed (`computed_at_ledger` is older than the identity-oracle's
    /// `get_last_state_change_ledger`), so a cached score never outlives the
    /// on-chain identity data it was derived from.
    pub fn get_score(env: Env, subject: Address) -> Option<ScoreRecord> {
        let current_ledger = env.ledger().sequence();
        env.storage()
            .persistent()
            .get::<_, ScoreRecord>(&DataKey::Score(subject.clone()))
            .map(|mut record| {
                record.stale =
                    current_ledger.saturating_sub(record.computed_at_ledger) > STALE_LEDGER_AGE;
                if !record.stale {
                    if let Some(identity_oracle_id) = env
                        .storage()
                        .instance()
                        .get::<_, Address>(&DataKey::IdentityOracleId)
                    {
                        let last_state_change: Option<u32> = env
                            .try_invoke_contract::<Option<u32>, soroban_sdk::InvokeError>(
                                &identity_oracle_id,
                                &Symbol::new(&env, "get_last_state_change_ledger"),
                                soroban_sdk::vec![&env, subject.clone().into_val(&env)],
                            )
                            .ok()
                            .and_then(|res| res.ok())
                            .flatten();
                        if let Some(change_ledger) = last_state_change {
                            if record.computed_at_ledger < change_ledger {
                                record.stale = true;
                            }
                        }
                    }
                }
                record
            })
    }

    /// Hard-expiry check for lenders: `true` if `subject` has no score, or the
    /// stored score is older than `max_age_seconds`.
    ///
    /// Complements `get_score().stale` (a ledger-based freshness flag with a
    /// fixed window) with a caller-chosen wall-clock limit, e.g. `90 * 86_400`
    /// for "scores older than 90 days are invalid for loan origination".
    ///
    /// Age is `ledger timestamp - ScoreRecord.last_updated` in seconds. The
    /// score expires strictly *after* `max_age_seconds`: a score exactly that
    /// old is still fresh, and `max_age_seconds = 0` accepts only a score
    /// written at the current ledger timestamp. Reads storage only (no
    /// cross-contract calls) and does not mutate state.
    pub fn is_score_expired(env: Env, subject: Address, max_age_seconds: u64) -> bool {
        match env
            .storage()
            .persistent()
            .get::<_, ScoreRecord>(&DataKey::Score(subject))
        {
            None => true,
            Some(record) => is_age_expired(
                record.last_updated,
                env.ledger().timestamp(),
                max_age_seconds,
            ),
        }
    }

    /// Return the most recent score computations for a user, oldest first.
    pub fn get_score_history(env: Env, subject: Address) -> Vec<HistoricalScore> {
        env.storage()
            .persistent()
            .get(&DataKey::ScoreHistory(subject))
            .unwrap_or(Vec::new(&env))
    }

    /// Propose new scoring weights with timelock
    /// Propose new scoring weights with timelock
    pub fn propose_weights(env: Env, weights: ScoringWeights) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        if !weights.is_valid() {
            return Err(CreditOracleError::InvalidWeights);
        }
        require_stored_admin(&env)?;

        // Checked so a ledger sequence near `u32::MAX` yields a typed
        // error instead of an overflow panic.
        let effective_ledger = env
            .ledger()
            .sequence()
            .checked_add(TIMELOCK_LEDGERS)
            .ok_or(CreditOracleError::LedgerSequenceOverflow)?;

        env.storage()
            .instance()
            .set(&DataKey::PendingWeights, &weights);
        env.storage()
            .instance()
            .set(&DataKey::PendingWeightsEffectiveLedger, &effective_ledger);
        extend_instance_ttl(&env);

        env.events().publish(
            (symbol_short!("WtProp"),),
            (
                weights.vc_weight,
                weights.tx_weight,
                weights.repayment_weight,
                effective_ledger,
            ),
        );
        Ok(())
    }

    /// Apply pending weights after timelock expires
    ///
    /// Returns a typed error instead of panicking so callers (governance
    /// tooling, scripts, cross-contract relays) can distinguish calling too
    /// early (`TimelockNotExpired`) from nothing being queued
    /// (`NoPendingWeights`).
    pub fn apply_weights(env: Env) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        let effective_ledger: u32 = env
            .storage()
            .instance()
            .get(&DataKey::PendingWeightsEffectiveLedger)
            .ok_or(CreditOracleError::NoPendingWeights)?;

        if env.ledger().sequence() < effective_ledger {
            return Err(CreditOracleError::TimelockNotExpired);
        }

        let weights: ScoringWeights = env
            .storage()
            .instance()
            .get(&DataKey::PendingWeights)
            .ok_or(CreditOracleError::NoPendingWeights)?;

        env.storage().instance().set(&DataKey::Config, &weights);

        env.storage().instance().remove(&DataKey::PendingWeights);
        env.storage()
            .instance()
            .remove(&DataKey::PendingWeightsEffectiveLedger);
        extend_instance_ttl(&env);

        env.events().publish(
            (symbol_short!("WtApply"),),
            (
                weights.vc_weight,
                weights.tx_weight,
                weights.repayment_weight,
            ),
        );

        Ok(())
    }

    /// Get current scoring weights
    pub fn get_scoring_weights(env: Env) -> Result<ScoringWeights, CreditOracleError> {
        env.storage()
            .instance()
            .get(&DataKey::Config)
            .ok_or(CreditOracleError::NotInitialized)
    }

    /// Set the identity-oracle contract ID for cross-contract VC count lookups.
    ///
    /// When configured, `compute_score` will call `get_active_vc_count` on the
    /// identity-oracle instead of reading the cached `VcCount` storage key.
    /// This enables live VC count resolution that automatically excludes revoked VCs.
    ///
    /// Emits an `IdentityOracleUpdated` event with the new identity oracle
    /// address so indexers and monitoring tools can detect configuration changes.
    ///
    /// Auth: admin only.
    pub fn set_identity_oracle(
        env: Env,
        admin: Address,
        identity_oracle_id: Address,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;
        if !validate_identity_oracle_ref(&env, &identity_oracle_id) {
            return Err(CreditOracleError::InvalidIdentityOracle);
        }
        env.storage()
            .instance()
            .set(&DataKey::IdentityOracleId, &identity_oracle_id);
        extend_instance_ttl(&env);
        env.events().publish(
            (Symbol::new(&env, "IdentityOracleUpdated"),),
            identity_oracle_id,
        );
        Ok(())
    }

    /// Returns the current admin address, or None if not initialized.
    pub fn get_admin(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::Admin)
    }

    /// Returns the configured identity oracle address.
    /// Returns `None` if cross-contract VC count lookup is not configured.
    pub fn get_identity_oracle(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::IdentityOracleId)
    }

    /// Returns the governance contract address, or `None` if no governance
    /// contract currently holds the admin role.
    ///
    /// Set when a contract address accepts the admin role through
    /// `accept_admin` (the governance contract does this in its
    /// `accept_oracle_admin`); cleared if an account address later accepts it.
    /// This is the reverse lookup of the governance contract's stored
    /// credit-oracle address.
    pub fn get_governance(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::GovernanceId)
    }

    /// Get pending weights (if any)
    pub fn get_pending_weights(env: Env) -> Option<PendingWeightsRecord> {
        let weights: Option<ScoringWeights> =
            env.storage().instance().get(&DataKey::PendingWeights);
        weights.map(|w| {
            let effective_ledger: u32 = env
                .storage()
                .instance()
                .get(&DataKey::PendingWeightsEffectiveLedger)
                .expect("effective ledger should exist if weights exist");
            PendingWeightsRecord {
                weights: w,
                effective_ledger,
            }
        })
    }

    /// Propose a new admin for the contract (first step of two-step admin transfer).
    /// The proposed admin must call `accept_admin` to complete the transfer.
    pub fn propose_new_admin(env: Env, new_admin: Address) -> Result<(), CreditOracleError> {
        require_stored_admin(&env)?;
        env.storage()
            .instance()
            .set(&DataKey::PendingAdmin, &new_admin);
        env.events().publish((symbol_short!("AdmProp"),), new_admin);
        Ok(())
    }

    /// Accept the admin role (second step of two-step admin transfer).
    /// Must be called by the address that was proposed via `propose_new_admin`.
    pub fn accept_admin(env: Env, new_admin: Address) -> Result<(), CreditOracleError> {
        new_admin.require_auth();
        let pending_admin: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingAdmin)
            .ok_or(CreditOracleError::NoPendingAdmin)?;
        if new_admin != pending_admin {
            return Err(CreditOracleError::NotAuthorized);
        }
        env.storage().instance().set(&DataKey::Admin, &new_admin);
        env.storage().instance().remove(&DataKey::PendingAdmin);
        // Issue #933: when a contract (the governance contract, via its
        // `accept_oracle_admin`) takes the admin role, record it so off-chain
        // tools can discover governance from this contract. An account address
        // is a human admin, not governance, so any stale entry is cleared and
        // `get_governance` never reports a non-contract address.
        if is_contract_address(&new_admin) {
            env.storage()
                .instance()
                .set(&DataKey::GovernanceId, &new_admin);
        } else {
            env.storage().instance().remove(&DataKey::GovernanceId);
        }
        env.events()
            .publish((symbol_short!("AdmAccept"),), new_admin);
        Ok(())
    }

    /// Upgrade the contract WASM in-place, preserving address and all stored state.
    ///
    /// Emits an `Upgrade` event carrying the new WASM hash, matching the
    /// identity-oracle and revocation-registry contracts.
    pub fn upgrade(
        env: Env,
        admin: Address,
        new_wasm_hash: BytesN<32>,
    ) -> Result<(), CreditOracleError> {
        let stored_admin: Address = env
            .storage()
            .instance()
            .get(&DataKey::Admin)
            .expect("not initialized");
        if admin != stored_admin {
            return Err(CreditOracleError::NotAuthorized);
        }
        admin.require_auth();
        env.deployer()
            .update_current_contract_wasm(new_wasm_hash.clone());
        env.events()
            .publish((symbol_short!("Upgrade"),), new_wasm_hash);
        Ok(())
    }

    /// Returns aggregate protocol-level counters.
    ///
    /// These counters are updated on every write operation and provide
    /// on-chain operational metrics without requiring an external indexer.
    pub fn get_protocol_stats(env: Env) -> ProtocolStats {
        load_protocol_stats(&env)
    }

    /// Returns live protocol-wide aggregate metrics (total volume scored, total unique borrowers, total repayments).
    pub fn get_protocol_metrics(env: Env) -> ProtocolMetrics {
        load_protocol_metrics(&env)
    }

    /// Returns aggregate dispute counts directly from instance storage.
    pub fn get_dispute_stats(env: Env) -> DisputeStats {
        load_dispute_stats(&env)
    }

    /// Returns the total number of currently registered (non-deregistered)
    /// feeders. Consistent with `get_feeders_paginated`: concatenating all
    /// pages yields exactly this many addresses.
    pub fn get_feeder_count(env: Env) -> u32 {
        active_feeders(&env).len()
    }

    /// Returns a paginated sub-slice of currently registered
    /// (non-deregistered) feeder addresses, in registration order.
    ///
    /// `start_index` is the zero-based offset into the *active* feeder
    /// list (deregistered tombstones are filtered out before slicing, so
    /// pages never contain gaps); `limit` is capped at
    /// `MAX_FEEDER_PAGE_LIMIT` (50). An out-of-range `start_index` returns
    /// an empty vector.
    pub fn get_feeders_paginated(env: Env, start_index: u32, limit: u32) -> Vec<Address> {
        paginate_addresses(
            &env,
            &active_feeders(&env),
            start_index,
            limit,
            MAX_FEEDER_PAGE_LIMIT,
        )
    }

    /// Returns all currently registered (non-deregistered) feeder addresses.
    ///
    /// `FeedersIndex` is append-only and holds every address ever
    /// registered, so each entry is filtered against its `TrustedFeeder`
    /// flag: only addresses whose flag is present and `true` are returned.
    /// A deregistered feeder's tombstone flag reads `false` and is excluded.
    ///
    /// Deprecated: the returned vector is unbounded; prefer
    /// `get_feeders_paginated` (with `get_feeder_count`) instead.
    #[deprecated(note = "use `get_feeders_paginated` instead")]
    pub fn list_feeders(env: Env) -> Vec<Address> {
        active_feeders(&env)
    }

    /// Return the number of ledgers a dispute may stay `Pending` before it can
    /// be expired. Defaults to [`DEFAULT_DISPUTE_TIMEOUT_LEDGERS`].
    pub fn get_dispute_timeout_ledgers(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&DataKey::DisputeTimeoutLedgers)
            .unwrap_or(DEFAULT_DISPUTE_TIMEOUT_LEDGERS)
    }

    /// Update the dispute review timeout. Admin only.
    ///
    /// `ledgers` must be greater than zero; `0` would let a dispute be expired
    /// in the same ledger it was filed.
    pub fn set_dispute_timeout_ledgers(
        env: Env,
        admin: Address,
        ledgers: u32,
    ) -> Result<(), CreditOracleError> {
        check_admin(&env, &admin)?;
        if ledgers == 0 {
            return Err(CreditOracleError::InvalidDisputeTimeout);
        }
        admin.require_auth();
        env.storage()
            .instance()
            .set(&DataKey::DisputeTimeoutLedgers, &ledgers);
        env.events()
            .publish((Symbol::new(&env, "DisputeTimeoutUpdated"),), ledgers);
        Ok(())
    }

    /// Expire a `Pending` dispute once its review timeout has elapsed.
    ///
    /// Callable by anyone. Expiration is a liveness fallback, not a ruling: the
    /// flagged input is left unchanged and no feeder re-sync is requested. The
    /// record's status becomes `Expired`, which clears the one-pending-dispute
    /// lock so the subject can file again.
    ///
    /// If the admin resolves the dispute first, this returns `DisputeNotFound`
    /// because the record is no longer pending. Any escrowed bond is refunded to
    /// the depositor. Emits a `DsptExpr` event.
    pub fn expire_dispute(
        env: Env,
        subject: Address,
        input_key: Symbol,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        let dispute_key = DataKey::Dispute(subject.clone(), input_key.clone());
        let mut record: DisputeRecord = env
            .storage()
            .persistent()
            .get(&dispute_key)
            .ok_or(CreditOracleError::DisputeNotFound)?;

        if record.status != DisputeStatus::Pending {
            return Err(CreditOracleError::DisputeNotFound);
        }

        let timeout = env
            .storage()
            .instance()
            .get(&DataKey::DisputeTimeoutLedgers)
            .unwrap_or(DEFAULT_DISPUTE_TIMEOUT_LEDGERS);

        if !is_dispute_expired(record.created_at_ledger, timeout, env.ledger().sequence()) {
            return Err(CreditOracleError::DisputeNotExpired);
        }

        // Refund any escrowed bond on liveness expiry (no ruling/forfeit).
        let bond_key = DataKey::DisputeBond(subject.clone(), input_key.clone());
        if let Some(bond) = env
            .storage()
            .persistent()
            .get::<_, DisputeBondRecord>(&bond_key)
        {
            // Checks-Effects-Interactions: remove the escrow record before
            // transferring tokens to prevent reentrancy drain (issue #1319).
            env.storage().persistent().remove(&bond_key);
            token::TokenClient::new(&env, &bond.token).transfer(
                &env.current_contract_address(),
                &bond.depositor,
                &bond.amount,
            );
        }

        record.status = DisputeStatus::Expired;
        env.storage().persistent().set(&dispute_key, &record);
        env.storage()
            .persistent()
            .extend_ttl(&dispute_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        let mut stats = load_dispute_stats(&env);
        stats.pending = stats
            .pending
            .checked_sub(1)
            .expect("pending dispute count underflow");
        save_dispute_stats(&env, &stats);
        bump_dispute_stats_ttl(&env);

        env.events()
            .publish((symbol_short!("DsptExpr"),), (subject, input_key));
        Ok(())
    }

    /// Set the dispute bond amount, denominated in the configured bond token.
    ///
    /// When non-zero, `flag_score_input` escrows this amount from the subject
    /// before recording the dispute. Accepted disputes refund the bond;
    /// rejected disputes forfeit it to the contract. Set to `0` to disable
    /// bonds entirely (the default).
    ///
    /// A positive amount requires `set_dispute_bond_token` to have configured a
    /// token contract first.
    ///
    /// Emits a `DisputeBondSet` event carrying the new amount (`0` disables
    /// bonds) so indexers can track the configuration.
    ///
    /// Auth: admin only.
    pub fn set_dispute_bond(
        env: Env,
        admin: Address,
        amount: i128,
    ) -> Result<(), CreditOracleError> {
        check_admin(&env, &admin)?;
        if amount < 0 {
            return Err(CreditOracleError::InvalidDisputeBondAmount);
        }
        if amount > 0 && !env.storage().instance().has(&DataKey::DisputeBondToken) {
            return Err(CreditOracleError::DisputeBondTokenNotConfigured);
        }
        admin.require_auth();
        env.storage()
            .instance()
            .set(&DataKey::DisputeBondAmount, &amount);
        env.events()
            .publish((Symbol::new(&env, "DisputeBondSet"),), amount);
        Ok(())
    }

    /// Return the configured dispute bond amount. `0` means bonds are disabled.
    pub fn get_dispute_bond(env: Env) -> i128 {
        env.storage()
            .instance()
            .get(&DataKey::DisputeBondAmount)
            .unwrap_or(0)
    }

    /// Configure the SEP-41 token contract used to collect dispute bonds.
    ///
    /// For XLM, pass the Stellar Asset Contract (SAC) address of the native
    /// asset. Changing the token does not affect bonds already escrowed for
    /// pending disputes, because each bond records the token it was paid in.
    ///
    /// Emits a `DisputeBondTokenSet` event carrying the new token address so
    /// indexers can track the configuration.
    ///
    /// Auth: admin only.
    pub fn set_dispute_bond_token(
        env: Env,
        admin: Address,
        token: Address,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;
        env.storage()
            .instance()
            .set(&DataKey::DisputeBondToken, &token);
        env.events()
            .publish((Symbol::new(&env, "DisputeBondTokenSet"),), token);
        Ok(())
    }

    /// Return the configured dispute bond token, if any.
    pub fn get_dispute_bond_token(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::DisputeBondToken)
    }

    /// Return the escrowed bond for a `(subject, input_key)` dispute, if paid.
    pub fn get_dispute_bond_record(
        env: Env,
        subject: Address,
        input_key: Symbol,
    ) -> Option<DisputeBondRecord> {
        env.storage()
            .persistent()
            .get(&DataKey::DisputeBond(subject, input_key))
    }

    /// Flag a specific score input as potentially incorrect.
    ///
    /// The subject authenticates themselves and names which of the three score
    /// inputs they believe is wrong (`tx_stats`, `repayment`, or `vc_count`),
    /// providing a free-text reason.
    ///
    /// Anti-griefing: only one `Pending` dispute per `(subject, input_key)` is
    /// allowed at a time.  Filing a second dispute for the same key while the
    /// first is still pending returns `DisputeAlreadyPending`.
    ///
    /// Emits a `DsptFild` event that off-chain feeders and admins can index
    /// to trigger a review workflow.
    pub fn flag_score_input(
        env: Env,
        subject: Address,
        input_key: Symbol,
        reason: String,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        subject.require_auth();

        // Validate input_key is one of the three recognised score inputs.
        let key_tx_stats = Symbol::new(&env, "tx_stats");
        let key_repayment = Symbol::new(&env, "repayment");
        let key_vc_count = Symbol::new(&env, "vc_count");
        if input_key != key_tx_stats && input_key != key_repayment && input_key != key_vc_count {
            return Err(CreditOracleError::InvalidInputKey);
        }

        if reason.len() > MAX_REASON_LEN {
            return Err(CreditOracleError::ReasonTooLong);
        }

        let dispute_key = DataKey::Dispute(subject.clone(), input_key.clone());

        // Reject if a Pending dispute already exists for this (subject, input_key).
        if let Some(existing) = env
            .storage()
            .persistent()
            .get::<_, DisputeRecord>(&dispute_key)
        {
            if existing.status == DisputeStatus::Pending {
                return Err(CreditOracleError::DisputeAlreadyPending);
            }
        }

        let bond_amount: i128 = env
            .storage()
            .instance()
            .get(&DataKey::DisputeBondAmount)
            .unwrap_or(0);
        let bond_token: Option<Address> = if bond_amount > 0 {
            Some(
                env.storage()
                    .instance()
                    .get(&DataKey::DisputeBondToken)
                    .ok_or(CreditOracleError::DisputeBondTokenNotConfigured)?,
            )
        } else {
            None
        };

        let record = DisputeRecord {
            subject: subject.clone(),
            input_key: input_key.clone(),
            reason,
            created_at_ledger: env.ledger().sequence(),
            status: DisputeStatus::Pending,
        };

        env.storage().persistent().set(&dispute_key, &record);
        env.storage()
            .persistent()
            .extend_ttl(
                &dispute_key,
                PERS_TTL_THRESHOLD,
                DISPUTE_RECORD_TTL_LEDGERS,
            );

        // Maintain a per-subject index of disputed keys for `list_disputes`.
        let index_key = DataKey::DisputeIndex(subject.clone());
        let mut disputed_keys: Vec<Symbol> = env
            .storage()
            .persistent()
            .get(&index_key)
            .unwrap_or(Vec::new(&env));

        let mut already_indexed = false;
        for i in 0..disputed_keys.len() {
            if disputed_keys.get(i).unwrap() == input_key {
                already_indexed = true;
                break;
            }
        }
        if !already_indexed {
            disputed_keys.push_back(input_key.clone());
            env.storage().persistent().set(&index_key, &disputed_keys);
            env.storage()
                .persistent()
                .extend_ttl(&index_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        }

        // Escrow the bond after the dispute is recorded so a reentrant token
        // contract cannot file the same dispute twice. A failed transfer panics
        // and reverts the whole invocation, including the stored record.
        if let Some(token_id) = bond_token {
            let bond_key = DataKey::DisputeBond(subject.clone(), input_key.clone());
            let bond = DisputeBondRecord {
                token: token_id.clone(),
                amount: bond_amount,
                depositor: subject.clone(),
            };
            env.storage().persistent().set(&bond_key, &bond);
            env.storage()
                .persistent()
                .extend_ttl(&bond_key, PERS_TTL_THRESHOLD, DISPUTE_RECORD_TTL_LEDGERS);
            token::TokenClient::new(&env, &token_id).transfer(
                &subject,
                &env.current_contract_address(),
                &bond_amount,
            );
        }

        let mut stats = load_dispute_stats(&env);
        stats.pending = stats
            .pending
            .checked_add(1)
            .expect("pending dispute count overflow");
        save_dispute_stats(&env, &stats);
        bump_dispute_stats_ttl(&env);

        env.events()
            .publish((symbol_short!("DsptFild"),), (subject, input_key));
        Ok(())
    }

    /// Resolve a pending dispute as admin.
    ///
    /// Pass `accepted = true` to mark the dispute `Resolved` â€” signalling to
    /// the off-chain feeder that the flagged input should be re-fetched and
    /// corrected.  Pass `accepted = false` to mark it `Rejected` (the input
    /// is deemed correct).  After resolution the subject may file a new
    /// dispute for the same key.
    ///
    /// Auth: admin only.
    pub fn resolve_dispute(
        env: Env,
        subject: Address,
        input_key: Symbol,
        accepted: bool,
    ) -> Result<(), CreditOracleError> {
        ensure_not_paused(&env)?;
        require_stored_admin(&env)?;

        let dispute_key = DataKey::Dispute(subject.clone(), input_key.clone());
        let mut record: DisputeRecord = env
            .storage()
            .persistent()
            .get(&dispute_key)
            .ok_or(CreditOracleError::DisputeNotFound)?;

        if record.status != DisputeStatus::Pending {
            return Err(CreditOracleError::DisputeNotFound);
        }

        record.status = if accepted {
            DisputeStatus::Resolved
        } else {
            DisputeStatus::Rejected
        };

        env.storage().persistent().set(&dispute_key, &record);
        env.storage()
            .persistent()
            .extend_ttl(&dispute_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

        // Settle any escrowed bond. Accepted disputes refund the depositor;
        // rejected disputes forfeit the bond to the contract. The escrow record
        // is removed either way so it can never be refunded twice.
        let bond_key = DataKey::DisputeBond(subject.clone(), input_key.clone());
        if let Some(bond) = env
            .storage()
            .persistent()
            .get::<_, DisputeBondRecord>(&bond_key)
        {
            // Checks-Effects-Interactions: remove the escrow record before
            // transferring tokens to prevent reentrancy drain (issue #1319).
            env.storage().persistent().remove(&bond_key);
            if accepted {
                token::TokenClient::new(&env, &bond.token).transfer(
                    &env.current_contract_address(),
                    &bond.depositor,
                    &bond.amount,
                );
            } else {
                // Forfeit the bond: track it per token so the admin can withdraw
                // it later via `withdraw_forfeited_bonds` (issue #1320).
                let forfeited_key = DataKey::ForfeitedBonds(bond.token.clone());
                let current: i128 = env
                    .storage()
                    .persistent()
                    .get(&forfeited_key)
                    .unwrap_or(0);
                env.storage().persistent().set(
                    &forfeited_key,
                    &(current.checked_add(bond.amount).expect("forfeited bonds overflow")),
                );
            }
        }

        let mut stats = load_dispute_stats(&env);
        stats.pending = stats
            .pending
            .checked_sub(1)
            .expect("pending dispute count underflow");
        if accepted {
            stats.accepted = stats
                .accepted
                .checked_add(1)
                .expect("accepted dispute count overflow");
        } else {
            stats.rejected = stats
                .rejected
                .checked_add(1)
                .expect("rejected dispute count overflow");
        }
        save_dispute_stats(&env, &stats);
        bump_dispute_stats_ttl(&env);

        if accepted {
            // DsptRslv signals feeders to re-fetch and correct the flagged input.
            env.events()
                .publish((symbol_short!("DsptRslv"),), (subject, input_key));
        } else {
            env.events()
                .publish((symbol_short!("DsptRjct"),), (subject, input_key));
        }
        Ok(())
    }

    /// Withdraw forfeited dispute bonds from the contract treasury.
    ///
    /// Only the contract admin may call this. The `amount` must be positive
    /// and must not exceed the forfeited balance for `token`. On success the
    /// forfeited balance is decremented, the tokens are transferred to
    /// `recipient`, and a `BondWithdrawn` event is emitted.
    ///
    /// Active escrowed bonds (pending disputes) can never be withdrawn through
    /// this entrypoint; only bonds already forfeited by a rejected dispute are
    /// eligible (issue #1320).
    pub fn withdraw_forfeited_bonds(
        env: Env,
        admin: Address,
        token: Address,
        recipient: Address,
        amount: i128,
    ) -> Result<(), CreditOracleError> {
        require_admin(&env, &admin)?;
        if amount <= 0 {
            return Err(CreditOracleError::ForfeitedBondAmountInvalid);
        }
        let forfeited_key = DataKey::ForfeitedBonds(token.clone());
        let current: i128 = env
            .storage()
            .persistent()
            .get(&forfeited_key)
            .unwrap_or(0);
        if amount > current {
            return Err(CreditOracleError::ForfeitedBondsInsufficient);
        }
        let remaining = current.checked_sub(amount).expect("subtraction checked above");
        if remaining == 0 {
            env.storage().persistent().remove(&forfeited_key);
        } else {
            env.storage().persistent().set(&forfeited_key, &remaining);
        }
        token::TokenClient::new(&env, &token).transfer(
            &env.current_contract_address(),
            &recipient,
            &amount,
        );
        env.events().publish(
            (Symbol::new(&env, "BondWithdrawn"),),
            (token, recipient, amount),
        );
        Ok(())
    }

    /// Get the dispute record for a `(subject, input_key)` pair.
    ///
    /// Returns `None` if no dispute has ever been filed for this pair.
    pub fn get_dispute(env: Env, subject: Address, input_key: Symbol) -> Option<DisputeRecord> {
        env.storage()
            .persistent()
            .get(&DataKey::Dispute(subject, input_key))
    }

    /// List all dispute records for a subject (one per input key, latest status).
    ///
    /// Returns an empty vec if the subject has never filed a dispute.
    pub fn list_disputes(env: Env, subject: Address) -> Vec<DisputeRecord> {
        let index_key = DataKey::DisputeIndex(subject.clone());
        let disputed_keys: Vec<Symbol> = env
            .storage()
            .persistent()
            .get(&index_key)
            .unwrap_or(Vec::new(&env));

        let mut records = Vec::new(&env);
        for i in 0..disputed_keys.len() {
            let key: Symbol = disputed_keys.get(i).unwrap();
            if let Some(record) = env
                .storage()
                .persistent()
                .get::<_, DisputeRecord>(&DataKey::Dispute(subject.clone(), key))
            {
                records.push_back(record);
            }
        }
        records
    }

    /// Returns the total number of currently registered (non-deregistered)
    /// lenders. Consistent with `get_lenders_paginated`: concatenating all
    /// pages yields exactly this many addresses.
    pub fn get_lender_count(env: Env) -> u32 {
        active_lenders(&env).len()
    }

    /// Returns a paginated sub-slice of currently registered
    /// (non-deregistered) lender addresses, in registration order.
    ///
    /// `start_index` is the zero-based offset into the *active* lender
    /// list (deregistered tombstones are filtered out before slicing, so
    /// pages never contain gaps); `limit` is capped at
    /// `MAX_LENDER_PAGE_LIMIT` (50). An out-of-range `start_index` returns
    /// an empty vector.
    pub fn get_lenders_paginated(env: Env, start_index: u32, limit: u32) -> Vec<Address> {
        paginate_addresses(
            &env,
            &active_lenders(&env),
            start_index,
            limit,
            MAX_LENDER_PAGE_LIMIT,
        )
    }

    /// Returns all currently registered (non-deregistered) lender addresses.
    ///
    /// `LendersIndex` is append-only and holds every address ever
    /// registered, so each entry is filtered against its `TrustedLender`
    /// flag: only addresses whose flag is present and `true` are returned.
    /// A deregistered lender's tombstone flag reads `false` and is excluded.
    ///
    /// Deprecated: the returned vector is unbounded; prefer
    /// `get_lenders_paginated` (with `get_lender_count`) instead.
    #[deprecated(note = "use `get_lenders_paginated` instead")]
    pub fn list_lenders(env: Env) -> Vec<Address> {
        active_lenders(&env)
    }
}

#[cfg(test)]
mod prop_tests;

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};
    use soroban_sdk::token::{StellarAssetClient, TokenClient};
    use soroban_sdk::TryIntoVal;

    #[test]
    fn test_scoring_spec_example_1_new_user_scores_300() {
        let score = compute_score_pure(0, 0, 0, 0, 0, 0, 40, 30, 30, MIN_SCORE);

        assert_eq!(score, 300);
    }

    #[test]
    fn test_compute_score_pure_applies_decay_floor_only_with_repayment_history() {
        let score_with_history = compute_score_pure(0, 0, 0, 0, 1, 0, 40, 30, 30, 600);
        assert_eq!(score_with_history, 600);

        let score_without_history = compute_score_pure(0, 0, 0, 0, 0, 0, 40, 30, 30, 600);
        assert_eq!(score_without_history, MIN_SCORE);
    }

    #[test]
    fn test_scoring_spec_example_2_moderate_scores_569() {
        let score = compute_score_pure(
            60,
            3_000_000_000,
            0,
            8,
            10,
            3_000_000_000,
            40,
            30,
            30,
            MIN_SCORE,
        );

        assert_eq!(score, 569);
    }

    #[test]
    fn test_scoring_spec_example_3_strong_scores_817() {
        let score = compute_score_pure(
            100,
            8_000_000_000,
            0,
            20,
            20,
            10_000_000_000,
            40,
            30,
            30,
            MIN_SCORE,
        );

        assert_eq!(score, 817);
    }

    #[test]
    fn test_scoring_spec_perfect_scores_850() {
        let score = compute_score_pure(
            100,
            10_000_000_000,
            100,
            20,
            20,
            10_000_000_000,
            40,
            30,
            30,
            MIN_SCORE,
        );

        assert_eq!(score, 850);
    }

    #[test]
    fn test_compute_score_pure_u32_max_counterparties_is_clamped_to_bonus_cap() {
        // counterparty_bonus = min(avg_counterparties / 5, 20); at 100 the cap is
        // already reached, so `u32::MAX` must yield exactly the same score.
        let at_cap = compute_score_pure(0, 0, 100, 0, 0, 0, 40, 30, 30, MIN_SCORE);
        let at_max = compute_score_pure(0, 0, u32::MAX, 0, 0, 0, 40, 30, 30, MIN_SCORE);

        assert_eq!(at_cap, at_max);
        assert!((MIN_SCORE..=MAX_SCORE).contains(&at_max));
    }

    #[test]
    fn test_compute_score_pure_u32_max_volume_30d_is_handled_without_overflow() {
        // volume_score = min(volume_30d / 1e8, 80). `u32::MAX` raw units is 42
        // units â€” below the 80-unit cap â€” so it must match the equivalent
        // explicit unit count, while `i128::MAX` saturates the cap at 80.
        let at_max = compute_score_pure(0, u32::MAX as i128, 0, 0, 0, 0, 40, 30, 30, MIN_SCORE);
        let at_units =
            compute_score_pure(0, 42 * 100_000_000i128, 0, 0, 0, 0, 40, 30, 30, MIN_SCORE);
        assert_eq!(at_max, at_units);

        let at_cap = compute_score_pure(0, 8_000_000_000i128, 0, 0, 0, 0, 40, 30, 30, MIN_SCORE);
        let at_i128_max = compute_score_pure(0, i128::MAX, 0, 0, 0, 0, 40, 30, 30, MIN_SCORE);
        assert_eq!(at_cap, at_i128_max);

        assert!((MIN_SCORE..=MAX_SCORE).contains(&at_max));
        assert!((MIN_SCORE..=MAX_SCORE).contains(&at_i128_max));
    }

    #[test]
    fn test_compute_score_pure_extreme_inputs_do_not_panic_and_clamp() {
        // Acceptance criteria: u32::MAX / i128::MAX inputs must not panic under
        // `overflow-checks = true` and must yield a score within [300, 850].
        let score = compute_score_pure(
            u32::MAX,
            i128::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            i128::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            MIN_SCORE,
        );

        assert!(
            (MIN_SCORE..=MAX_SCORE).contains(&score),
            "extreme inputs produced out-of-range score {}",
            score
        );
    }

    #[test]
    fn test_compute_score_pure_negative_and_zero_inputs_do_not_panic() {
        // i128::MIN volumes and a zero repayment divisor (no repayment history)
        // are the other malformed-edge shapes the scoring path must survive.
        let score = compute_score_pure(
            0,
            i128::MIN,
            0,
            u32::MAX,
            0,
            i128::MIN,
            40,
            30,
            30,
            MIN_SCORE,
        );

        assert!(
            (MIN_SCORE..=MAX_SCORE).contains(&score),
            "negative/zero inputs produced out-of-range score {}",
            score
        );
    }

    #[test]
    fn scoring_examples() {
        // Pins every "Example scores" row in README.md (and the worked
        // examples in docs/scoring-spec.md) to compute_score_pure so the
        // documentation can never drift from the implementation again.

        // Mirrors how compute_score derives vc_points (20 per VC, cap 100) and
        // the default weights (40/30/30).
        let row = |vcs: u32,
                   volume_xlm: u32,
                   repaid_xlm: u32,
                   counterparties: u32,
                   on_time: u32,
                   total: u32|
         -> u32 {
            compute_score_pure(
                vcs.saturating_mul(20).min(100),
                volume_xlm as i128 * 100_000_000,
                counterparties,
                on_time,
                total,
                repaid_xlm as i128 * 100_000_000,
                40,
                30,
                30,
                MIN_SCORE,
            )
        };

        // Established profile from the issue acceptance criteria:
        // 2 VCs, 20 XLM volume, 20 XLM repaid, 0 counterparties, 85% on-time.
        assert_eq!(row(2, 20, 20, 0, 17, 20), 503);

        // New user: 0 VCs, no volume, no repayment record.
        assert_eq!(row(0, 0, 0, 0, 0, 0), 300);
        // Early stage: 1 VC, 5 XLM volume/repaid, 0 counterparties, 70% on-time.
        assert_eq!(row(1, 5, 5, 0, 7, 10), 410);
        // Established: covered above.
        // Strong: 3 VCs, 50 XLM volume/repaid, 5 counterparties, 95% on-time.
        assert_eq!(row(3, 50, 50, 5, 19, 20), 630);
        // Exceptional: maxed VCs, volume, repaid, and counterparties, 100% on-time.
        assert_eq!(row(5, 100, 100, 100, 20, 20), 850);
    }

    #[test]
    fn test_default_weights_sum_to_100() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let w = client.get_scoring_weights();
        assert_eq!(w.vc_weight + w.tx_weight + w.repayment_weight, 100);
    }

    #[test]
    fn test_only_admin_can_register_feeder() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let non_admin = Address::generate(&env);
        let feeder = Address::generate(&env);

        client.initialize(&admin);
        let result = client.try_register_feeder(&non_admin, &feeder);
        assert_eq!(result, Err(Ok(CreditOracleError::NotAuthorized)));
    }

    #[test]
    fn test_register_lender_succeeds() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);

        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        let is_trusted: bool = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::TrustedLender(lender.clone()))
                .unwrap_or(false)
        });
        assert!(is_trusted);
    }

    #[test]
    fn test_tx_stats_stored_and_retrieved() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);
        client.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 5000,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );

        let stored: TxStats = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::TxStats(subject.clone()))
                .unwrap()
        });
        assert_eq!(stored.volume_30d, 5000);
        assert_eq!(stored.tx_count_30d, 10);
    }

    #[test]
    fn test_repayment_rate_calculated_correctly() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        for _ in 0..8 {
            client.record_repayment(&lender, &subject, &1000, &true);
        }
        for _ in 0..2 {
            client.record_repayment(&lender, &subject, &1000, &false);
        }

        let record: RepaymentRecord = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::RepaymentRecord(subject.clone()))
                .unwrap()
        });
        let rate = record.on_time_count * 10000 / record.total_count;
        assert_eq!(rate, 8000);
    }

    #[test]
    fn test_compute_score_repayment_rate_does_not_overflow() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        // Seed a subject with more on-time repayments than `u32::MAX / 10000`.
        // Without the u64 widening in `compute_score`, `on_time_count * 10000`
        // overflows u32 and panics (overflow-checks are enabled), permanently
        // reverting every future `compute_score` call for this subject.
        let on_time_count: u32 = 1_000_000;
        env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .set(&DataKey::StorageVersion, &2u32);
            env.storage().persistent().set(
                &DataKey::RepaymentRecord(subject.clone()),
                &RepaymentRecord {
                    on_time_count,
                    total_count: on_time_count,
                    total_repaid: 0,
                },
            );
        });

        let score = client.compute_score(&subject);
        assert!(score >= MIN_SCORE && score <= MAX_SCORE);

        let record = client
            .get_score(&subject)
            .expect("score should have been computed");
        assert_eq!(record.repayment_rate, 10_000);
    }

    #[test]
    fn test_base_score_is_300() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let score = client.compute_score(&subject);
        assert_eq!(score, MIN_SCORE);
    }

    #[test]
    fn test_compute_score_emits_score_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        // Compute the score which should emit a Score event
        let score = client.compute_score(&subject);

        // Retrieve all emitted events
        let events = env.events().all();

        // Should be exactly one event (the Score event)
        assert_eq!(events.len(), 1, "expected exactly one event");

        let (event_contract_id, topics, data) = events.get(0).unwrap();

        // Verify the event was emitted by this contract
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");

        // Verify the topic is Symbol("Score") â€” decode Val back to Symbol for comparison
        assert_eq!(topics.len(), 1, "expected 1 topic element");
        let topic_val = topics.get(0).unwrap();
        let topic_sym: Symbol = topic_val
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(topic_sym, symbol_short!("Score"), "expected Score topic");

        // Verify the data payload is (subject, score) â€” decode Val back to typed tuple
        let (event_subject, event_score): (Address, u32) = data
            .try_into_val(&env)
            .expect("data should be (Address, u32)");
        assert_eq!(event_subject, subject, "event subject mismatch");
        assert_eq!(event_score, score, "event score mismatch");
    }

    /// Issue #1321: `compute_score` for a deactivated subject must overwrite
    /// the stored `DataKey::Score` record with MIN_SCORE, emit the standard
    /// `Score` event, and stamp `computed_at_ledger` so the cooldown blocks
    /// repeat calls (and `ScoreHistory` spam) instead of leaving the stale
    /// pre-deactivation score readable via `get_score`.
    #[test]
    fn test_compute_score_deactivated_subject_overwrites_stored_score() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        let identity_oracle_id = env.register(identity_oracle::IdentityOracle, ());
        let identity_client =
            identity_oracle::IdentityOracleClient::new(&env, &identity_oracle_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        identity_client.initialize(&admin);
        client.set_compute_cooldown_ledgers(&admin, &10);

        // Give the subject a stale high score before deactivation (cached VC
        // count path, before the identity-oracle is linked).
        client.register_feeder(&admin, &feeder);
        client.set_vc_count(&feeder, &subject, &5);
        let stale_score = client.compute_score(&subject);
        assert!(stale_score > MIN_SCORE, "expected stale score > 300");
        assert_eq!(client.get_score(&subject).unwrap().score, stale_score);

        // Link the identity-oracle and deactivate the subject.
        client.set_identity_oracle(&admin, &identity_oracle_id);
        identity_client.deactivate_identity(&subject);
        assert!(identity_client.is_deactivated(&subject));

        // Advance past the cooldown from the stale computation.
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 10);
        let computed_at = env.ledger().sequence();
        let score = client.compute_score(&subject);
        assert_eq!(score, MIN_SCORE);

        // The standard Score event must fire with (subject, MIN_SCORE).
        let events = env.events().all();
        let mut score_event_count = 0u32;
        for (event_contract_id, topics, data) in events.iter() {
            if event_contract_id != contract_id || topics.len() != 1 {
                continue;
            }
            let topic_sym: Symbol = topics
                .get(0)
                .unwrap()
                .try_into_val(&env)
                .expect("topic should be a Symbol");
            if topic_sym != symbol_short!("Score") {
                continue;
            }
            let (event_subject, event_score): (Address, u32) = data
                .try_into_val(&env)
                .expect("data should be (Address, u32)");
            assert_eq!(event_subject, subject);
            assert_eq!(event_score, MIN_SCORE);
            score_event_count += 1;
        }
        assert_eq!(score_event_count, 1, "expected exactly one Score event");

        // get_score must now return the overwritten MIN_SCORE record.
        let record = client
            .get_score(&subject)
            .expect("score record should exist after deactivated compute");
        assert_eq!(record.score, 300);
        assert_eq!(record.vc_count, 0);
        assert_eq!(record.previous_score, Some(stale_score));
        assert_eq!(record.computed_at_ledger, computed_at);
        assert_eq!(record.last_updated, env.ledger().timestamp());
        assert!(!record.stale);

        // Cooldown applies normally: an immediate repeat call is rejected
        // and does not append another ScoreHistory entry.
        let history_len = client.get_score_history(&subject).len();
        assert_eq!(
            client.try_compute_score(&subject),
            Err(Ok(CreditOracleError::ComputeCooldownActive))
        );
        assert_eq!(client.get_score_history(&subject).len(), history_len);
    }

    #[test]
    fn test_counterparty_bonus_adds_points() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);
        client.register_lender(&admin, &lender);

        // Set up identical scores except for counterparty diversity
        for i in 0u8..3 {
            let vc_id = BytesN::from_array(&env, &[i; 32]);
            client.anchor_vc(&feeder, &subject, &vc_id, &None);
        }
        client.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 3_000_000_000i128,
                tx_count_30d: 100,
                avg_counterparties: 0, // no bonus
            },
        );
        for _ in 0..8 {
            client.record_repayment(&lender, &subject, &1000, &true);
        }
        let score_without_bonus = client.compute_score(&subject);

        // Same config but with diverse counterparties
        client.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 3_000_000_000i128,
                tx_count_30d: 100,
                avg_counterparties: 35, // bonus applies
            },
        );
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let score_with_bonus = client.compute_score(&subject);

        // Score with bonus should be higher (by ~30 points with default tx_weight=30)
        assert!(
            score_with_bonus > score_without_bonus,
            "expected bonus score ({}) > non-bonus score ({})",
            score_with_bonus,
            score_without_bonus
        );
    }

    #[test]
    fn test_score_increases_with_repayments() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        for _ in 0..10 {
            client.record_repayment(&lender, &subject, &1000, &true);
        }

        let score = client.compute_score(&subject);
        assert!(score > MIN_SCORE);
    }

    #[test]
    fn test_repayment_amount_affects_score() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let small_subject = Address::generate(&env);
        let large_subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        client.record_repayment(&lender, &small_subject, &1, &true);
        client.record_repayment(&lender, &large_subject, &10_000_000_000, &true);

        let small_score = client.compute_score(&small_subject);
        let large_score = client.compute_score(&large_subject);

        assert!(
            large_score > small_score,
            "expected larger repayment score ({}) > tiny repayment score ({})",
            large_score,
            small_score
        );
    }

    #[test]
    fn test_score_bounded_300_850() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);
        client.register_lender(&admin, &lender);

        for i in 0u8..5 {
            let vc_id = BytesN::from_array(&env, &[i; 32]);
            client.anchor_vc(&feeder, &subject, &vc_id, &None);
        }
        client.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 100_000_000_000i128,
                tx_count_30d: 1000,
                avg_counterparties: 100,
            },
        );
        for _ in 0..100 {
            client.record_repayment(&lender, &subject, &1000, &true);
        }

        let score = client.compute_score(&subject);
        assert!(score >= MIN_SCORE);
        assert!(score <= MAX_SCORE);
    }

    #[test]
    fn test_weights_must_sum_to_100() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        // Invalid weights (sum != 100) â€” should return error via try_
        let result = client.try_propose_weights(&ScoringWeights {
            vc_weight: 40,
            tx_weight: 40,
            repayment_weight: 40,
        });
        assert_eq!(result, Err(Ok(CreditOracleError::InvalidWeights)));

        // Component below MIN_COMPONENT_WEIGHT (10) â€” should return error
        let res_vc_low = client.try_propose_weights(&ScoringWeights {
            vc_weight: 9,
            tx_weight: 45,
            repayment_weight: 46,
        });
        assert_eq!(res_vc_low, Err(Ok(CreditOracleError::InvalidWeights)));

        let res_tx_zero = client.try_propose_weights(&ScoringWeights {
            vc_weight: 55,
            tx_weight: 0,
            repayment_weight: 45,
        });
        assert_eq!(res_tx_zero, Err(Ok(CreditOracleError::InvalidWeights)));

        let res_repayment_low = client.try_propose_weights(&ScoringWeights {
            vc_weight: 45,
            tx_weight: 46,
            repayment_weight: 9,
        });
        assert_eq!(
            res_repayment_low,
            Err(Ok(CreditOracleError::InvalidWeights))
        );

        // Valid weights with exact MIN_COMPONENT_WEIGHT (10) â€” should succeed
        let res_valid_min = client.try_propose_weights(&ScoringWeights {
            vc_weight: 50,
            tx_weight: 10,
            repayment_weight: 40,
        });
        assert!(res_valid_min.is_ok());
    }

    #[test]
    fn test_propose_weights_unchanged_until_applied() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let original_weights = client.get_scoring_weights();
        assert_eq!(original_weights.vc_weight, 40);

        client.propose_weights(&ScoringWeights {
            vc_weight: 50,
            tx_weight: 30,
            repayment_weight: 20,
        });

        let current_weights = client.get_scoring_weights();
        assert_eq!(current_weights.vc_weight, 40);
    }

    #[test]
    fn test_get_pending_weights_returns_correct_record() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let propose_ledger = env.ledger().sequence();
        client.propose_weights(&ScoringWeights {
            vc_weight: 50,
            tx_weight: 30,
            repayment_weight: 20,
        });

        let pending = client.get_pending_weights();
        assert!(
            pending.is_some(),
            "get_pending_weights should return Some after proposal"
        );
        let record = pending.unwrap();
        assert_eq!(record.weights.vc_weight, 50);
        assert_eq!(record.weights.tx_weight, 30);
        assert_eq!(record.weights.repayment_weight, 20);
        assert_eq!(record.effective_ledger, propose_ledger + TIMELOCK_LEDGERS);
    }

    #[test]
    fn test_apply_weights_before_timelock_fails() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        client.propose_weights(&ScoringWeights {
            vc_weight: 50,
            tx_weight: 30,
            repayment_weight: 20,
        });
        let result = client.try_apply_weights();
        assert_eq!(result, Err(Ok(CreditOracleError::TimelockNotExpired)));
    }

    #[test]
    fn test_apply_weights_with_no_pending_weights_fails() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        let result = client.try_apply_weights();
        assert_eq!(result, Err(Ok(CreditOracleError::NoPendingWeights)));
    }

    #[test]
    fn test_apply_weights_after_timelock_succeeds() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        client.propose_weights(&ScoringWeights {
            vc_weight: 50,
            tx_weight: 25,
            repayment_weight: 25,
        });

        // Extend instance TTL before jumping the ledger so it isn't archived.
        let jump = TIMELOCK_LEDGERS + 2;
        env.as_contract(&contract_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + jump);
        client.apply_weights();

        let w = client.get_scoring_weights();
        assert_eq!(w.vc_weight, 50);
        assert_eq!(w.tx_weight, 25);
        assert_eq!(w.repayment_weight, 25);
    }

    #[test]
    fn test_deregistered_feeder_cannot_update_tx_stats() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);
        client.update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 5000,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );
        client.deregister_feeder(&admin, &feeder);
        let result = client.try_update_tx_stats(
            &feeder,
            &subject,
            &TxStats {
                volume_30d: 6000,
                tx_count_30d: 11,
                avg_counterparties: 4,
            },
        );
        assert_eq!(result, Err(Ok(CreditOracleError::FeederNotRegistered)));
    }

    #[test]
    fn test_batch_update_tx_stats_success_multiple_subjects() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        let stats1 = TxStats {
            volume_30d: 10_000,
            tx_count_30d: 20,
            avg_counterparties: 5,
        };
        let stats2 = TxStats {
            volume_30d: 50_000,
            tx_count_30d: 100,
            avg_counterparties: 15,
        };

        let mut entries = Vec::new(&env);
        entries.push_back(SubjectTxStatsEntry {
            subject: subject1.clone(),
            stats: stats1.clone(),
        });
        entries.push_back(SubjectTxStatsEntry {
            subject: subject2.clone(),
            stats: stats2.clone(),
        });

        assert!(client.try_batch_update_tx_stats(&feeder, &entries).is_ok());

        let stored1: TxStats = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::TxStats(subject1.clone()))
                .unwrap()
        });
        assert_eq!(stored1, stats1);

        let stored2: TxStats = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::TxStats(subject2.clone()))
                .unwrap()
        });
        assert_eq!(stored2, stats2);
    }

    #[test]
    fn test_batch_update_tx_stats_empty_batch_validation() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        let empty_entries: Vec<SubjectTxStatsEntry> = Vec::new(&env);
        let res = client.try_batch_update_tx_stats(&feeder, &empty_entries);
        assert!(res.is_ok(), "empty batch should succeed as a valid no-op");

        // Feeder authorization is still checked at entrypoint even for empty batch
        env.mock_auths(&[]);
        let unauth_res = client.try_batch_update_tx_stats(&feeder, &empty_entries);
        assert!(
            unauth_res.is_err(),
            "empty batch requires feeder authorization"
        );
    }

    #[test]
    fn test_batch_update_tx_stats_partial_duplicates() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject_a = Address::generate(&env);
        let subject_b = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        let stats_a_initial = TxStats {
            volume_30d: 1_000,
            tx_count_30d: 2,
            avg_counterparties: 1,
        };
        let stats_b = TxStats {
            volume_30d: 5_000,
            tx_count_30d: 10,
            avg_counterparties: 4,
        };
        let stats_a_final = TxStats {
            volume_30d: 9_999,
            tx_count_30d: 99,
            avg_counterparties: 9,
        };

        let mut entries = Vec::new(&env);
        entries.push_back(SubjectTxStatsEntry {
            subject: subject_a.clone(),
            stats: stats_a_initial,
        });
        entries.push_back(SubjectTxStatsEntry {
            subject: subject_b.clone(),
            stats: stats_b.clone(),
        });
        // Duplicate subject_a later in the batch (partial duplicate)
        entries.push_back(SubjectTxStatsEntry {
            subject: subject_a.clone(),
            stats: stats_a_final.clone(),
        });

        assert!(client.try_batch_update_tx_stats(&feeder, &entries).is_ok());

        // The later entry for subject_a should have overwritten the earlier one
        let stored_a: TxStats = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::TxStats(subject_a.clone()))
                .unwrap()
        });
        assert_eq!(stored_a, stats_a_final);

        // subject_b should be intact
        let stored_b: TxStats = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::TxStats(subject_b.clone()))
                .unwrap()
        });
        assert_eq!(stored_b, stats_b);
    }

    #[test]
    fn test_batch_update_tx_stats_exceeds_max_batch_size() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        let mut entries = Vec::new(&env);
        for _ in 0..(MAX_BATCH_SIZE + 1) {
            entries.push_back(SubjectTxStatsEntry {
                subject: Address::generate(&env),
                stats: TxStats {
                    volume_30d: 100,
                    tx_count_30d: 1,
                    avg_counterparties: 1,
                },
            });
        }

        let res = client.try_batch_update_tx_stats(&feeder, &entries);
        assert_eq!(res, Err(Ok(CreditOracleError::BatchTooLarge)));
    }

    #[test]
    fn test_batch_update_tx_stats_feeder_not_registered() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);

        client.initialize(&admin);

        let mut entries = Vec::new(&env);
        entries.push_back(SubjectTxStatsEntry {
            subject: Address::generate(&env),
            stats: TxStats {
                volume_30d: 100,
                tx_count_30d: 1,
                avg_counterparties: 1,
            },
        });

        let res = client.try_batch_update_tx_stats(&feeder, &entries);
        assert_eq!(res, Err(Ok(CreditOracleError::FeederNotRegistered)));
    }

    #[test]
    fn test_batch_update_tx_stats_requires_auth_before_size_check() {
        let env = Env::default();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let feeder = Address::generate(&env);

        let mut entries = Vec::new(&env);
        for _ in 0..(MAX_BATCH_SIZE + 1) {
            entries.push_back(SubjectTxStatsEntry {
                subject: Address::generate(&env),
                stats: TxStats {
                    volume_30d: 100,
                    tx_count_30d: 1,
                    avg_counterparties: 1,
                },
            });
        }

        let res = client.try_batch_update_tx_stats(&feeder, &entries);
        assert!(res.is_err());
        assert_ne!(res, Err(Ok(CreditOracleError::BatchTooLarge)));
    }

    #[test]
    fn test_compute_score_not_initialized() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);

        // Only set admin, not config (simulating a botched upgrade)
        env.as_contract(&contract_id, || {
            env.storage().instance().set(&DataKey::Admin, &admin);
        });

        // compute_score should return NotInitialized error
        let result = client.try_compute_score(&subject);
        assert_eq!(result, Err(Ok(CreditOracleError::NotInitialized)));
    }

    #[test]
    fn test_deregistered_lender_cannot_record_repayment() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_lender(&admin, &lender);
        client.record_repayment(&lender, &subject, &1000, &true);
        client.deregister_lender(&admin, &lender);
        let result = client.try_record_repayment(&lender, &subject, &1000, &true);
        assert_eq!(result, Err(Ok(CreditOracleError::LenderNotRegistered)));
    }

    #[test]
    fn test_record_repayment_invalid_amount() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        let result = client.try_record_repayment(&lender, &subject, &-1, &true);
        assert_eq!(result, Err(Ok(CreditOracleError::InvalidAmount)));

        let zero_result = client.try_record_repayment(&lender, &subject, &0, &true);
        assert_eq!(zero_result, Err(Ok(CreditOracleError::InvalidAmount)));
    }

    #[test]
    fn test_record_repayment_emits_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        // Clear setup events so only the repayment event is inspected.
        env.events().all();

        client.record_repayment(&lender, &subject, &1_000, &true);

        let events = env.events().all();
        assert_eq!(events.len(), 1, "expected exactly one event");

        let (event_contract_id, topics, data) = events.get(0).unwrap();
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");
        assert_eq!(
            topics.len(),
            3,
            "expected event name, subject, and lender topics"
        );

        let topic_sym: Symbol = topics
            .get(0)
            .unwrap()
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(
            topic_sym,
            Symbol::new(&env, "RepaymentRecorded"),
            "expected RepaymentRecorded topic"
        );

        let event_subject: Address = topics
            .get(1)
            .unwrap()
            .try_into_val(&env)
            .expect("subject topic should be an Address");
        assert_eq!(event_subject, subject, "event subject mismatch");

        let event_lender: Address = topics
            .get(2)
            .unwrap()
            .try_into_val(&env)
            .expect("lender topic should be an Address");
        assert_eq!(event_lender, lender, "event lender mismatch");

        let (event_amount, event_on_time): (i128, bool) = data
            .try_into_val(&env)
            .expect("data should be (i128, bool)");
        assert_eq!(event_amount, 1_000, "event amount mismatch");
        assert!(event_on_time, "event on_time mismatch");
    }

    #[test]
    fn test_update_tx_stats_emits_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        // Clear setup events so only the stats event is inspected.
        env.events().all();

        let stats = TxStats {
            volume_30d: 5_000_000,
            tx_count_30d: 42,
            avg_counterparties: 7,
        };
        client.update_tx_stats(&feeder, &subject, &stats);

        let events = env.events().all();
        assert_eq!(events.len(), 1, "expected exactly one event");

        let (event_contract_id, topics, data) = events.get(0).unwrap();
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");
        assert_eq!(
            topics.len(),
            3,
            "expected event name, subject, and feeder topics"
        );

        let topic_sym: Symbol = topics
            .get(0)
            .unwrap()
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(
            topic_sym,
            Symbol::new(&env, "TxStatsUpdated"),
            "expected TxStatsUpdated topic"
        );

        let event_subject: Address = topics
            .get(1)
            .unwrap()
            .try_into_val(&env)
            .expect("subject topic should be an Address");
        assert_eq!(event_subject, subject, "event subject mismatch");

        let event_feeder: Address = topics
            .get(2)
            .unwrap()
            .try_into_val(&env)
            .expect("feeder topic should be an Address");
        assert_eq!(event_feeder, feeder, "event feeder mismatch");

        let (event_volume, event_tx_count, event_avg): (i128, u32, u32) = data
            .try_into_val(&env)
            .expect("data should be (i128, u32, u32)");
        assert_eq!(event_volume, 5_000_000, "event volume_30d mismatch");
        assert_eq!(event_tx_count, 42, "event tx_count_30d mismatch");
        assert_eq!(event_avg, 7, "event avg_counterparties mismatch");
    }

    #[test]
    fn test_batch_update_tx_stats_emits_tx_stats_updated_per_entry() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        let stats1 = TxStats {
            volume_30d: 5_000_000,
            tx_count_30d: 42,
            avg_counterparties: 7,
        };
        let stats2 = TxStats {
            volume_30d: 9_000,
            tx_count_30d: 3,
            avg_counterparties: 2,
        };

        // Reference event from the single-entry entrypoint.
        env.events().all();
        client.update_tx_stats(&feeder, &subject1, &stats1);
        let single_events = env.events().all();
        assert_eq!(single_events.len(), 1, "expected exactly one event");
        let (_, single_topics, single_data) = single_events.get(0).unwrap();

        let mut entries = Vec::new(&env);
        entries.push_back(SubjectTxStatsEntry {
            subject: subject1.clone(),
            stats: stats1.clone(),
        });
        entries.push_back(SubjectTxStatsEntry {
            subject: subject2.clone(),
            stats: stats2.clone(),
        });
        client.batch_update_tx_stats(&feeder, &entries);

        let events = env.events().all();
        assert_eq!(events.len(), 2, "expected one event per batch entry");

        // The first batch event must match the single-entry event exactly:
        // same topics (name, subject, feeder) and same data payload.
        let (event_contract_id, topics, data) = events.get(0).unwrap();
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");
        assert_eq!(topics, single_topics, "batch topics must match single");
        let batch_data: (i128, u32, u32) = data
            .try_into_val(&env)
            .expect("data should be (i128, u32, u32)");
        let single_payload: (i128, u32, u32) = single_data
            .try_into_val(&env)
            .expect("data should be (i128, u32, u32)");
        assert_eq!(batch_data, single_payload, "batch data must match single");
        assert_eq!(batch_data, (5_000_000, 42, 7));

        // The second entry emits its own event with its subject and stats.
        let (_, topics2, data2) = events.get(1).unwrap();
        assert_eq!(topics2.len(), 3);
        let topic_sym: Symbol = topics2
            .get(0)
            .unwrap()
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(topic_sym, Symbol::new(&env, "TxStatsUpdated"));
        let event_subject: Address = topics2
            .get(1)
            .unwrap()
            .try_into_val(&env)
            .expect("subject topic should be an Address");
        assert_eq!(event_subject, subject2, "event subject mismatch");
        let event_feeder: Address = topics2
            .get(2)
            .unwrap()
            .try_into_val(&env)
            .expect("feeder topic should be an Address");
        assert_eq!(event_feeder, feeder, "event feeder mismatch");
        let payload2: (i128, u32, u32) = data2
            .try_into_val(&env)
            .expect("data should be (i128, u32, u32)");
        assert_eq!(payload2, (9_000, 3, 2));
    }

    #[test]
    fn test_batch_record_repayments_emits_repayment_recorded_per_entry() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);

        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        // Reference event from the single-entry entrypoint.
        env.events().all();
        client.record_repayment(&lender, &subject1, &1_000, &true);
        let single_events = env.events().all();
        assert_eq!(single_events.len(), 1, "expected exactly one event");
        let (_, single_topics, single_data) = single_events.get(0).unwrap();

        let mut entries = Vec::new(&env);
        entries.push_back(RepaymentEntry {
            subject: subject1.clone(),
            amount: 1_000,
            on_time: true,
        });
        entries.push_back(RepaymentEntry {
            subject: subject2.clone(),
            amount: 2_500,
            on_time: false,
        });
        client.batch_record_repayments(&lender, &entries);

        let events = env.events().all();
        assert_eq!(events.len(), 2, "expected one event per batch entry");

        // The first batch event must match the single-entry event exactly:
        // same topics (name, subject, lender) and same data payload. In
        // particular the legacy `Repay` topic must no longer be emitted.
        let (event_contract_id, topics, data) = events.get(0).unwrap();
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");
        assert_eq!(topics, single_topics, "batch topics must match single");
        let batch_data: (i128, bool) = data
            .try_into_val(&env)
            .expect("data should be (i128, bool)");
        let single_payload: (i128, bool) = single_data
            .try_into_val(&env)
            .expect("data should be (i128, bool)");
        assert_eq!(batch_data, single_payload, "batch data must match single");
        assert_eq!(batch_data, (1_000, true));

        // The second entry emits its own event with its subject and payload.
        let (_, topics2, data2) = events.get(1).unwrap();
        assert_eq!(topics2.len(), 3);
        let topic_sym: Symbol = topics2
            .get(0)
            .unwrap()
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(topic_sym, Symbol::new(&env, "RepaymentRecorded"));
        let event_subject: Address = topics2
            .get(1)
            .unwrap()
            .try_into_val(&env)
            .expect("subject topic should be an Address");
        assert_eq!(event_subject, subject2, "event subject mismatch");
        let event_lender: Address = topics2
            .get(2)
            .unwrap()
            .try_into_val(&env)
            .expect("lender topic should be an Address");
        assert_eq!(event_lender, lender, "event lender mismatch");
        let payload2: (i128, bool) = data2
            .try_into_val(&env)
            .expect("data should be (i128, bool)");
        assert_eq!(payload2, (2_500, false));
    }

    #[test]
    fn test_set_dispute_bond_and_token_emit_events() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let token_admin = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();

        // `events().all()` only returns the last invocation's events, so
        // capture each setter's event separately.
        env.events().all();
        client.set_dispute_bond_token(&admin, &token_id);
        let events = env.events().all();
        assert_eq!(events.len(), 1, "expected exactly one event");

        let (event_contract_id, topics, data) = events.get(0).unwrap();
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");
        assert_eq!(topics.len(), 1);
        let topic_sym: Symbol = topics
            .get(0)
            .unwrap()
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(topic_sym, Symbol::new(&env, "DisputeBondTokenSet"));
        let event_token: Address = data
            .try_into_val(&env)
            .expect("data should be the token Address");
        assert_eq!(event_token, token_id, "event token mismatch");

        client.set_dispute_bond(&admin, &100);
        let events = env.events().all();
        assert_eq!(events.len(), 1, "expected exactly one event");
        let (_, topics, data) = events.get(0).unwrap();
        assert_eq!(topics.len(), 1);
        let topic_sym: Symbol = topics
            .get(0)
            .unwrap()
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(topic_sym, Symbol::new(&env, "DisputeBondSet"));
        let event_amount: i128 = data.try_into_val(&env).expect("data should be i128");
        assert_eq!(event_amount, 100, "event amount mismatch");
    }

    #[test]
    fn test_upgrade_emits_wasm_hash() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Soroban SDK doctest contract, used as a valid upgrade target
        // (same fixture the identity-oracle upgrade test uses).
        let wasm = include_bytes!("../../identity-oracle/test_fixtures/upgrade_target.wasm");
        let hash = env.deployer().upload_contract_wasm(wasm.as_slice());

        env.events().all();
        client.upgrade(&admin, &hash);

        let events = env.events().all();
        assert_eq!(events.len(), 1, "expected exactly one event");
        let (id, topics, data) = events.get(0).unwrap();
        assert_eq!(id, contract_id);
        assert_eq!(topics, (symbol_short!("Upgrade"),).into_val(&env));
        let emitted: BytesN<32> = data.try_into_val(&env).unwrap();
        assert_eq!(emitted, hash);
    }

    #[test]
    fn test_list_feeders_returns_only_currently_registered() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let feeder1 = Address::generate(&env);
        let feeder2 = Address::generate(&env);

        client.register_feeder(&admin, &feeder1);
        client.register_feeder(&admin, &feeder2);
        assert_eq!(
            client.list_feeders(),
            Vec::from_array(&env, [feeder1.clone(), feeder2.clone()])
        );

        client.deregister_feeder(&admin, &feeder1);

        // Only the still-registered feeder is listed â€¦
        assert_eq!(
            client.list_feeders(),
            Vec::from_array(&env, [feeder2.clone()])
        );

        // â€¦ while FeedersIndex stays append-only (no removal on deregister).
        let index_len: u32 = env.as_contract(&contract_id, || {
            let index: Vec<Address> = env
                .storage()
                .persistent()
                .get(&DataKey::FeedersIndex)
                .unwrap_or(Vec::new(&env));
            index.len()
        });
        assert_eq!(index_len, 2);
    }

    #[test]
    fn test_list_lenders_returns_only_currently_registered() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let lender1 = Address::generate(&env);
        let lender2 = Address::generate(&env);

        client.register_lender(&admin, &lender1);
        client.register_lender(&admin, &lender2);
        assert_eq!(
            client.list_lenders(),
            Vec::from_array(&env, [lender1.clone(), lender2.clone()])
        );

        client.deregister_lender(&admin, &lender1);

        // Only the still-registered lender is listed â€¦
        assert_eq!(
            client.list_lenders(),
            Vec::from_array(&env, [lender2.clone()])
        );

        // â€¦ while LendersIndex stays append-only (no removal on deregister).
        let index_len: u32 = env.as_contract(&contract_id, || {
            let index: Vec<Address> = env
                .storage()
                .persistent()
                .get(&DataKey::LendersIndex)
                .unwrap_or(Vec::new(&env));
            index.len()
        });
        assert_eq!(index_len, 2);
    }

    #[test]
    fn test_list_feeders_empty_index_returns_empty_vec() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // No feeder ever registered -> FeedersIndex unset -> empty Vec.
        assert_eq!(client.list_feeders(), Vec::<Address>::new(&env));
    }

    #[test]
    fn test_list_lenders_empty_index_returns_empty_vec() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // No lender ever registered -> LendersIndex unset -> empty Vec.
        assert_eq!(client.list_lenders(), Vec::<Address>::new(&env));
    }

    #[test]
    fn test_reregistering_deregistered_feeder_does_not_duplicate_index() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let feeder = Address::generate(&env);
        client.register_feeder(&admin, &feeder);
        client.deregister_feeder(&admin, &feeder);
        client.register_feeder(&admin, &feeder);

        // list_feeders must show the feeder exactly once even though it went
        // through a register â†’ deregister â†’ register cycle, and the append-only
        // FeedersIndex must hold it exactly once.
        assert_eq!(
            client.list_feeders(),
            Vec::from_array(&env, [feeder.clone()])
        );
        let index_len: u32 = env.as_contract(&contract_id, || {
            let index: Vec<Address> = env
                .storage()
                .persistent()
                .get(&DataKey::FeedersIndex)
                .unwrap_or(Vec::new(&env));
            index.len()
        });
        assert_eq!(index_len, 1);
    }

    #[test]
    fn test_deregister_feeder_emits_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        // Clear any existing events
        env.events().all();

        // Deregister the feeder
        client.deregister_feeder(&admin, &feeder);

        // Retrieve all emitted events
        let events = env.events().all();

        // Should be exactly one event (the FdrDeReg event)
        assert_eq!(events.len(), 1, "expected exactly one event");

        let (event_contract_id, topics, data) = events.get(0).unwrap();

        // Verify the event was emitted by this contract
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");

        // Verify the topic is Symbol("FdrDeReg")
        assert_eq!(topics.len(), 1, "expected 1 topic element");
        let topic_val = topics.get(0).unwrap();
        let topic_sym: Symbol = topic_val
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(
            topic_sym,
            symbol_short!("FdrDeReg"),
            "expected FdrDeReg topic"
        );

        // Verify the data payload is the feeder address
        let event_feeder: Address = data.try_into_val(&env).expect("data should be Address");
        assert_eq!(event_feeder, feeder, "event feeder mismatch");
    }

    #[test]
    fn test_deregister_lender_emits_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        // Clear any existing events
        env.events().all();

        // Deregister the lender
        client.deregister_lender(&admin, &lender);

        // Retrieve all emitted events
        let events = env.events().all();

        // Should be exactly one event (the LndDeReg event)
        assert_eq!(events.len(), 1, "expected exactly one event");

        let (event_contract_id, topics, data) = events.get(0).unwrap();

        // Verify the event was emitted by this contract
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");

        // Verify the topic is Symbol("LndDeReg")
        assert_eq!(topics.len(), 1, "expected 1 topic element");
        let topic_val = topics.get(0).unwrap();
        let topic_sym: Symbol = topic_val
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(
            topic_sym,
            symbol_short!("LndDeReg"),
            "expected LndDeReg topic"
        );

        // Verify the data payload is the lender address
        let event_lender: Address = data.try_into_val(&env).expect("data should be Address");
        assert_eq!(event_lender, lender, "event lender mismatch");
    }

    #[test]
    fn test_upgrade_rejects_non_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let non_admin = Address::generate(&env);
        client.initialize(&admin);
        let result = client.try_upgrade(&non_admin, &BytesN::from_array(&env, &[0u8; 32]));
        assert_eq!(result, Err(Ok(CreditOracleError::NotAuthorized)));
    }

    /// When tx_weight = 0, the counterparty bonus contributes nothing to the final score
    /// because it is a sub-component of tx_score, which is multiplied by tx_weight.
    #[test]
    fn test_counterparty_bonus_zero_when_tx_weight_is_zero() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Proposing tx_weight = 0 to contract is rejected as InvalidWeights
        let res_zero = client.try_propose_weights(&ScoringWeights {
            vc_weight: 60,
            tx_weight: 0,
            repayment_weight: 40,
        });
        assert_eq!(res_zero, Err(Ok(CreditOracleError::InvalidWeights)));

        // Pure calculation check: when tx_weight = 0, counterparty bonus has no effect
        let score_with = compute_score_pure(0, 0, 100, 0, 0, 0, 60, 0, 40, MIN_SCORE);
        let score_without = compute_score_pure(0, 0, 0, 0, 0, 0, 60, 0, 40, MIN_SCORE);
        assert_eq!(
            score_with, score_without,
            "counterparty bonus should have no effect when tx_weight is 0"
        );
    }

    /// When tx_weight is high (e.g., 80), the counterparty bonus is applied and
    /// a subject with 100+ counterparties scores higher than one with none.
    #[test]
    fn test_counterparty_bonus_applied_when_tx_weight_is_high() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        client.initialize(&admin);

        // Propose and apply valid weights with tx_weight = 80
        client.propose_weights(&ScoringWeights {
            vc_weight: 10,
            tx_weight: 80,
            repayment_weight: 10,
        });
        let jump = TIMELOCK_LEDGERS + 2;
        env.as_contract(&contract_id, || {
            env.storage().instance().extend_ttl(jump, jump);
        });
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + jump);
        client.apply_weights();

        client.register_feeder(&admin, &feeder);

        let subject_with = Address::generate(&env);
        let subject_without = Address::generate(&env);

        // Same volume, but subject_with has 100 counterparties (max bonus = 20 pts)
        client.update_tx_stats(
            &feeder,
            &subject_with,
            &TxStats {
                volume_30d: 0,
                tx_count_30d: 0,
                avg_counterparties: 100,
            },
        );
        client.update_tx_stats(
            &feeder,
            &subject_without,
            &TxStats {
                volume_30d: 0,
                tx_count_30d: 0,
                avg_counterparties: 0,
            },
        );

        let score_with = client.compute_score(&subject_with);
        let score_without = client.compute_score(&subject_without);

        assert!(
            score_with > score_without,
            "subject with 100 counterparties should score higher when tx_weight=100"
        );
    }

    #[test]
    fn test_get_identity_oracle_returns_none_when_not_configured() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Before configuration, get_identity_oracle returns None
        assert!(client.get_identity_oracle().is_none());
    }

    #[test]
    fn test_set_and_get_identity_oracle() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let identity_oracle_id = env.register(identity_oracle::IdentityOracle, ());

        let admin = Address::generate(&env);

        client.initialize(&admin);

        // Set the identity oracle
        client.set_identity_oracle(&admin, &identity_oracle_id);

        // Verify get_identity_oracle returns the configured address
        let result = client.get_identity_oracle();
        assert!(result.is_some());
        assert_eq!(result.unwrap(), identity_oracle_id);
    }

    #[test]
    fn test_set_identity_oracle_emits_descriptive_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let identity_oracle_id = env.register(identity_oracle::IdentityOracle, ());
        let admin = Address::generate(&env);
        client.initialize(&admin);

        client.set_identity_oracle(&admin, &identity_oracle_id);

        let events = env.events().all();
        // Filter for the identity-oracle update event from this contract (robust to
        // additional setup events such as Initialized).
        let mut identity_oracle_updated_count = 0u32;
        for (event_contract_id, topics, data) in events.iter() {
            if event_contract_id != contract_id || topics.len() != 1 {
                continue;
            }
            let topic_sym: Symbol = topics
                .get(0)
                .unwrap()
                .try_into_val(&env)
                .expect("topic should be a Symbol");
            if topic_sym != Symbol::new(&env, "IdentityOracleUpdated") {
                continue;
            }
            let event_oracle: Address = data.try_into_val(&env).expect("data should be an Address");
            assert_eq!(
                event_oracle, identity_oracle_id,
                "event data should be the new identity oracle address"
            );
            identity_oracle_updated_count += 1;
        }
        assert_eq!(
            identity_oracle_updated_count, 1,
            "expected exactly one IdentityOracleUpdated event"
        );
    }

    #[test]
    fn test_admin_transfer_two_step() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin1 = Address::generate(&env);
        let admin2 = Address::generate(&env);
        let feeder = Address::generate(&env);

        client.initialize(&admin1);

        client.propose_new_admin(&admin2);
        client.accept_admin(&admin2);

        // new admin can register feeder
        client.register_feeder(&admin2, &feeder);

        // old admin cannot register feeder
        let feeder2 = Address::generate(&env);
        let res = client.try_register_feeder(&admin1, &feeder2);
        assert_eq!(res, Err(Ok(CreditOracleError::NotAuthorized)));
    }

    #[test]
    #[should_panic(expected = "Error(Contract, #2)")]
    fn test_non_pending_admin_cannot_accept() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin1 = Address::generate(&env);
        let admin2 = Address::generate(&env);
        let non_admin = Address::generate(&env);

        client.initialize(&admin1);
        client.propose_new_admin(&admin2);

        let _ = client.accept_admin(&non_admin);
    }

    #[test]
    fn test_get_governance_returns_none_when_not_configured() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        // Before initialize and after it, no governance contract is recorded.
        assert_eq!(client.get_governance(), None);
        client.initialize(&Address::generate(&env));
        assert_eq!(client.get_governance(), None);
    }

    #[test]
    fn test_get_governance_set_when_contract_accepts_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        // Any registered contract stands in for the governance contract: only
        // its contract (C...) address form matters here.
        let governance = env.register(CreditOracle, ());

        client.initialize(&Address::generate(&env));
        client.propose_new_admin(&governance);
        assert_eq!(
            client.get_governance(),
            None,
            "a pending proposal must not set governance"
        );

        client.accept_admin(&governance);
        assert_eq!(client.get_governance(), Some(governance.clone()));
        assert_eq!(client.get_admin(), Some(governance));
    }

    #[test]
    fn test_get_governance_not_set_when_account_accepts_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        // `Address::generate` yields contract-form (C...) addresses in the test
        // environment, so real account (G...) addresses are built explicitly.
        let admin1 = Address::generate(&env);
        let account = Address::from_str(
            &env,
            "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
        );

        client.initialize(&admin1);
        client.propose_new_admin(&account);
        client.accept_admin(&account);

        // A human (account) admin is not a governance contract.
        assert_eq!(client.get_admin(), Some(account));
        assert_eq!(client.get_governance(), None);
    }

    #[test]
    fn test_get_governance_cleared_when_admin_returns_to_account() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let governance = env.register(CreditOracle, ());
        let human = Address::from_str(
            &env,
            "GAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAHV4",
        );

        client.initialize(&Address::generate(&env));
        client.propose_new_admin(&governance);
        client.accept_admin(&governance);
        assert_eq!(client.get_governance(), Some(governance));

        // Governance hands the admin role back to an account: the stale
        // governance entry must not survive.
        client.propose_new_admin(&human);
        client.accept_admin(&human);
        assert_eq!(client.get_admin(), Some(human));
        assert_eq!(client.get_governance(), None);
    }

    #[test]
    fn test_is_score_expired_unscored_subject_is_expired() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        client.initialize(&Address::generate(&env));

        let subject = Address::generate(&env);
        assert!(client.is_score_expired(&subject, &0));
        assert!(client.is_score_expired(&subject, &(90 * 86_400)));
        assert!(client.is_score_expired(&subject, &u64::MAX));
    }

    #[test]
    fn test_is_score_expired_fresh_and_stale_scores() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        client.initialize(&Address::generate(&env));
        let subject = Address::generate(&env);

        env.ledger().set_timestamp(1_000_000);
        client.compute_score(&subject);
        let written = client.get_score(&subject).unwrap().last_updated;
        assert_eq!(written, 1_000_000);

        let ninety_days: u64 = 90 * 86_400;
        // Just written: fresh.
        assert!(!client.is_score_expired(&subject, &ninety_days));

        // 89 days later: still fresh under a 90-day limit.
        env.ledger().set_timestamp(written + 89 * 86_400);
        assert!(!client.is_score_expired(&subject, &ninety_days));

        // 91 days later: expired.
        env.ledger().set_timestamp(written + 91 * 86_400);
        assert!(client.is_score_expired(&subject, &ninety_days));
        // ...but still fresh under a more lenient 120-day limit.
        assert!(!client.is_score_expired(&subject, &(120 * 86_400)));
    }

    #[test]
    fn test_is_score_expired_timestamp_boundaries() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        client.initialize(&Address::generate(&env));
        let subject = Address::generate(&env);

        env.ledger().set_timestamp(5_000);
        client.compute_score(&subject);
        let max_age: u64 = 3_600;

        // age == max_age - 1  -> fresh
        env.ledger().set_timestamp(5_000 + max_age - 1);
        assert!(!client.is_score_expired(&subject, &max_age));
        // age == max_age      -> still fresh (expires strictly after)
        env.ledger().set_timestamp(5_000 + max_age);
        assert!(!client.is_score_expired(&subject, &max_age));
        // age == max_age + 1  -> expired
        env.ledger().set_timestamp(5_000 + max_age + 1);
        assert!(client.is_score_expired(&subject, &max_age));
    }

    #[test]
    fn test_is_score_expired_zero_max_age_and_clock_skew() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        client.initialize(&Address::generate(&env));
        let subject = Address::generate(&env);

        env.ledger().set_timestamp(10_000);
        client.compute_score(&subject);

        // Same timestamp: age 0 is not > 0.
        assert!(!client.is_score_expired(&subject, &0));
        // One second later with max_age 0: expired.
        env.ledger().set_timestamp(10_001);
        assert!(client.is_score_expired(&subject, &0));

        // Ledger clock behind the record (skew): age saturates to 0, not expired.
        env.ledger().set_timestamp(9_000);
        assert!(!client.is_score_expired(&subject, &0));

        // u64::MAX max age never expires a recorded score.
        env.ledger().set_timestamp(u64::MAX);
        assert!(!client.is_score_expired(&subject, &u64::MAX));
    }

    #[test]
    fn test_is_score_expired_resets_after_recompute_and_is_per_subject() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        let alice = Address::generate(&env);
        let bob = Address::generate(&env);

        env.ledger().set_timestamp(1_000);
        client.compute_score(&alice);

        // Alice's score ages out; Bob was never scored.
        env.ledger().set_timestamp(1_000 + 500);
        assert!(client.is_score_expired(&alice, &100));
        assert!(client.is_score_expired(&bob, &u64::MAX));

        // Change an input so the recompute actually writes a new record.
        let feeder = Address::generate(&env);
        client.register_feeder(&admin, &feeder);
        client.anchor_vc(
            &feeder,
            &alice,
            &BytesN::from_array(&env, &[7u8; 32]),
            &None,
        );
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        client.compute_score(&alice);

        // Fresh again, and Bob is unaffected.
        assert!(!client.is_score_expired(&alice, &100));
        assert!(client.is_score_expired(&bob, &100));
    }

    #[test]
    fn test_compute_score_refreshes_expired_score_with_unchanged_inputs() {
        use soroban_sdk::testutils::storage::Persistent as _;

        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        env.ledger().set_timestamp(1_000);
        let first_score = client.compute_score(&subject);
        let record1 = client.get_score(&subject).unwrap();
        assert!(!client.is_score_expired(&subject, &100));
        assert!(!record1.stale);

        // Let the score expire and go stale, and run its persistent TTL
        // down below the extension threshold, without changing any
        // scoring input. The instance entry (500,000 ledgers) is still
        // alive at +450,000, as is the score entry itself.
        env.ledger().set_timestamp(1_000 + 500);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 450_000);
        assert!(client.is_score_expired(&subject, &100));
        assert!(client.get_score(&subject).unwrap().stale);
        env.as_contract(&contract_id, || {
            let ttl = env
                .storage()
                .persistent()
                .get_ttl(&DataKey::Score(subject.clone()));
            assert!(ttl < PERS_TTL_THRESHOLD, "ttl {ttl} should need extension");
        });

        // Issue #1322: recomputing with unchanged inputs must refresh
        // freshness and TTL instead of skipping the write.
        let refreshed_score = client.compute_score(&subject);
        assert_eq!(refreshed_score, first_score);
        assert!(!client.is_score_expired(&subject, &100));

        let record2 = client.get_score(&subject).unwrap();
        assert!(!record2.stale);
        assert_eq!(record2.score, record1.score);
        assert_eq!(record2.vc_count, record1.vc_count);
        assert_eq!(record2.repayment_rate, record1.repayment_rate);
        assert_eq!(record2.tx_volume_30d, record1.tx_volume_30d);
        assert_eq!(record2.previous_score, record1.previous_score);
        assert_eq!(record2.last_updated, 1_500);
        assert_eq!(record2.computed_at_ledger, env.ledger().sequence());
        env.as_contract(&contract_id, || {
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&DataKey::Score(subject.clone())),
                PERS_TTL_EXTEND,
                "score entry TTL must be extended on refresh",
            );
        });
    }

    #[test]
    fn test_compute_score_refreshes_freshness_when_inputs_unchanged() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        // First computation sets initial values
        client.compute_score(&subject);
        let record1 = client.get_score(&subject).unwrap();

        // Advance ledger to bypass cooldown
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        env.ledger().set_timestamp(env.ledger().timestamp() + 100);

        // Second computation with identical inputs (issue #1322): the
        // record is still rewritten so its freshness advances.
        client.compute_score(&subject);
        let record2 = client.get_score(&subject).unwrap();

        assert_eq!(record2.score, record1.score);
        assert_eq!(record2.vc_count, record1.vc_count);
        assert_eq!(record2.repayment_rate, record1.repayment_rate);
        assert_eq!(record2.tx_volume_30d, record1.tx_volume_30d);
        assert_eq!(record2.previous_score, record1.previous_score);
        assert_eq!(record2.last_updated, record1.last_updated + 100);
        assert_eq!(record2.computed_at_ledger, record1.computed_at_ledger + 1);

        // Change an input (anchor a VC)
        let feeder = Address::generate(&env);
        client.register_feeder(&admin, &feeder);
        let vc_id = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&feeder, &subject, &vc_id, &None);

        // Advance ledger again
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        env.ledger().set_timestamp(env.ledger().timestamp() + 100);

        // Third computation with changed input
        client.compute_score(&subject);
        let record3 = client.get_score(&subject).unwrap();

        // Write occurred, so timestamp is updated
        assert!(record3.last_updated > record2.last_updated);
        assert_eq!(record3.vc_count, 1);
        assert_eq!(record3.previous_score, Some(record2.score));
    }

    #[test]
    fn test_score_history_rolls_over_and_preserves_order() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        assert!(client.get_score_history(&subject).is_empty());

        let start_timestamp = env.ledger().timestamp();
        let start_ledger = env.ledger().sequence();
        let mut computed_scores = Vec::new(&env);
        for i in 0..8u32 {
            env.ledger().set_timestamp(start_timestamp + i as u64 * 60);
            env.ledger().set_sequence_number(start_ledger + i);
            client.update_tx_stats(
                &feeder,
                &subject,
                &TxStats {
                    volume_30d: i as i128 * 1_000_000_000,
                    tx_count_30d: i,
                    avg_counterparties: 0,
                },
            );
            computed_scores.push_back(client.compute_score(&subject));
        }

        let history = client.get_score_history(&subject);
        assert_eq!(history.len(), MAX_SCORE_HISTORY);
        for i in 0..MAX_SCORE_HISTORY {
            let entry = history.get(i).unwrap();
            let expected_index = i + 2;
            assert_eq!(entry.score, computed_scores.get(expected_index).unwrap());
            assert_eq!(entry.computed_at_ledger, start_ledger + expected_index);
            assert_eq!(
                entry.computed_at_timestamp,
                start_timestamp + expected_index as u64 * 60
            );
        }
    }

    #[test]
    fn test_protocol_stats_default_zero() {
        let env = Env::default();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_subjects_scored, 0);
        assert_eq!(stats.total_repayments_recorded, 0);
    }

    #[test]
    fn test_protocol_stats_increments_on_record_repayment() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        client.record_repayment(&lender, &subject, &1000, &true);
        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_repayments_recorded, 1);

        client.record_repayment(&lender, &subject, &1000, &false);
        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_repayments_recorded, 2);
    }

    #[test]
    fn test_protocol_stats_increments_subjects_scored() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);

        client.compute_score(&subject1);
        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_subjects_scored, 1);

        client.compute_score(&subject2);
        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_subjects_scored, 2);
    }

    #[test]
    fn test_protocol_stats_no_double_count_recompute() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let subject = Address::generate(&env);

        // First computation â€” subjects_scored should increment
        client.compute_score(&subject);
        let stats1 = client.get_protocol_stats();
        assert_eq!(stats1.total_subjects_scored, 1);

        // Advance ledger to bypass cooldown before recomputing
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);

        // Second computation with identical inputs â€” should NOT double count
        client.compute_score(&subject);
        let stats2 = client.get_protocol_stats();
        assert_eq!(stats2.total_subjects_scored, 1);
    }

    #[test]
    fn test_protocol_metrics_default_zero() {
        let env = Env::default();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let metrics = client.get_protocol_metrics();
        assert_eq!(metrics.total_volume_scored, 0);
        assert_eq!(metrics.total_borrowers, 0);
        assert_eq!(metrics.total_repayments_count, 0);
    }

    #[test]
    fn test_protocol_metrics_increments_on_record_repayment() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let lender = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_lender(&admin, &lender);

        client.record_repayment(&lender, &subject, &1000, &true);
        let metrics1 = client.get_protocol_metrics();
        assert_eq!(metrics1.total_repayments_count, 1);
        assert_eq!(metrics1.total_borrowers, 0);
        assert_eq!(metrics1.total_volume_scored, 0);

        client.record_repayment(&lender, &subject, &2000, &false);
        let metrics2 = client.get_protocol_metrics();
        assert_eq!(metrics2.total_repayments_count, 2);
    }

    #[test]
    fn test_protocol_metrics_accumulates_volume_and_borrowers_idempotently() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let lender = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);
        client.register_lender(&admin, &lender);

        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);

        client.update_tx_stats(
            &feeder,
            &subject1,
            &TxStats {
                volume_30d: 500_000_000,
                tx_count_30d: 10,
                avg_counterparties: 3,
            },
        );
        client.update_tx_stats(
            &feeder,
            &subject2,
            &TxStats {
                volume_30d: 1_200_000_000,
                tx_count_30d: 25,
                avg_counterparties: 8,
            },
        );

        // Record a repayment for subject1 before score computation
        client.record_repayment(&lender, &subject1, &50_000_000, &true);

        // Score subject1 for the first time
        client.compute_score(&subject1);
        let m1 = client.get_protocol_metrics();
        assert_eq!(m1.total_borrowers, 1);
        assert_eq!(m1.total_volume_scored, 500_000_000);
        assert_eq!(m1.total_repayments_count, 1);

        // Advance ledger and re-score subject1: must be idempotent!
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        client.compute_score(&subject1);
        let m1_rescore = client.get_protocol_metrics();
        assert_eq!(m1_rescore.total_borrowers, 1);
        assert_eq!(m1_rescore.total_volume_scored, 500_000_000);
        assert_eq!(m1_rescore.total_repayments_count, 1);

        // Score subject2 for the first time: metrics accumulate
        client.compute_score(&subject2);
        let m2 = client.get_protocol_metrics();
        assert_eq!(m2.total_borrowers, 2);
        assert_eq!(m2.total_volume_scored, 1_700_000_000);
        assert_eq!(m2.total_repayments_count, 1);

        // Record another repayment for subject2
        client.record_repayment(&lender, &subject2, &100_000_000, &true);
        let m2_repay = client.get_protocol_metrics();
        assert_eq!(m2_repay.total_borrowers, 2);
        assert_eq!(m2_repay.total_volume_scored, 1_700_000_000);
        assert_eq!(m2_repay.total_repayments_count, 2);

        // Re-score subject2 after stats change: total_borrowers and total_volume_scored must remain idempotent
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        client.update_tx_stats(
            &feeder,
            &subject2,
            &TxStats {
                volume_30d: 2_000_000_000,
                tx_count_30d: 30,
                avg_counterparties: 10,
            },
        );
        client.compute_score(&subject2);
        let m2_final = client.get_protocol_metrics();
        assert_eq!(m2_final.total_borrowers, 2);
        assert_eq!(m2_final.total_volume_scored, 1_700_000_000);
        assert_eq!(m2_final.total_repayments_count, 2);
    }

    // â”€â”€ Dispute mechanism tests â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

    #[test]
    fn test_flag_score_input_stores_pending_dispute() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(&env, "Volume looks inflated");
        client.flag_score_input(&subject, &input_key, &reason);

        let record = client.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(record.subject, subject);
        assert_eq!(record.input_key, input_key);
        assert_eq!(record.status, DisputeStatus::Pending);
        assert_eq!(record.created_at_ledger, env.ledger().sequence());
    }

    #[test]
    fn test_expire_dispute_rejected_before_timeout() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        assert_eq!(
            client.get_dispute_timeout_ledgers(),
            DEFAULT_DISPUTE_TIMEOUT_LEDGERS
        );

        let input_key = soroban_sdk::Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(&env, "Volume is wrong");
        let created = env.ledger().sequence();
        client.flag_score_input(&subject, &input_key, &reason);

        env.ledger()
            .set_sequence_number(created + DEFAULT_DISPUTE_TIMEOUT_LEDGERS - 1);
        assert_eq!(
            client.try_expire_dispute(&subject, &input_key),
            Err(Ok(CreditOracleError::DisputeNotExpired))
        );
        assert_eq!(
            client.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Pending
        );
    }

    #[test]
    fn test_expire_dispute_after_timeout_emits_event_and_allows_refile() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(&env, "Volume is wrong");
        let created = env.ledger().sequence();
        client.flag_score_input(&subject, &input_key, &reason);

        env.ledger()
            .set_sequence_number(created + DEFAULT_DISPUTE_TIMEOUT_LEDGERS);
        client.expire_dispute(&subject, &input_key);

        let events = env.events().all();
        let mut expired_events = 0u32;
        let mut payload_matches = false;
        for i in 0..events.len() {
            let (id, topics, data) = events.get(i).unwrap();
            if id == contract_id && topics.len() == 1 {
                let topic: soroban_sdk::Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
                if topic == symbol_short!("DsptExpr") {
                    expired_events += 1;
                    let payload: (Address, soroban_sdk::Symbol) = data.try_into_val(&env).unwrap();
                    payload_matches = payload.0 == subject && payload.1 == input_key;
                }
            }
        }

        let record = client.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(record.status, DisputeStatus::Expired);
        assert_eq!(record.created_at_ledger, created);
        assert_eq!(expired_events, 1, "expected exactly one DsptExpr event");
        assert!(payload_matches, "DsptExpr payload must name the dispute");

        let reason2 = soroban_sdk::String::from_str(&env, "Still wrong after timeout");
        client.flag_score_input(&subject, &input_key, &reason2);
        let refiled = client.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(refiled.status, DisputeStatus::Pending);
        assert_eq!(refiled.created_at_ledger, env.ledger().sequence());
    }

    #[test]
    fn test_custom_dispute_timeout_is_honored() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.set_dispute_timeout_ledgers(&admin, &5);

        let input_key = soroban_sdk::Symbol::new(&env, "vc_count");
        let reason = soroban_sdk::String::from_str(&env, "VC count is wrong");
        let created = env.ledger().sequence();
        client.flag_score_input(&subject, &input_key, &reason);

        env.ledger().set_sequence_number(created + 4);
        assert_eq!(
            client.try_expire_dispute(&subject, &input_key),
            Err(Ok(CreditOracleError::DisputeNotExpired))
        );

        env.ledger().set_sequence_number(created + 5);
        client.expire_dispute(&subject, &input_key);
        assert_eq!(
            client.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Expired
        );
    }

    #[test]
    fn test_expire_dispute_requires_pending_record() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "repayment");
        assert_eq!(
            client.try_expire_dispute(&subject, &input_key),
            Err(Ok(CreditOracleError::DisputeNotFound))
        );

        let reason = soroban_sdk::String::from_str(&env, "Repayment missing");
        client.flag_score_input(&subject, &input_key, &reason);
        client.resolve_dispute(&subject, &input_key, &true);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + DEFAULT_DISPUTE_TIMEOUT_LEDGERS);
        assert_eq!(
            client.try_expire_dispute(&subject, &input_key),
            Err(Ok(CreditOracleError::DisputeNotFound))
        );
    }

    #[test]
    fn test_expired_dispute_cannot_be_resolved() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(&env, "Volume is wrong");
        let created = env.ledger().sequence();
        client.flag_score_input(&subject, &input_key, &reason);

        env.ledger()
            .set_sequence_number(created + DEFAULT_DISPUTE_TIMEOUT_LEDGERS);
        client.expire_dispute(&subject, &input_key);

        assert_eq!(
            client.try_resolve_dispute(&subject, &input_key, &true),
            Err(Ok(CreditOracleError::DisputeNotFound))
        );
    }

    #[test]
    fn test_set_dispute_timeout_validates_admin_and_value() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let non_admin = Address::generate(&env);
        client.initialize(&admin);

        assert_eq!(
            client.try_set_dispute_timeout_ledgers(&non_admin, &10),
            Err(Ok(CreditOracleError::NotAuthorized))
        );
        assert_eq!(
            client.try_set_dispute_timeout_ledgers(&admin, &0),
            Err(Ok(CreditOracleError::InvalidDisputeTimeout))
        );

        client.set_dispute_timeout_ledgers(&admin, &42);
        assert_eq!(client.get_dispute_timeout_ledgers(), 42);
    }

    #[test]
    fn test_dispute_bond_admin_setter_validates() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let non_admin = Address::generate(&env);
        client.initialize(&admin);

        // Bonds are disabled by default.
        assert_eq!(client.get_dispute_bond(), 0);
        assert!(client.get_dispute_bond_token().is_none());

        assert_eq!(
            client.try_set_dispute_bond(&non_admin, &1),
            Err(Ok(CreditOracleError::NotAuthorized))
        );
        assert_eq!(
            client.try_set_dispute_bond(&admin, &-1),
            Err(Ok(CreditOracleError::InvalidDisputeBondAmount))
        );
        // Enabling a positive bond before configuring a token is rejected.
        assert_eq!(
            client.try_set_dispute_bond(&admin, &100),
            Err(Ok(CreditOracleError::DisputeBondTokenNotConfigured))
        );

        let token_admin = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        assert_eq!(
            client.try_set_dispute_bond_token(&non_admin, &token_id),
            Err(Ok(CreditOracleError::NotAuthorized))
        );
        client.set_dispute_bond_token(&admin, &token_id);
        client.set_dispute_bond(&admin, &100);

        assert_eq!(client.get_dispute_bond(), 100);
        assert_eq!(client.get_dispute_bond_token(), Some(token_id));
    }

    #[test]
    fn test_flag_score_input_escrows_bond_and_refunds_on_accept() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let token_admin = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        StellarAssetClient::new(&env, &token_id).mint(&subject, &1_000);
        let token = TokenClient::new(&env, &token_id);

        client.set_dispute_bond_token(&admin, &token_id);
        client.set_dispute_bond(&admin, &100);

        let input_key = Symbol::new(&env, "tx_stats");
        let reason = String::from_str(&env, "wrong volume");
        client.flag_score_input(&subject, &input_key, &reason);

        // Bond moved from the subject to the contract.
        assert_eq!(token.balance(&subject), 900);
        assert_eq!(token.balance(&contract_id), 100);
        let bond = client
            .get_dispute_bond_record(&subject, &input_key)
            .expect("bond should be escrowed");
        assert_eq!(bond.token, token_id);
        assert_eq!(bond.amount, 100);
        assert_eq!(bond.depositor, subject);

        // Accepted dispute refunds the bond and clears the escrow record.
        client.resolve_dispute(&subject, &input_key, &true);
        assert_eq!(token.balance(&subject), 1_000);
        assert_eq!(token.balance(&contract_id), 0);
        assert!(client
            .get_dispute_bond_record(&subject, &input_key)
            .is_none());
    }

    #[test]
    fn test_rejected_dispute_forfeits_bond() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let token_admin = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        StellarAssetClient::new(&env, &token_id).mint(&subject, &500);
        let token = TokenClient::new(&env, &token_id);

        client.set_dispute_bond_token(&admin, &token_id);
        client.set_dispute_bond(&admin, &100);

        let input_key = Symbol::new(&env, "repayment");
        let reason = String::from_str(&env, "counts look wrong");
        client.flag_score_input(&subject, &input_key, &reason);
        assert_eq!(token.balance(&subject), 400);

        // Rejected dispute forfeits the bond: the tokens stay in the contract.
        client.resolve_dispute(&subject, &input_key, &false);
        assert_eq!(token.balance(&subject), 400);
        assert_eq!(token.balance(&contract_id), 100);
        assert!(client
            .get_dispute_bond_record(&subject, &input_key)
            .is_none());
    }

    #[test]
    fn test_dispute_bond_zero_disables_escrow() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let token_admin = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        StellarAssetClient::new(&env, &token_id).mint(&subject, &1_000);
        let token = TokenClient::new(&env, &token_id);

        client.set_dispute_bond_token(&admin, &token_id);
        client.set_dispute_bond(&admin, &0);

        let input_key = Symbol::new(&env, "vc_count");
        let reason = String::from_str(&env, "count mismatch");
        client.flag_score_input(&subject, &input_key, &reason);

        assert_eq!(token.balance(&subject), 1_000);
        assert_eq!(token.balance(&contract_id), 0);
        assert!(client
            .get_dispute_bond_record(&subject, &input_key)
            .is_none());
    }

    #[test]
    fn test_pending_bond_refund_uses_original_amount_after_config_change() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, CreditOracle);
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let token_admin = Address::generate(&env);
        let token_id = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        StellarAssetClient::new(&env, &token_id).mint(&subject, &1_000);
        let token = TokenClient::new(&env, &token_id);

        client.set_dispute_bond_token(&admin, &token_id);
        client.set_dispute_bond(&admin, &100);

        let input_key = Symbol::new(&env, "tx_stats");
        let reason = String::from_str(&env, "stale volume");
        client.flag_score_input(&subject, &input_key, &reason);

        // Raising the bond after filing must not change the pending refund.
        client.set_dispute_bond(&admin, &250);
        client.resolve_dispute(&subject, &input_key, &true);

        assert_eq!(token.balance(&subject), 1_000);
        assert_eq!(token.balance(&contract_id), 0);
    }

    #[test]
    fn flag_score_input_invalid_key() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let bad_key = soroban_sdk::Symbol::new(&env, "invalid");
        let reason = soroban_sdk::String::from_str(&env, "test");
        let result = client.try_flag_score_input(&subject, &bad_key, &reason);
        assert_eq!(result, Err(Ok(CreditOracleError::InvalidInputKey)));
    }

    #[test]
    fn test_flag_score_input_rejects_duplicate_pending() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "repayment");
        let reason = soroban_sdk::String::from_str(&env, "Repayment not recorded");
        client.flag_score_input(&subject, &input_key, &reason);

        // Second filing with pending status should fail
        let result = client.try_flag_score_input(&subject, &input_key, &reason);
        assert_eq!(result, Err(Ok(CreditOracleError::DisputeAlreadyPending)));
    }

    #[test]
    fn test_resolve_dispute_accepted() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "vc_count");
        let reason = soroban_sdk::String::from_str(&env, "VC count is wrong");
        client.flag_score_input(&subject, &input_key, &reason);

        client.resolve_dispute(&subject, &input_key, &true);

        let record = client.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(record.status, DisputeStatus::Resolved);
    }

    #[test]
    fn test_resolve_dispute_rejected() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(&env, "Tx volume wrong");
        client.flag_score_input(&subject, &input_key, &reason);

        client.resolve_dispute(&subject, &input_key, &false);

        let record = client.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(record.status, DisputeStatus::Rejected);
    }

    #[test]
    fn test_resolve_nonexistent_dispute_fails() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "repayment");
        let result = client.try_resolve_dispute(&subject, &input_key, &true);
        assert_eq!(result, Err(Ok(CreditOracleError::DisputeNotFound)));
    }

    #[test]
    fn test_resolve_already_resolved_dispute_fails() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "repayment");
        let reason = soroban_sdk::String::from_str(&env, "test");
        client.flag_score_input(&subject, &input_key, &reason);
        client.resolve_dispute(&subject, &input_key, &true);

        // Resolving again should fail
        let result = client.try_resolve_dispute(&subject, &input_key, &true);
        assert_eq!(result, Err(Ok(CreditOracleError::DisputeNotFound)));
    }

    #[test]
    fn test_new_dispute_allowed_after_resolution() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(&env, "First dispute");
        client.flag_score_input(&subject, &input_key, &reason);
        client.resolve_dispute(&subject, &input_key, &false); // rejected

        // After rejection, subject can re-file for the same key
        let reason2 = soroban_sdk::String::from_str(&env, "Still wrong after review");
        client.flag_score_input(&subject, &input_key, &reason2);
        let record = client.get_dispute(&subject, &input_key).unwrap();
        assert_eq!(record.status, DisputeStatus::Pending);
    }

    #[test]
    fn test_list_disputes_returns_all_filed() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let r = soroban_sdk::String::from_str(&env, "reason");
        client.flag_score_input(&subject, &soroban_sdk::Symbol::new(&env, "tx_stats"), &r);
        client.flag_score_input(&subject, &soroban_sdk::Symbol::new(&env, "repayment"), &r);

        let disputes = client.list_disputes(&subject);
        assert_eq!(disputes.len(), 2);
    }

    #[test]
    fn test_list_disputes_empty_for_new_subject() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let disputes = client.list_disputes(&subject);
        assert_eq!(disputes.len(), 0);
    }

    #[test]
    fn test_get_dispute_returns_none_when_no_dispute() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "vc_count");
        assert!(client.get_dispute(&subject, &input_key).is_none());
    }

    #[test]
    fn test_flag_score_input_emits_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        let input_key = soroban_sdk::Symbol::new(&env, "tx_stats");
        let reason = soroban_sdk::String::from_str(&env, "inflated volume");
        client.flag_score_input(&subject, &input_key, &reason);

        let events = env.events().all();
        let mut dispute_count = 0u32;
        for i in 0..events.len() {
            let (id, topics, _) = events.get(i).unwrap();
            if id == contract_id && topics.len() == 1 {
                let topic: soroban_sdk::Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
                if topic == symbol_short!("DsptFild") {
                    dispute_count += 1;
                }
            }
        }
        assert_eq!(dispute_count, 1, "expected 1 DsptFild event");
    }

    #[test]
    fn test_vc_type_weight_scoring() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let user = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        // Register type weights
        let premium = Symbol::new(&env, "premium");
        let basic = Symbol::new(&env, "basic");
        client.set_vc_type_weight(&admin, &premium, &200);
        client.set_vc_type_weight(&admin, &basic, &50);

        // Expected VC points per credential:
        //   default_weight * 20 / 100 = 100 * 20 / 100 = 20
        //   premium * 20 / 100        = 200 * 20 / 100 = 40
        //   basic * 20 / 100          =  50 * 20 / 100 = 10
        //   unregistered type         = 100 * 20 / 100 = 20
        //   Total = 90, capped at 100
        let vc1 = BytesN::from_array(&env, &[0u8; 32]);
        client.anchor_vc(&feeder, &user, &vc1, &None);

        let vc2 = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&feeder, &user, &vc2, &Some(premium));

        let vc3 = BytesN::from_array(&env, &[2u8; 32]);
        client.anchor_vc(&feeder, &user, &vc3, &Some(basic));

        let unreg = Symbol::new(&env, "unknown");
        let vc4 = BytesN::from_array(&env, &[3u8; 32]);
        client.anchor_vc(&feeder, &user, &vc4, &Some(unreg));

        let score = client.compute_score(&user);
        let expected = compute_score_pure(90, 0, 0, 0, 0, 0, 40, 30, 30, MIN_SCORE);
        assert_eq!(score, expected);

        let record = client.get_score(&user).unwrap();
        assert_eq!(record.vc_count, 4);
    }

    #[test]
    fn test_vc_weight_stored_in_persistent_with_ttl() {
        use soroban_sdk::testutils::storage::Persistent as _;

        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let premium = Symbol::new(&env, "premium");
        client.set_vc_type_weight(&admin, &premium, &200);
        assert_eq!(client.get_vc_type_weight(&premium), 200);
        assert_eq!(
            client.get_vc_type_weight(&Symbol::new(&env, "unregistered")),
            100
        );

        env.as_contract(&contract_id, || {
            let key = DataKey::VcWeight(premium.clone());
            assert_eq!(
                env.storage().persistent().get::<_, u32>(&key),
                Some(200),
                "weight must live in persistent storage",
            );
            assert_eq!(
                env.storage().persistent().get_ttl(&key),
                PERS_TTL_EXTEND,
                "weight entry must carry the extended TTL",
            );
            assert!(
                !env.storage().instance().has(&key),
                "weight must not bloat the instance entry",
            );
        });
    }

    #[test]
    fn test_legacy_instance_vc_weight_promoted_on_score() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let user = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        // Seed a pre-v3 weight directly in instance storage.
        let premium = Symbol::new(&env, "premium");
        env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .set(&DataKey::VcWeight(premium.clone()), &200u32);
        });
        // Read path falls back to the legacy location.
        assert_eq!(client.get_vc_type_weight(&premium), 200);

        let vc = BytesN::from_array(&env, &[9u8; 32]);
        client.anchor_vc(&feeder, &user, &vc, &Some(premium.clone()));

        // Scoring uses the legacy weight (200 * 20 / 100 = 40 VC points)...
        let score = client.compute_score(&user);
        let expected = compute_score_pure(40, 0, 0, 0, 0, 0, 40, 30, 30, MIN_SCORE);
        assert_eq!(score, expected);

        // ...and promotes the entry to persistent storage.
        env.as_contract(&contract_id, || {
            let key = DataKey::VcWeight(premium.clone());
            assert_eq!(env.storage().persistent().get::<_, u32>(&key), Some(200));
            assert!(!env.storage().instance().has(&key));
        });
        assert_eq!(client.get_vc_type_weight(&premium), 200);
    }

    #[test]
    fn test_migrate_merges_legacy_protocol_counters() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Seed pre-v3 duplicated counters, slightly drifted, at version 2.
        env.as_contract(&contract_id, || {
            env.storage().instance().set(
                &DataKey::ProtocolStats,
                &ProtocolStats {
                    total_subjects_scored: 5,
                    total_repayments_recorded: 7,
                },
            );
            env.storage().instance().set(
                &DataKey::ProtocolMetrics,
                &ProtocolMetrics {
                    total_volume_scored: 1_000,
                    total_borrowers: 6,
                    total_repayments_count: 7,
                },
            );
            env.storage()
                .instance()
                .set(&DataKey::StorageVersion, &2u32);
        });

        // Getters already agree before migration via the merge-on-read.
        assert_eq!(client.get_protocol_stats().total_subjects_scored, 6);
        assert_eq!(client.get_protocol_metrics().total_borrowers, 6);

        client.migrate(&Vec::new(&env));

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_subjects_scored, 6);
        assert_eq!(stats.total_repayments_recorded, 7);
        let metrics = client.get_protocol_metrics();
        assert_eq!(metrics.total_borrowers, 6);
        assert_eq!(metrics.total_volume_scored, 1_000);
        assert_eq!(metrics.total_repayments_count, 7);

        env.as_contract(&contract_id, || {
            assert!(!env.storage().instance().has(&DataKey::ProtocolStats));
            assert!(!env.storage().instance().has(&DataKey::ProtocolMetrics));
            assert_eq!(
                env.storage()
                    .instance()
                    .get::<_, u32>(&DataKey::StorageVersion),
                Some(3)
            );
        });

        // New activity writes only the unified counters; both views move
        // together and migration stays idempotent.
        let subject = Address::generate(&env);
        client.compute_score(&subject);
        assert_eq!(client.get_protocol_stats().total_subjects_scored, 7);
        assert_eq!(client.get_protocol_metrics().total_borrowers, 7);
        client.migrate(&Vec::new(&env));
        assert_eq!(client.get_protocol_stats().total_subjects_scored, 7);
    }

    #[test]
    fn test_set_vc_count_emits_deprecation_event_when_oracle_configured() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let identity_oracle_id = env.register(identity_oracle::IdentityOracle, ());

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        // Configure identity oracle
        client.set_identity_oracle(&admin, &identity_oracle_id);

        // Clear any existing events from setup
        env.events().all().len(); // Just to consume them

        // Call set_vc_count - should emit deprecation warning
        client.set_vc_count(&feeder, &subject, &5);

        // Check for VcCntDep event
        let events = env.events().all();
        let mut found_deprecation_event = false;
        for i in 0..events.len() {
            let (event_contract_id, topics, data) = events.get(i).unwrap();
            if event_contract_id == contract_id && topics.len() == 1 {
                let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
                if topic == symbol_short!("VcCntDep") {
                    let (event_subject, event_count): (Address, u32) =
                        data.try_into_val(&env).unwrap();
                    assert_eq!(event_subject, subject);
                    assert_eq!(event_count, 5);
                    found_deprecation_event = true;
                    break;
                }
            }
        }
        assert!(
            found_deprecation_event,
            "VcCntDep event should be emitted when identity oracle is configured"
        );
    }

    #[test]
    fn test_set_vc_count_does_not_emit_deprecation_event_without_oracle() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);
        let setup_event_count = env.events().all().len();

        client.set_vc_count(&feeder, &subject, &5);

        let events = env.events().all();
        for i in setup_event_count..events.len() {
            let (event_contract_id, topics, _) = events.get(i).unwrap();
            if event_contract_id == contract_id && topics.len() == 1 {
                let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
                assert_ne!(topic, symbol_short!("VcCntDep"));
            }
        }
    }

    // -----------------------------------------------------------------
    // Issue #530: VC recency decay
    // -----------------------------------------------------------------

    #[test]
    fn test_recency_multiplier_full_weight_within_first_day() {
        // age_days uses integer division, so a VC keeps full weight for 24h.
        assert_eq!(recency_multiplier_bps(0, 0, 5, 5_000), 10_000);
        assert_eq!(
            recency_multiplier_bps(0, SECONDS_PER_DAY - 1, 5, 5_000),
            10_000
        );
        // Exactly one day old: the first decay step applies.
        assert_eq!(recency_multiplier_bps(0, SECONDS_PER_DAY, 5, 5_000), 9_995);
    }

    #[test]
    fn test_recency_multiplier_decays_linearly_per_day() {
        // 100 days x 5 bps = 500 bps lost.
        assert_eq!(
            recency_multiplier_bps(0, 100 * SECONDS_PER_DAY, 5, 5_000),
            9_500
        );
        // 365 days x 5 bps = 1_825 bps lost.
        assert_eq!(
            recency_multiplier_bps(0, 365 * SECONDS_PER_DAY, 5, 5_000),
            8_175
        );
    }

    #[test]
    fn test_recency_multiplier_clamps_to_floor() {
        // 5_000 days x 5 bps = 25_000 bps, far past zero: the floor holds.
        let now = 5_000 * SECONDS_PER_DAY;
        assert_eq!(recency_multiplier_bps(0, now, 5, 5_000), 5_000);
        // A zero floor decays all the way down without underflowing.
        assert_eq!(recency_multiplier_bps(0, now, 5, 0), 0);
    }

    #[test]
    fn test_recency_multiplier_saturates_on_extreme_inputs() {
        // Anchored "in the future" (clock skew): age saturates to 0, not underflow.
        assert_eq!(
            recency_multiplier_bps(1_000 * SECONDS_PER_DAY, 0, 5, 5_000),
            10_000
        );
        // Absurd age and decay rate saturate to the floor instead of panicking.
        assert_eq!(recency_multiplier_bps(0, u64::MAX, u32::MAX, 5_000), 5_000);
        // A floor above 10_000 is clamped: decay can never *raise* a VC's value.
        assert_eq!(recency_multiplier_bps(0, 0, 5, u32::MAX), 10_000);
    }

    #[test]
    fn test_apply_recency_bps_scales_points() {
        assert_eq!(apply_recency_bps(20, 10_000), 20);
        assert_eq!(apply_recency_bps(20, 5_000), 10);
        assert_eq!(apply_recency_bps(20, 9_500), 19);
        assert_eq!(apply_recency_bps(20, 0), 0);
        // Widening to u64 keeps the largest input from overflowing.
        assert_eq!(apply_recency_bps(u32::MAX, 10_000), u32::MAX);
    }

    #[test]
    fn test_get_recency_decay_defaults_to_disabled() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let cfg = client.get_recency_decay();
        assert!(!cfg.enabled, "decay must be opt-in");
        assert_eq!(cfg.decay_bps_per_day, DEFAULT_DECAY_BPS_PER_DAY);
        assert_eq!(cfg.min_recency_bps, DEFAULT_MIN_RECENCY_BPS);
        assert_eq!(cfg.decay_floor_score, DEFAULT_DECAY_FLOOR_SCORE);
    }

    #[test]
    fn test_compute_cooldown_getter_and_setter() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        assert_eq!(client.get_compute_cooldown_ledgers(), 1);
        client.set_compute_cooldown_ledgers(&admin, &100);
        assert_eq!(client.get_compute_cooldown_ledgers(), 100);
    }

    #[test]
    fn test_compute_cooldown_setter_rejects_invalid_values() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        assert_eq!(
            client.try_set_compute_cooldown_ledgers(&admin, &0),
            Err(Ok(CreditOracleError::InvalidComputeCooldown))
        );
        assert_eq!(
            client.try_set_compute_cooldown_ledgers(&admin, &(MAX_COMPUTE_COOLDOWN_LEDGERS + 1)),
            Err(Ok(CreditOracleError::InvalidComputeCooldown))
        );
    }

    #[test]
    fn test_set_recency_decay_stores_config() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        client.set_recency_decay(&admin, &true, &10, &2_500, &600);

        let cfg = client.get_recency_decay();
        assert!(cfg.enabled);
        assert_eq!(cfg.decay_bps_per_day, 10);
        assert_eq!(cfg.min_recency_bps, 2_500);
        assert_eq!(cfg.decay_floor_score, 600);
    }

    #[test]
    fn test_set_recency_decay_rejects_non_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let non_admin = Address::generate(&env);
        client.initialize(&admin);

        let result = client.try_set_recency_decay(&non_admin, &true, &5, &5_000, &600);
        assert_eq!(result, Err(Ok(CreditOracleError::NotAuthorized)));
    }

    #[test]
    fn test_set_recency_decay_rejects_floor_above_full_weight() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let result = client.try_set_recency_decay(&admin, &true, &5, &10_001, &600);
        assert_eq!(result, Err(Ok(CreditOracleError::InvalidRecencyConfig)));

        let result = client.try_set_recency_decay(&admin, &true, &5, &5_000, &(MAX_SCORE + 1));
        assert_eq!(result, Err(Ok(CreditOracleError::InvalidRecencyConfig)));

        // The rejected call must not have mutated stored config.
        assert!(!client.get_recency_decay().enabled);
    }

    #[test]
    fn test_recency_decay_ignored_without_identity_oracle() {
        // The local VcList path has no `anchored_at`, so enabling decay must
        // leave the score untouched (backward compatibility).
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let user = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        env.ledger().set_timestamp(1_700_000_000);
        for i in 0..3u8 {
            client.anchor_vc(&feeder, &user, &BytesN::from_array(&env, &[i; 32]), &None);
        }

        let before = client.compute_score(&user);

        client.set_recency_decay(&admin, &true, &5, &5_000, &DEFAULT_DECAY_FLOOR_SCORE);
        // Age the ledger by 5 years and recompute.
        env.ledger().set_timestamp(1_700_000_000 + 1_825 * 86_400);
        env.ledger()
            .set_sequence_number(env.ledger().sequence() + 1);
        let after = client.compute_score(&user);

        assert_eq!(
            before, after,
            "decay must be a no-op when anchored_at is unavailable"
        );
    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// Issue #530 acceptance criterion: monotonically younger credentials
        /// produce a higher or equal score under the same decay configuration.
        #[test]
        fn proptest_younger_credentials_score_at_least_as_high(
            younger_age_days in 0u64..3_650,
            extra_age_days in 0u64..3_650,
            decay_bps_per_day in 0u32..100,
            min_recency_bps in 0u32..=10_000,
            vc_count in 1u32..=5,
            type_weight in 0u32..=300,
        ) {
            let now = 10_000u64 * SECONDS_PER_DAY;
            let younger_anchor = now - younger_age_days * SECONDS_PER_DAY;
            let older_anchor = now - (younger_age_days + extra_age_days) * SECONDS_PER_DAY;
            prop_assert!(older_anchor <= younger_anchor);

            // Mirrors the per-VC arithmetic in `compute_score`.
            let base_points = 20u32.saturating_mul(type_weight) / 100;
            let vc_points_at = |anchored_at: u64| -> u32 {
                let bps = recency_multiplier_bps(
                    anchored_at,
                    now,
                    decay_bps_per_day,
                    min_recency_bps,
                );
                apply_recency_bps(base_points, bps)
                    .saturating_mul(vc_count)
                    .min(100)
            };
            let score_at = |anchored_at: u64| -> u32 {
                compute_score_pure(
                    vc_points_at(anchored_at),
                    3_000_000_000,
                    7,
                    8,
                    10,
                    3_000_000_000,
                    40,
                    30,
                    30,
                    MIN_SCORE,
                )
            };

            // The multiplier is monotonic in `anchored_at` ...
            prop_assert!(
                recency_multiplier_bps(younger_anchor, now, decay_bps_per_day, min_recency_bps)
                    >= recency_multiplier_bps(older_anchor, now, decay_bps_per_day, min_recency_bps)
            );
            // ... and so is the resulting score.
            prop_assert!(score_at(younger_anchor) >= score_at(older_anchor));
        }
    }

    // -----------------------------------------------------------------
    // Issues #1326 / #1327 / #1329: VC list cap, feeder/lender
    // pagination, and typed-error / pause / validation hardening.
    // -----------------------------------------------------------------

    #[test]
    fn test_anchor_vc_enforces_max_vc_list_size() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let user = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        // Anchoring up to the cap succeeds (distinct vc_ids).
        for i in 0..MAX_VC_LIST_SIZE {
            client.anchor_vc(
                &feeder,
                &user,
                &BytesN::from_array(&env, &[i as u8; 32]),
                &None,
            );
        }
        assert_eq!(client.get_vc_list(&user).len(), MAX_VC_LIST_SIZE);

        // Re-anchoring an already-listed vc_id stays a no-op at the cap.
        assert!(client
            .try_anchor_vc(&feeder, &user, &BytesN::from_array(&env, &[0u8; 32]), &None)
            .is_ok());
        assert_eq!(client.get_vc_list(&user).len(), MAX_VC_LIST_SIZE);

        // A new vc_id beyond the cap is rejected and not stored.
        assert_eq!(
            client.try_anchor_vc(
                &feeder,
                &user,
                &BytesN::from_array(&env, &[200u8; 32]),
                &None
            ),
            Err(Ok(CreditOracleError::VCLimitReached))
        );
        assert_eq!(client.get_vc_list(&user).len(), MAX_VC_LIST_SIZE);
    }

    #[test]
    fn test_set_vc_count_extends_persistent_ttl() {
        use soroban_sdk::testutils::storage::Persistent as _;

        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        client.set_vc_count(&feeder, &subject, &5);

        env.as_contract(&contract_id, || {
            let key = DataKey::VcCount(subject.clone());
            assert_eq!(env.storage().persistent().get::<_, u32>(&key), Some(5));
            assert_eq!(
                env.storage().persistent().get_ttl(&key),
                PERS_TTL_EXTEND,
                "VcCount entry must carry the extended TTL",
            );
        });
    }

    #[test]
    fn test_get_feeders_paginated_and_count() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Empty: count 0 and every page empty, including out-of-range.
        assert_eq!(client.get_feeder_count(), 0);
        assert_eq!(client.get_feeders_paginated(&0, &10), Vec::new(&env));
        assert_eq!(client.get_feeders_paginated(&5, &10), Vec::new(&env));

        let mut feeders = Vec::new(&env);
        for _ in 0..5 {
            let feeder = Address::generate(&env);
            client.register_feeder(&admin, &feeder);
            feeders.push_back(feeder);
        }
        assert_eq!(client.get_feeder_count(), 5);
        assert_eq!(
            client.get_feeders_paginated(&0, &2),
            Vec::from_array(&env, [feeders.get(0).unwrap(), feeders.get(1).unwrap()])
        );
        assert_eq!(
            client.get_feeders_paginated(&2, &2),
            Vec::from_array(&env, [feeders.get(2).unwrap(), feeders.get(3).unwrap()])
        );
        // Partial final page, exact-end offset, out-of-range offset, and
        // zero limit.
        assert_eq!(
            client.get_feeders_paginated(&4, &2),
            Vec::from_array(&env, [feeders.get(4).unwrap()])
        );
        assert_eq!(client.get_feeders_paginated(&5, &2), Vec::new(&env));
        assert_eq!(client.get_feeders_paginated(&100, &10), Vec::new(&env));
        assert_eq!(client.get_feeders_paginated(&0, &0), Vec::new(&env));

        // Deregistered tombstones are filtered before slicing: the count
        // drops and later feeders shift into the vacated page positions,
        // matching `list_feeders` exactly.
        client.deregister_feeder(&admin, &feeders.get(1).unwrap());
        assert_eq!(client.get_feeder_count(), 4);
        assert_eq!(client.get_feeders_paginated(&0, &10), client.list_feeders());
        assert_eq!(
            client.get_feeders_paginated(&1, &2),
            Vec::from_array(&env, [feeders.get(2).unwrap(), feeders.get(3).unwrap()])
        );
    }

    #[test]
    fn test_get_lenders_paginated_and_count() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        assert_eq!(client.get_lender_count(), 0);
        assert_eq!(client.get_lenders_paginated(&0, &10), Vec::new(&env));
        assert_eq!(client.get_lenders_paginated(&5, &10), Vec::new(&env));

        let mut lenders = Vec::new(&env);
        for _ in 0..3 {
            let lender = Address::generate(&env);
            client.register_lender(&admin, &lender);
            lenders.push_back(lender);
        }
        assert_eq!(client.get_lender_count(), 3);
        assert_eq!(
            client.get_lenders_paginated(&0, &2),
            Vec::from_array(&env, [lenders.get(0).unwrap(), lenders.get(1).unwrap()])
        );
        // Partial final page and out-of-range offset.
        assert_eq!(
            client.get_lenders_paginated(&2, &2),
            Vec::from_array(&env, [lenders.get(2).unwrap()])
        );
        assert_eq!(client.get_lenders_paginated(&3, &2), Vec::new(&env));
        assert_eq!(client.get_lenders_paginated(&100, &10), Vec::new(&env));

        client.deregister_lender(&admin, &lenders.get(0).unwrap());
        assert_eq!(client.get_lender_count(), 2);
        assert_eq!(client.get_lenders_paginated(&0, &10), client.list_lenders());
        assert_eq!(
            client.get_lenders_paginated(&0, &1),
            Vec::from_array(&env, [lenders.get(1).unwrap()])
        );
    }

    #[test]
    fn test_get_feeders_and_lenders_paginated_cap_limit_at_50() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Seed 55 active feeders and lenders directly in storage (the
        // append-only index plus trusted flags, exactly as registration
        // would leave them) instead of 110 register calls.
        let mut feeders = Vec::new(&env);
        let mut lenders = Vec::new(&env);
        for _ in 0..55 {
            feeders.push_back(Address::generate(&env));
            lenders.push_back(Address::generate(&env));
        }
        env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .set(&DataKey::FeedersIndex, &feeders);
            for feeder in feeders.iter() {
                env.storage()
                    .persistent()
                    .set(&DataKey::TrustedFeeder(feeder), &true);
            }
            env.storage()
                .persistent()
                .set(&DataKey::LendersIndex, &lenders);
            for lender in lenders.iter() {
                env.storage()
                    .persistent()
                    .set(&DataKey::TrustedLender(lender), &true);
            }
        });

        assert_eq!(client.get_feeder_count(), 55);
        let feeder_page = client.get_feeders_paginated(&0, &100);
        assert_eq!(feeder_page.len(), MAX_FEEDER_PAGE_LIMIT);
        assert_eq!(feeder_page.get(0).unwrap(), feeders.get(0).unwrap());
        assert_eq!(client.get_feeders_paginated(&50, &100).len(), 5);

        assert_eq!(client.get_lender_count(), 55);
        let lender_page = client.get_lenders_paginated(&0, &100);
        assert_eq!(lender_page.len(), MAX_LENDER_PAGE_LIMIT);
        assert_eq!(lender_page.get(0).unwrap(), lenders.get(0).unwrap());
        assert_eq!(client.get_lenders_paginated(&50, &100).len(), 5);
    }

    #[test]
    fn test_flag_score_input_rejects_oversized_reason() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);

        // Exactly at the cap is accepted.
        let max_reason = "r".repeat(MAX_REASON_LEN as usize);
        let reason = String::from_str(&env, &max_reason);
        client.flag_score_input(&subject, &Symbol::new(&env, "tx_stats"), &reason);

        // One byte over the cap is rejected and records no dispute.
        let oversized = "r".repeat((MAX_REASON_LEN + 1) as usize);
        let reason = String::from_str(&env, &oversized);
        let input_key = Symbol::new(&env, "repayment");
        assert_eq!(
            client.try_flag_score_input(&subject, &input_key, &reason),
            Err(Ok(CreditOracleError::ReasonTooLong))
        );
        assert!(client.get_dispute(&subject, &input_key).is_none());
    }

    #[test]
    fn test_update_tx_stats_rejects_negative_volume() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        let stats = TxStats {
            volume_30d: -1,
            tx_count_30d: 1,
            avg_counterparties: 1,
        };
        assert_eq!(
            client.try_update_tx_stats(&feeder, &subject, &stats),
            Err(Ok(CreditOracleError::InvalidAmount))
        );
        let stored: Option<TxStats> = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::TxStats(subject.clone()))
        });
        assert_eq!(stored, None);

        // Zero volume is the accepted boundary.
        let stats = TxStats {
            volume_30d: 0,
            tx_count_30d: 0,
            avg_counterparties: 0,
        };
        assert!(client
            .try_update_tx_stats(&feeder, &subject, &stats)
            .is_ok());
    }

    #[test]
    fn test_batch_update_tx_stats_rejects_negative_volume_atomically() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject1 = Address::generate(&env);
        let subject2 = Address::generate(&env);
        client.initialize(&admin);
        client.register_feeder(&admin, &feeder);

        let mut entries = Vec::new(&env);
        entries.push_back(SubjectTxStatsEntry {
            subject: subject1.clone(),
            stats: TxStats {
                volume_30d: 10_000,
                tx_count_30d: 1,
                avg_counterparties: 1,
            },
        });
        entries.push_back(SubjectTxStatsEntry {
            subject: subject2.clone(),
            stats: TxStats {
                volume_30d: -5,
                tx_count_30d: 1,
                avg_counterparties: 1,
            },
        });

        assert_eq!(
            client.try_batch_update_tx_stats(&feeder, &entries),
            Err(Ok(CreditOracleError::InvalidAmount))
        );
        // The whole batch is rejected: even the valid first entry is not
        // stored.
        for subject in [subject1, subject2] {
            let stored: Option<TxStats> = env.as_contract(&contract_id, || {
                env.storage()
                    .persistent()
                    .get(&DataKey::TxStats(subject.clone()))
            });
            assert_eq!(stored, None);
        }
    }

    #[test]
    fn test_paused_propose_weights_and_flag_score_input_rejected() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.pause(&admin);

        assert_eq!(
            client.try_propose_weights(&ScoringWeights {
                vc_weight: 40,
                tx_weight: 30,
                repayment_weight: 30,
            }),
            Err(Ok(CreditOracleError::ContractPaused))
        );
        assert_eq!(
            client.try_flag_score_input(
                &subject,
                &Symbol::new(&env, "tx_stats"),
                &String::from_str(&env, "Volume is wrong"),
            ),
            Err(Ok(CreditOracleError::ContractPaused))
        );

        // Unpausing restores both paths.
        client.unpause(&admin);
        client.flag_score_input(
            &subject,
            &Symbol::new(&env, "tx_stats"),
            &String::from_str(&env, "Volume is wrong"),
        );
    }

    #[test]
    fn test_paused_resolve_and_expire_dispute_rejected() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.set_dispute_timeout_ledgers(&admin, &5);

        let input_key = Symbol::new(&env, "tx_stats");
        let created = env.ledger().sequence();
        client.flag_score_input(
            &subject,
            &input_key,
            &String::from_str(&env, "Volume is wrong"),
        );
        // Move past the dispute timeout so expiry would otherwise succeed.
        env.ledger().set_sequence_number(created + 5);

        client.pause(&admin);
        assert_eq!(
            client.try_resolve_dispute(&subject, &input_key, &true),
            Err(Ok(CreditOracleError::ContractPaused))
        );
        assert_eq!(
            client.try_expire_dispute(&subject, &input_key),
            Err(Ok(CreditOracleError::ContractPaused))
        );
        assert_eq!(
            client.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Pending
        );

        client.unpause(&admin);
        client.expire_dispute(&subject, &input_key);
        assert_eq!(
            client.get_dispute(&subject, &input_key).unwrap().status,
            DisputeStatus::Expired
        );
    }

    #[test]
    fn test_accept_admin_without_pending_admin_returns_no_pending_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let new_admin = Address::generate(&env);
        client.initialize(&admin);

        assert_eq!(
            client.try_accept_admin(&new_admin),
            Err(Ok(CreditOracleError::NoPendingAdmin))
        );
        assert_eq!(client.get_admin(), Some(admin));
    }

    #[test]
    fn test_admin_fns_before_initialize_return_not_initialized() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(CreditOracle, ());
        let client = CreditOracleClient::new(&env, &contract_id);

        // Deliberately no `initialize` call.
        let admin = Address::generate(&env);
        let feeder = Address::generate(&env);
        let subject = Address::generate(&env);

        assert_eq!(
            client.try_register_feeder(&admin, &feeder),
            Err(Ok(CreditOracleError::NotInitialized))
        );
        assert_eq!(
            client.try_pause(&admin),
            Err(Ok(CreditOracleError::NotInitialized))
        );
        assert_eq!(
            client.try_propose_weights(&ScoringWeights {
                vc_weight: 40,
                tx_weight: 30,
                repayment_weight: 30,
            }),
            Err(Ok(CreditOracleError::NotInitialized))
        );
        assert_eq!(
            client.try_resolve_dispute(&subject, &Symbol::new(&env, "tx_stats"), &true),
            Err(Ok(CreditOracleError::NotInitialized))
        );
    }
}
