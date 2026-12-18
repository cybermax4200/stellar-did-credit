#![no_std]
//! Identity oracle contract for the Stellar DID Credit protocol.
//!
//! Manages trusted credential issuers, DID document anchoring, and
//! verifiable credential (VC) lifecycle â€” including anchoring, revocation,
//! and active-count queries used by the credit-oracle.
#[cfg(test)]
extern crate std;
// `IdentityVCRecord` is shared with the credit-oracle, which decodes the
// `get_vc_details` return value as this same type (issue #932).
pub use credit_oracle_types::{CredentialType, IdentityVCRecord};
use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, Address, BytesN, Env,
    IntoVal, String, Symbol, TryFromVal, Val, Vec,
};

// ---------------------------------------------------------------------------
// Auth helper
// ---------------------------------------------------------------------------

/// Load the stored admin address and call `require_auth()` on it.
///
/// This is the single canonical admin-auth pattern used by every admin-gated
/// function in this contract:
///
/// 1. Read the `Admin` key from instance storage (panics if not yet
///    initialized, which should never happen in normal operation).
/// 2. Call `require_auth()` so Soroban validates the invoker's signature.
/// 3. Return the address so callers can compare it against the `admin`
///    parameter passed in by the caller.
///
/// All admin functions call this helper instead of duplicating the two-step
/// lookup + auth inline.
fn require_admin(env: &Env) -> Address {
    let admin: Address = env
        .storage()
        .instance()
        .get(&DataKey::Admin)
        .expect("not initialized");
    admin.require_auth();
    admin
}

fn ensure_not_paused(env: &Env) -> Result<(), IdentityOracleError> {
    if env
        .storage()
        .instance()
        .get(&DataKey::Paused)
        .unwrap_or(false)
    {
        Err(IdentityOracleError::ContractPaused)
    } else {
        Ok(())
    }
}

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

fn validate_revocation_registry_ref(env: &Env, registry_id: &Address) -> bool {
    let dummy_hash = BytesN::from_array(env, &[0u8; 32]);
    validate_contract_function::<bool>(
        env,
        registry_id,
        Symbol::new(env, "is_revoked"),
        soroban_sdk::vec![env, dummy_hash.into_val(env)],
    )
}

// â”€â”€ Persistent TTL constants â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
// Persistent entries are extended to ~30 days on every write.
//
// Threshold: if remaining TTL drops below this, extend.
// Extend to: the new TTL value in ledger counts (â‰ˆ5 s/ledger).
//
const PERS_TTL_THRESHOLD: u32 = 120_960; // ~7 days
const PERS_TTL_EXTEND: u32 = 518_400; // ~30 days

/// Error types for the identity-oracle contract.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum IdentityOracleError {
    /// Contract is already initialized.
    AlreadyInitialized = 1,
    /// Caller is not authorized to perform this action.
    NotAuthorized = 2,
    /// Issuer is not registered as a trusted issuer.
    IssuerNotRegistered = 3,
    /// The provided CID is invalid.
    InvalidCID = 4,
    /// No pending admin proposal exists.
    NoPendingAdmin = 5,
    /// A VC with the same hash has already been anchored for this subject.
    DuplicateVC = 6,
    /// No matching VC record was found for the given hash/issuer.
    VCNotFound = 7,
    /// The contract is currently paused and cannot accept writes.
    ContractPaused = 8,
    /// The provided revocation registry contract is invalid or did not respond.
    InvalidRevocationRegistry = 9,
    /// The subject has reached the maximum number of active VCs allowed.
    VCLimitReached = 10,
    /// The issuer tier weight is not within the valid range.
    InvalidIssuerTier = 11,
    /// The deactivation reason exceeds the maximum allowed length.
    ReasonTooLong = 12,
    /// The issuer cannot delegate credential management to itself.
    InvalidIssuerDelegate = 13,
    /// The issuer delegate is already authorized.
    IssuerDelegateAlreadyExists = 14,
    /// The issuer delegate is not currently authorized.
    IssuerDelegateNotFound = 15,
    /// The subject's anchor list has reached the maximum total number of
    /// entries (active plus revoked) allowed.
    TotalVCLimitReached = 16,
    /// The subject's DID has been deactivated.
    SubjectDeactivated = 17,
    /// The batch exceeds the maximum number of entries per call.
    BatchTooLarge = 18,
}

/// Maximum number of active (non-revoked) VCs a subject can have anchored.
/// Prevents unbounded Vec growth and gas exhaustion on read paths.
const MAX_VCS_PER_SUBJECT: u32 = 100;

/// Maximum total number of VC anchor entries (active plus revoked) stored
/// per subject. `MAX_VCS_PER_SUBJECT` alone does not bound the stored
/// vector: repeatedly anchoring and revoking credentials keeps the active
/// count under its cap while `VCAnchors(subject)` grows without limit, and
/// every read path linearly scans that vector. This hard cap bounds the
/// entry size; once reached, anchoring a new credential fails with
/// `TotalVCLimitReached` even if some existing entries are revoked.
/// Re-anchoring an already-anchored hash is rejected with `DuplicateVC`.
const MAX_TOTAL_VC_ANCHORS: u32 = 200;

/// Aggregate protocol-level counters stored in instance storage.
///
/// Updated on every write operation to provide on-chain operational metrics
/// without requiring an external indexer.
#[contracttype]
#[derive(Clone, Default)]
pub struct ProtocolStats {
    /// Total number of DID documents anchored (via `anchor_did`).
    pub total_dids_anchored: u64,
    /// Total number of verifiable credentials anchored (via `anchor_vc` / `anchor_vc_typed`).
    pub total_vcs_anchored: u64,
    /// Total number of verifiable credentials revoked (via `mark_vc_revoked` / `deactivate_did`).
    pub total_vcs_revoked: u64,
}

/// Storage key variants for the identity-oracle contract.
#[contracttype]
pub enum DataKey {
    /// The contract administrator address.
    Admin,
    /// Whether the contract is currently paused for writes.
    Paused,
    /// Pending contract admin address for two-step transfer.
    PendingAdmin,
    /// Version of the storage layout.
    StorageVersion,
    /// Legacy single-entry index of trusted issuers (`Vec<Address>`).
    /// Superseded by the indexed `IssuerIndex` / `IssuerCount` entries;
    /// retained only so `migrate()` can read pre-v3 state. Never written
    /// by current code and removed by migration.
    IssuersIndex,
    /// Trusted issuer at the given position in registration order.
    /// Entries `0..IssuerCount` hold exactly the currently-trusted set:
    /// `register_issuer` appends, `deregister_issuer` shifts later entries
    /// down so ordering is preserved.
    IssuerIndex(u32),
    /// Number of `IssuerIndex` entries, i.e. the currently-trusted issuer
    /// count. Absent only on pre-v3 deployments that have not run
    /// `migrate()` yet.
    IssuerCount,
    /// Whether the given address is a *currently* trusted credential issuer.
    /// Present and `true` while registered; present and `false` once
    /// deregistered (a tombstone, not removed) so re-registration can be
    /// told apart from first-time registration without rescanning
    /// `IssuersIndex`.
    TrustedIssuer(Address),
    /// Whether `delegate` is authorized to manage credentials for `issuer`.
    IssuerDelegate(Address, Address),
    /// The DID document hash anchored for the given subject address.
    DIDDocument(Address),
    /// The list of VC anchors associated with the given subject address.
    VCAnchors(Address),
    /// Cached count of active, non-revoked VC anchors for the subject.
    ///
    /// This counter is seeded lazily from `VCAnchors(Address)` for legacy
    /// subjects and then maintained incrementally on `anchor_vc` and
    /// `mark_vc_revoked`.
    ActiveVCCount(Address),
    /// The ID of the revocation registry contract.
    RevocationRegistryId,
    /// Issuer trust multiplier in basis points (100 = 1Ã—). Defaults to 100 when unset.
    IssuerTier(Address),
    /// Credential type label for a subject's anchored VC hash.
    VCCredentialType(Address, BytesN<32>),
    /// Aggregate protocol-level counters.
    ProtocolStats,
    /// Whether the subject has voluntarily deactivated their identity.
    /// When set to `true`, `is_verified` returns `false` and credit scores
    /// are suppressed. Reversible via `reactivate_identity`.
    Deactivated(Address),
    /// Ledger sequence number when the subject's on-chain identity state last
    /// changed (DID anchored/updated, VC anchored or revoked, or identity
    /// deactivated/reactivated). Written on every identity mutation so the
    /// credit-oracle can stamp cached scores stale when
    /// `ScoreRecord.computed_at_ledger < get_last_state_change_ledger`.
    LastStateChange(Address),
}

const INSTANCE_BUMP_THRESHOLD: u32 = 5000;
const INSTANCE_BUMP_AMOUNT: u32 = 500_000;

/// Default issuer trust multiplier: 100 basis points (1Ã—).
pub const DEFAULT_ISSUER_TIER_BPS: u32 = 100;
/// Maximum allowed issuer trust multiplier.
pub const MAX_ISSUER_TIER_BPS: u32 = 300;

/// Maximum allowed CID length in bytes.
pub const MAX_CID_LENGTH: u32 = 128;

/// Maximum allowed deactivation reason length in bytes.
pub const MAX_DEACTIVATION_REASON_LENGTH: u32 = 256;

/// Maximum number of trusted issuers returned by a single paginated query.
pub const MAX_ISSUER_PAGE_LIMIT: u32 = 50;

/// Maximum number of credential hashes accepted by a single `batch_verify_vc`
/// call. Each hash costs a linear scan of the subject's anchors plus a
/// cross-contract revocation check, so an unbounded batch can exhaust the
/// Soroban CPU / read-entry budget for the whole invocation.
pub const MAX_VERIFY_BATCH_SIZE: u32 = 50;

fn generic_credential_type(_env: &Env) -> CredentialType {
    symbol_short!("generic")
}

fn get_stored_credential_type(
    env: &Env,
    subject: &Address,
    vc_hash: &BytesN<32>,
) -> CredentialType {
    env.storage()
        .persistent()
        .get(&DataKey::VCCredentialType(subject.clone(), vc_hash.clone()))
        .unwrap_or(generic_credential_type(env))
}

#[allow(dead_code)]
fn store_credential_type(
    env: &Env,
    subject: &Address,
    vc_hash: &BytesN<32>,
    credential_type: CredentialType,
) {
    let key = DataKey::VCCredentialType(subject.clone(), vc_hash.clone());
    env.storage().persistent().set(&key, &credential_type);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
}

/// Returns true if `s` starts with `prefix`.
///
/// Uses `copy_into_slice` â€” the only byte-level accessor on
/// `soroban_sdk::String` in SDK v22 â€” to extract the relevant bytes into a
/// fixed-size stack buffer before comparing.
fn cid_starts_with(_env: &Env, s: &String, prefix: &String) -> bool {
    let plen = prefix.len() as usize;
    let slen = s.len() as usize;
    if slen < plen {
        return false;
    }
    // Stack buffers sized to the maximum CID length we ever accept.
    let mut s_buf = [0u8; MAX_CID_LENGTH as usize];
    let mut p_buf = [0u8; MAX_CID_LENGTH as usize];
    s.copy_into_slice(&mut s_buf[..slen]);
    prefix.copy_into_slice(&mut p_buf[..plen]);
    s_buf[..plen] == p_buf[..plen]
}

fn require_issuer_or_delegate_auth(
    env: &Env,
    issuer: &Address,
    actor: &Address,
) -> Result<(), IdentityOracleError> {
    if actor != issuer {
        let key = DataKey::IssuerDelegate(issuer.clone(), actor.clone());
        let is_delegate: bool = env.storage().persistent().get(&key).unwrap_or(false);
        if !is_delegate {
            return Err(IdentityOracleError::NotAuthorized);
        }
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
    }
    actor.require_auth();
    Ok(())
}

fn anchor_vc_core(
    env: &Env,
    issuer: Address,
    actor: Address,
    subject: Address,
    vc_hash: BytesN<32>,
    credential_type: Symbol,
) -> Result<(), IdentityOracleError> {
    ensure_not_paused(env)?;
    require_issuer_or_delegate_auth(env, &issuer, &actor)?;

    let is_trusted: bool = env
        .storage()
        .persistent()
        .get(&DataKey::TrustedIssuer(issuer.clone()))
        .unwrap_or(false);
    if !is_trusted {
        return Err(IdentityOracleError::IssuerNotRegistered);
    }

    if IdentityOracle::is_deactivated(env.clone(), subject.clone()) {
        return Err(IdentityOracleError::SubjectDeactivated);
    }

    let key = DataKey::VCAnchors(subject.clone());
    let mut anchors: Vec<IdentityVCRecord> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or(Vec::new(env));

    // Credential types are keyed by (subject, hash), so allowing another
    // issuer to reuse a hash would overwrite the original issuer's type.
    // Reserve the hash even after revocation to keep historical records
    // unambiguous. Check before writing types, counts, or events.
    for record in anchors.iter() {
        if record.vc_hash == vc_hash {
            return Err(IdentityOracleError::DuplicateVC);
        }
    }

    if anchors.len() >= MAX_TOTAL_VC_ANCHORS {
        return Err(IdentityOracleError::TotalVCLimitReached);
    }

    let active_count: u32 = anchors
        .iter()
        .filter(|record| !record.revoked && !is_record_revoked(env, record))
        .count() as u32;
    if active_count >= MAX_VCS_PER_SUBJECT {
        return Err(IdentityOracleError::VCLimitReached);
    }

    let record = IdentityVCRecord {
        vc_hash: vc_hash.clone(),
        issuer: issuer.clone(),
        anchored_at: env.ledger().timestamp(),
        revoked: false,
    };
    let is_active = !is_record_revoked(env, &record);

    store_credential_type(env, &subject, &vc_hash, credential_type);

    anchors.push_back(record);
    env.storage().persistent().set(&key, &anchors);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
    record_last_state_change(env, &subject);

    if let Some(mut active_count) = load_active_vc_count(env, &subject) {
        if is_active {
            active_count = active_count
                .checked_add(1)
                .expect("active VC count overflow");
        }
        let active_key = DataKey::ActiveVCCount(subject.clone());
        env.storage().persistent().set(&active_key, &active_count);
        env.storage()
            .persistent()
            .extend_ttl(&active_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
    } else {
        seed_active_vc_count(env, &subject);
    }

    increment_vcs_anchored(env);
    env.events()
        .publish((symbol_short!("VCAnch"),), (issuer, subject, vc_hash));
    Ok(())
}

fn mark_vc_revoked_core(
    env: &Env,
    issuer: Address,
    actor: Address,
    subject: Address,
    vc_hash: BytesN<32>,
) -> Result<(), IdentityOracleError> {
    ensure_not_paused(env)?;
    require_issuer_or_delegate_auth(env, &issuer, &actor)?;
    let key = DataKey::VCAnchors(subject.clone());
    let anchors: Vec<IdentityVCRecord> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or(Vec::new(env));

    let mut found = false;
    let mut transitioned_to_revoked = false;
    let mut updated = Vec::new(env);
    for mut record in anchors.iter() {
        if record.vc_hash == vc_hash && record.issuer == issuer {
            if !record.revoked {
                transitioned_to_revoked = true;
            }
            record.revoked = true;
            found = true;
        }
        updated.push_back(record);
    }

    if !found {
        return Err(IdentityOracleError::VCNotFound);
    }

    env.storage().persistent().set(&key, &updated);
    if transitioned_to_revoked {
        record_last_state_change(env, &subject);
        increment_vcs_revoked(env, 1);
        env.events().publish(
            (symbol_short!("VCRev"),),
            (issuer.clone(), subject.clone(), vc_hash.clone()),
        );
        if let Some(mut active_count) = load_active_vc_count(env, &subject) {
            active_count = active_count
                .checked_sub(1)
                .expect("active VC count underflow");
            let active_key = DataKey::ActiveVCCount(subject.clone());
            env.storage().persistent().set(&active_key, &active_count);
            env.storage()
                .persistent()
                .extend_ttl(&active_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        } else {
            seed_active_vc_count(env, &subject);
        }
    } else if load_active_vc_count(env, &subject).is_none() {
        seed_active_vc_count(env, &subject);
    }
    env.storage()
        .persistent()
        .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
    Ok(())
}

#[contract]
pub struct IdentityOracle;

/// Number of indexed issuer entries, or `None` on a pre-v3 deployment that
/// has not run `migrate()` (or a write path that lazily migrates) yet.
fn issuer_index_count(env: &Env) -> Option<u32> {
    env.storage().persistent().get(&DataKey::IssuerCount)
}

/// Convert the legacy single-entry `IssuersIndex` vector into indexed
/// `IssuerIndex` entries plus `IssuerCount`. No-op once migrated.
///
/// Only currently-trusted issuers are carried over, in their existing
/// order, so `IssuerCount` is exactly the active issuer count and
/// `get_issuer_count` stays O(1). The legacy entry is removed.
fn migrate_issuers_index(env: &Env) {
    if issuer_index_count(env).is_some() {
        return;
    }
    let legacy: Vec<Address> = env
        .storage()
        .persistent()
        .get(&DataKey::IssuersIndex)
        .unwrap_or(Vec::new(env));

    let mut count: u32 = 0;
    for issuer in legacy.iter() {
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedIssuer(issuer.clone()))
            .unwrap_or(false);
        if is_trusted {
            let key = DataKey::IssuerIndex(count);
            env.storage().persistent().set(&key, &issuer);
            env.storage()
                .persistent()
                .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            count += 1;
        }
    }
    env.storage()
        .persistent()
        .set(&DataKey::IssuerCount, &count);
    env.storage().persistent().extend_ttl(
        &DataKey::IssuerCount,
        PERS_TTL_THRESHOLD,
        PERS_TTL_EXTEND,
    );
    env.storage().persistent().remove(&DataKey::IssuersIndex);
}

/// Currently-trusted issuers in registration order, read from the indexed
/// entries. Falls back to filtering the legacy vector on pre-v3 deployments
/// that have not migrated yet, so read paths stay correct in the window
/// between a WASM upgrade and the admin calling `migrate()`.
fn get_active_issuers(env: &Env) -> Vec<Address> {
    if let Some(count) = issuer_index_count(env) {
        let mut active = Vec::new(env);
        for i in 0..count {
            let issuer: Address = env
                .storage()
                .persistent()
                .get(&DataKey::IssuerIndex(i))
                .expect("issuer index entry missing");
            active.push_back(issuer);
        }
        return active;
    }

    let ever_registered: Vec<Address> = env
        .storage()
        .persistent()
        .get(&DataKey::IssuersIndex)
        .unwrap_or(Vec::new(env));

    let mut active = Vec::new(env);
    for issuer in ever_registered.iter() {
        let is_trusted: bool = env
            .storage()
            .persistent()
            .get(&DataKey::TrustedIssuer(issuer.clone()))
            .unwrap_or(false);
        if is_trusted {
            active.push_back(issuer);
        }
    }
    active
}

fn load_protocol_stats(env: &Env) -> ProtocolStats {
    env.storage()
        .instance()
        .get(&DataKey::ProtocolStats)
        .unwrap_or_default()
}

fn save_protocol_stats(env: &Env, stats: &ProtocolStats) {
    env.storage().instance().set(&DataKey::ProtocolStats, stats);
}

fn increment_dids_anchored(env: &Env) {
    let mut stats = load_protocol_stats(env);
    stats.total_dids_anchored = stats
        .total_dids_anchored
        .checked_add(1)
        .expect("total_dids_anchored overflow");
    save_protocol_stats(env, &stats);
}

fn increment_vcs_anchored(env: &Env) {
    let mut stats = load_protocol_stats(env);
    stats.total_vcs_anchored = stats
        .total_vcs_anchored
        .checked_add(1)
        .expect("total_vcs_anchored overflow");
    save_protocol_stats(env, &stats);
}

fn increment_vcs_revoked(env: &Env, count: u64) {
    let mut stats = load_protocol_stats(env);
    stats.total_vcs_revoked = stats
        .total_vcs_revoked
        .checked_add(count)
        .expect("total_vcs_revoked overflow");
    save_protocol_stats(env, &stats);
}

/// Check whether a VC record should be considered revoked.
///
/// Returns `true` if the record has been locally revoked (via
/// `mark_vc_revoked`) **or** if the configured `RevocationRegistry`
/// reports the VC hash as revoked.
///
/// # Important: Registry Not Configured
///
/// If no `RevocationRegistryId` has been configured (via
/// `set_revocation_registry`), this function silently skips the
/// cross-contract revocation check.  Only the local `record.revoked`
/// flag is consulted.  This means revocations performed through the
/// `RevocationRegistry` contract will be **ignored** until the registry
/// is linked.
///
/// Deployers must ensure the deployment order documented in
/// `docs/mainnet-deployment.md` is followed to avoid silent
/// misconfiguration.
fn is_record_revoked(env: &Env, record: &IdentityVCRecord) -> bool {
    if record.revoked {
        return true;
    }
    if let Some(registry_id) = env
        .storage()
        .instance()
        .get::<_, Address>(&DataKey::RevocationRegistryId)
    {
        let is_revoked: bool = env.invoke_contract(
            &registry_id,
            &soroban_sdk::Symbol::new(env, "is_revoked"),
            soroban_sdk::vec![env, record.vc_hash.into_val(env)],
        );
        if is_revoked {
            return true;
        }
    }
    false
}

fn compute_active_vc_count(env: &Env, subject: &Address) -> u32 {
    let key = DataKey::VCAnchors(subject.clone());
    let anchors: Vec<IdentityVCRecord> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or(Vec::new(env));

    let mut count: u32 = 0;
    for record in anchors.iter() {
        if !is_record_revoked(env, &record) {
            count += 1;
        }
    }
    count
}

fn seed_active_vc_count(env: &Env, subject: &Address) -> u32 {
    let count = compute_active_vc_count(env, subject);
    let key = DataKey::ActiveVCCount(subject.clone());
    env.storage().persistent().set(&key, &count);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
    count
}

fn load_active_vc_count(env: &Env, subject: &Address) -> Option<u32> {
    env.storage()
        .persistent()
        .get(&DataKey::ActiveVCCount(subject.clone()))
}

/// Record the current ledger sequence as the last identity-state change for
/// `subject`.
///
/// Called by every mutating path (`anchor_did`, `anchor_vc_typed`,
/// `mark_vc_revoked`, `deactivate_core`, `reactivate_identity`) so consumers
/// such as the credit-oracle's `get_score` can detect cached scores computed
/// before the most recent identity mutation.
fn record_last_state_change(env: &Env, subject: &Address) {
    let ledger = env.ledger().sequence();
    let key = DataKey::LastStateChange(subject.clone());
    env.storage().persistent().set(&key, &ledger);
    env.storage()
        .persistent()
        .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
}

/// Shared core logic for both `deactivate_did` and `deactivate_identity`.
///
/// 1. Sets the `Deactivated` flag so `is_deactivated` returns `true` and
///    `is_verified` / credit scoring are suppressed, regardless of which
///    of the two public entry points was used.
/// 2. Marks every anchored VC for the subject as revoked.
/// 3. Zeroes the cached active-VC count.
/// 4. Bumps the `total_vcs_revoked` protocol stat.
///
/// Does **not** touch the DID document CID or emit any event â€” callers are
/// responsible for those two pieces, since that's the only place the two
/// public functions actually differ.
///
/// Returns the number of VCs that transitioned from active to revoked.
fn deactivate_core(env: &Env, subject: &Address) -> u32 {
    // 1. Set the Deactivated flag
    let flag_key = DataKey::Deactivated(subject.clone());
    env.storage().persistent().set(&flag_key, &true);
    env.storage()
        .persistent()
        .extend_ttl(&flag_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

    // 2. Revoke all VCs anchored for this subject
    let key = DataKey::VCAnchors(subject.clone());
    let anchors: Vec<IdentityVCRecord> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or(Vec::new(env));

    let mut updated = Vec::new(env);
    let mut revoked_count: u32 = 0;
    for mut record in anchors.iter() {
        if !record.revoked {
            revoked_count += 1;
        }
        record.revoked = true;
        updated.push_back(record);
    }

    if !anchors.is_empty() {
        env.storage().persistent().set(&key, &updated);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
    }

    if revoked_count > 0 {
        increment_vcs_revoked(env, revoked_count as u64);
    }

    // 3. Clear cached active VC count
    let active_key = DataKey::ActiveVCCount(subject.clone());
    env.storage().persistent().set(&active_key, &0u32);
    env.storage()
        .persistent()
        .extend_ttl(&active_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);

    record_last_state_change(env, subject);

    revoked_count
}

fn validate_deactivation_reason(reason: &String) -> Result<(), IdentityOracleError> {
    if reason.len() > MAX_DEACTIVATION_REASON_LENGTH {
        Err(IdentityOracleError::ReasonTooLong)
    } else {
        Ok(())
    }
}

#[contractimpl]
impl IdentityOracle {
    /// Initialize the contract with an administrator address.
    pub fn initialize(env: Env, admin: Address) -> Result<(), IdentityOracleError> {
        if env.storage().instance().has(&DataKey::Admin) {
            return Err(IdentityOracleError::AlreadyInitialized);
        }
        admin.require_auth();
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage()
            .instance()
            .set(&DataKey::StorageVersion, &3u32);
        env.storage().persistent().set(&DataKey::IssuerCount, &0u32);
        env.storage().persistent().extend_ttl(
            &DataKey::IssuerCount,
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.events()
            .publish((Symbol::new(&env, "Initialized"),), admin.clone());
        Ok(())
    }

    /// Returns the contract administrator address, or `None` before initialization.
    pub fn get_admin(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::Admin)
    }

    /// Pause all writes on the contract.
    pub fn pause(env: Env) -> Result<(), IdentityOracleError> {
        require_admin(&env);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage().instance().set(&DataKey::Paused, &true);
        env.events().publish((symbol_short!("Paused"),), ());
        Ok(())
    }

    /// Resume the contract and allow writes again.
    pub fn unpause(env: Env) -> Result<(), IdentityOracleError> {
        require_admin(&env);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage().instance().set(&DataKey::Paused, &false);
        env.events().publish((symbol_short!("Unpaused"),), ());
        Ok(())
    }

    /// Returns true if the contract is paused.
    ///
    /// Returns `false` before `pause` has ever been called (the `Paused` key
    /// is simply absent from instance storage).
    pub fn is_paused(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::Paused)
            .unwrap_or(false)
    }

    /// Upgrade the storage layout to the latest version.
    ///
    /// v3 converts the legacy single-entry `IssuersIndex` vector into
    /// indexed `IssuerIndex` entries plus `IssuerCount`. Write paths also
    /// migrate lazily, so calling this is only required to make the O(1) /
    /// O(limit) read paths take effect before the next issuer write.
    ///
    /// Auth: admin only â€” verified via `require_admin`.
    pub fn migrate(env: Env) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        require_admin(&env);
        let version: u32 = env
            .storage()
            .instance()
            .get(&DataKey::StorageVersion)
            .unwrap_or(1);
        if version >= 3 {
            return Ok(());
        }
        migrate_issuers_index(&env);
        env.storage()
            .instance()
            .set(&DataKey::StorageVersion, &3u32);
        Ok(())
    }

    /// Set the revocation registry contract ID used to check global revocations.
    ///
    /// **Required:** After deploying all three contracts, call this function
    /// on the identity-oracle with the address of the deployed revocation-registry
    /// contract. Without this configuration, the identity oracle will silently
    /// ignore revocations performed through the revocation-registry.
    ///
    /// When set, `is_verified`, `get_active_vc_count`, and `verify_vc` will
    /// additionally consult the registry before returning results.
    ///
    /// See `docs/mainnet-deployment.md` for the required deployment order.
    ///
    /// Auth: admin only â€” verified via `require_admin`.
    pub fn validate_revocation_registry(env: Env, registry_id: Address) -> bool {
        validate_revocation_registry_ref(&env, &registry_id)
    }

    pub fn set_revocation_registry(
        env: Env,
        registry_id: Address,
    ) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        require_admin(&env);
        if !validate_revocation_registry_ref(&env, &registry_id) {
            return Err(IdentityOracleError::InvalidRevocationRegistry);
        }

        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);

        match env.try_invoke_contract::<(), soroban_sdk::InvokeError>(
            &registry_id,
            &soroban_sdk::Symbol::new(&env, "set_identity_oracle"),
            soroban_sdk::vec![&env, env.current_contract_address().into_val(&env)],
        ) {
            Ok(Ok(())) => {
                let previous: Option<Address> =
                    env.storage().instance().get(&DataKey::RevocationRegistryId);
                env.storage()
                    .instance()
                    .set(&DataKey::RevocationRegistryId, &registry_id);
                env.events()
                    .publish((symbol_short!("RegSet"),), (previous, registry_id));
                Ok(())
            }
            _ => Err(IdentityOracleError::InvalidRevocationRegistry),
        }
    }

    /// Register a trusted credential issuer authorized to anchor verifiable credentials.
    ///
    /// Auth: admin only â€” verified via `require_admin`.
    pub fn register_issuer(env: Env, issuer: Address) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        require_admin(&env);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);

        let issuer_key = DataKey::TrustedIssuer(issuer.clone());
        let is_already_trusted = env
            .storage()
            .persistent()
            .get::<_, bool>(&issuer_key)
            .unwrap_or(false);

        if !is_already_trusted {
            migrate_issuers_index(&env);
            let count = issuer_index_count(&env).unwrap_or(0);
            let index_key = DataKey::IssuerIndex(count);
            env.storage().persistent().set(&index_key, &issuer);
            env.storage()
                .persistent()
                .extend_ttl(&index_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            env.storage()
                .persistent()
                .set(&DataKey::IssuerCount, &(count + 1));
            env.storage().persistent().extend_ttl(
                &DataKey::IssuerCount,
                PERS_TTL_THRESHOLD,
                PERS_TTL_EXTEND,
            );
        }

        env.storage().persistent().set(&issuer_key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&issuer_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        env.events().publish((symbol_short!("IssReg"),), issuer);
        Ok(())
    }

    /// Deregister a trusted credential issuer, preventing future credential anchoring.
    ///
    /// Does NOT retroactively revoke existing VCs anchored by this issuer.
    ///
    /// The issuer is tombstoned and removed from the indexed issuer entries;
    /// later entries shift down one position so registration order (and
    /// therefore pagination) is preserved.
    ///
    /// Auth: admin only â€” verified via `require_admin`.
    pub fn deregister_issuer(env: Env, issuer: Address) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        require_admin(&env);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);

        migrate_issuers_index(&env);

        // Mark the issuer as not trusted (tombstone) so re-registration can
        // be told apart from first-time registration.
        env.storage()
            .persistent()
            .set(&DataKey::TrustedIssuer(issuer.clone()), &false);

        // Remove the issuer's indexed entry, shifting later entries down.
        // If the call fails partway (e.g. out of gas) the whole transaction
        // aborts, so the tombstone and index never diverge.
        let count = issuer_index_count(&env).unwrap_or(0);
        let mut position: Option<u32> = None;
        for i in 0..count {
            let entry: Address = env
                .storage()
                .persistent()
                .get(&DataKey::IssuerIndex(i))
                .expect("issuer index entry missing");
            if entry == issuer {
                position = Some(i);
                break;
            }
        }
        if let Some(position) = position {
            for i in position..count - 1 {
                let next: Address = env
                    .storage()
                    .persistent()
                    .get(&DataKey::IssuerIndex(i + 1))
                    .expect("issuer index entry missing");
                let key = DataKey::IssuerIndex(i);
                env.storage().persistent().set(&key, &next);
                env.storage()
                    .persistent()
                    .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            }
            env.storage()
                .persistent()
                .remove(&DataKey::IssuerIndex(count - 1));
            env.storage()
                .persistent()
                .set(&DataKey::IssuerCount, &(count - 1));
        }
        env.storage().persistent().extend_ttl(
            &DataKey::IssuerCount,
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );

        env.events().publish((symbol_short!("IssDeReg"),), issuer);
        Ok(())
    }

    /// Authorize a delegate to anchor and revoke credentials for an issuer.
    ///
    /// Only the issuer can grant this permission. The delegate must sign each
    /// credential operation themselves; issuer attribution remains unchanged.
    pub fn add_issuer_delegate(
        env: Env,
        issuer: Address,
        delegate: Address,
    ) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        issuer.require_auth();
        if !env
            .storage()
            .persistent()
            .get::<_, bool>(&DataKey::TrustedIssuer(issuer.clone()))
            .unwrap_or(false)
        {
            return Err(IdentityOracleError::IssuerNotRegistered);
        }
        if issuer == delegate {
            return Err(IdentityOracleError::InvalidIssuerDelegate);
        }

        let key = DataKey::IssuerDelegate(issuer.clone(), delegate.clone());
        if env
            .storage()
            .persistent()
            .get::<_, bool>(&key)
            .unwrap_or(false)
        {
            return Err(IdentityOracleError::IssuerDelegateAlreadyExists);
        }

        env.storage().persistent().set(&key, &true);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        env.events()
            .publish((symbol_short!("IssDelAdd"),), (issuer, delegate));
        Ok(())
    }

    /// Remove an issuer delegate's permission to manage credentials.
    ///
    /// Only the original issuer can remove its delegates. Removal takes
    /// effect immediately for subsequent operations.
    pub fn remove_issuer_delegate(
        env: Env,
        issuer: Address,
        delegate: Address,
    ) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        issuer.require_auth();

        let key = DataKey::IssuerDelegate(issuer.clone(), delegate.clone());
        if !env
            .storage()
            .persistent()
            .get::<_, bool>(&key)
            .unwrap_or(false)
        {
            return Err(IdentityOracleError::IssuerDelegateNotFound);
        }

        env.storage().persistent().set(&key, &false);
        env.storage()
            .persistent()
            .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        env.events()
            .publish((symbol_short!("IssDelRem"),), (issuer, delegate));
        Ok(())
    }

    /// Check whether a subject has already anchored a DID document.
    pub fn has_anchored_did(env: Env, subject: Address) -> bool {
        env.storage()
            .persistent()
            .has(&DataKey::DIDDocument(subject))
    }

    /// Anchor a DID document on-chain by storing its IPFS CID.
    ///
    /// **Authentication:** The `subject` must provide a valid signature.
    ///
    /// **Overwrite behavior:** This function is idempotent â€” calling it multiple times with
    /// different CIDs will silently replace the previous value in storage. Each call emits
    /// a `DIDAnch` event. DID documents are considered **mutable** in this protocol;
    /// subjects may update their DID document (e.g., to rotate keys or add service
    /// endpoints) by calling this function again. Consumers should always resolve the
    /// current CID from storage rather than relying on historical events.
    pub fn anchor_did(
        env: Env,
        subject: Address,
        did_doc_cid: String,
    ) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        subject.require_auth();

        let len = did_doc_cid.len();
        if !(7..=MAX_CID_LENGTH).contains(&len) {
            return Err(IdentityOracleError::InvalidCID);
        }

        // Accept "ipfs://", "bafy", or "Qm" prefixes
        let ipfs_prefix = String::from_str(&env, "ipfs://");
        let bafy_prefix = String::from_str(&env, "bafy");
        let qm_prefix = String::from_str(&env, "Qm");

        let valid = cid_starts_with(&env, &did_doc_cid, &ipfs_prefix)
            || cid_starts_with(&env, &did_doc_cid, &bafy_prefix)
            || cid_starts_with(&env, &did_doc_cid, &qm_prefix);

        if !valid {
            return Err(IdentityOracleError::InvalidCID);
        }

        let is_new = !Self::has_anchored_did(env.clone(), subject.clone());
        env.storage()
            .persistent()
            .set(&DataKey::DIDDocument(subject.clone()), &did_doc_cid);
        env.storage().persistent().extend_ttl(
            &DataKey::DIDDocument(subject.clone()),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        record_last_state_change(&env, &subject);
        if is_new {
            increment_dids_anchored(&env);
        }
        env.events()
            .publish((symbol_short!("DIDAnch"),), (subject, did_doc_cid));
        Ok(())
    }

    /// Returns the DID document CID anchored for the given subject, if any.
    pub fn get_did_document(env: Env, subject: Address) -> Option<String> {
        env.storage()
            .persistent()
            .get(&DataKey::DIDDocument(subject))
    }

    /// Deactivate the subject's DID. This is the **canonical, full**
    /// deactivation path â€” prefer this over `deactivate_identity`
    /// unless you specifically need to keep the DID document resolvable
    /// (see that function's doc comment for when that applies).
    ///
    /// 1. Sets the same `Deactivated` flag used by `deactivate_identity`,
    ///    so `is_deactivated` returns `true` and `is_verified` /
    ///    credit scoring are suppressed for this subject via `credit-oracle`.
    /// 2. Revokes all active verifiable credentials anchored for the subject.
    /// 3. Removes the anchored DID Document CID entirely â€” after this call,
    ///    `get_did_document` returns `None`.
    /// 4. Emits a `DIDDeact` event.
    ///
    /// Reversible via `reactivate_identity`, which clears the `Deactivated`
    /// flag but does **not** restore the removed DID document CID or any
    /// revoked VCs â€” the subject must re-anchor a DID document (and their
    /// issuers must re-anchor VCs) after reactivating.
    ///
    /// Auth: The `subject` must provide a valid signature.
    pub fn deactivate_did(env: Env, subject: Address) -> Result<(), IdentityOracleError> {
        let reason = String::from_str(&env, "unspecified");
        Self::deactivate_did_with_reason(env, subject, reason)
    }

    /// Deactivate the subject's DID and record a reason in the `DIDDeact` event.
    ///
    /// The reason is limited to 256 bytes. Validation occurs before any state
    /// change or event emission.
    ///
    /// Auth: The `subject` must provide a valid signature.
    pub fn deactivate_did_with_reason(
        env: Env,
        subject: Address,
        reason: String,
    ) -> Result<(), IdentityOracleError> {
        subject.require_auth();
        validate_deactivation_reason(&reason)?;

        // 1 & 2: shared with `deactivate_identity` â€” sets the Deactivated
        // flag and revokes all anchored VCs.
        deactivate_core(&env, &subject);

        // 3. Remove DID Document
        env.storage()
            .persistent()
            .remove(&DataKey::DIDDocument(subject.clone()));

        // 4. Emit event
        env.events()
            .publish((symbol_short!("DIDDeact"),), (subject, reason));

        Ok(())
    }

    /// Anchor a verifiable credential (VC) for a subject issued by a trusted issuer.
    /// A VC hash may only be anchored once per subject, even after revocation.
    pub fn anchor_vc(
        env: Env,
        issuer: Address,
        subject: Address,
        vc_hash: BytesN<32>,
    ) -> Result<(), IdentityOracleError> {
        let credential_type = generic_credential_type(&env);
        Self::anchor_vc_typed(env, issuer, subject, vc_hash, credential_type)
    }

    /// Anchor a VC with an explicit credential type label (e.g. `kyc`, `employment`).
    pub fn anchor_vc_typed(
        env: Env,
        issuer: Address,
        subject: Address,
        vc_hash: BytesN<32>,
        credential_type: Symbol,
    ) -> Result<(), IdentityOracleError> {
        anchor_vc_core(
            &env,
            issuer.clone(),
            issuer,
            subject,
            vc_hash,
            credential_type,
        )
    }

    /// Anchor a VC using an issuer-authorized delegate's signature.
    ///
    /// The original issuer remains recorded as the VC issuer.
    pub fn anchor_vc_as_delegate(
        env: Env,
        issuer: Address,
        delegate: Address,
        subject: Address,
        vc_hash: BytesN<32>,
    ) -> Result<(), IdentityOracleError> {
        anchor_vc_core(
            &env,
            issuer,
            delegate,
            subject,
            vc_hash,
            generic_credential_type(&env),
        )
    }

    /// Anchor a typed VC using an issuer-authorized delegate's signature.
    pub fn anchor_vc_typed_as_delegate(
        env: Env,
        issuer: Address,
        delegate: Address,
        subject: Address,
        vc_hash: BytesN<32>,
        credential_type: Symbol,
    ) -> Result<(), IdentityOracleError> {
        anchor_vc_core(&env, issuer, delegate, subject, vc_hash, credential_type)
    }

    /// Mark a previously anchored VC as revoked by its issuer-authorized delegate.
    pub fn mark_vc_revoked_as_delegate(
        env: Env,
        issuer: Address,
        delegate: Address,
        subject: Address,
        vc_hash: BytesN<32>,
    ) -> Result<(), IdentityOracleError> {
        mark_vc_revoked_core(&env, issuer, delegate, subject, vc_hash)
    }

    /// Mark a previously anchored VC as revoked by its issuer.
    pub fn mark_vc_revoked(
        env: Env,
        issuer: Address,
        subject: Address,
        vc_hash: BytesN<32>,
    ) -> Result<(), IdentityOracleError> {
        mark_vc_revoked_core(&env, issuer.clone(), issuer, subject, vc_hash)
    }

    /// Check if a subject has at least one non-revoked verifiable credential anchored.
    /// Check if a subject has voluntarily deactivated their identity.
    pub fn is_deactivated(env: Env, subject: Address) -> bool {
        env.storage()
            .persistent()
            .get(&DataKey::Deactivated(subject))
            .unwrap_or(false)
    }

    /// Voluntarily deactivate a subject's identity **without** touching
    /// their DID document.
    ///
    /// Use this instead of `deactivate_did` only when the subject
    /// wants to suppress verification and credit scoring while keeping
    /// their DID document CID resolvable (e.g. `get_did_document` still
    /// returns a value) â€” for example, a temporary suspension where the
    /// document itself should remain publicly retrievable. For a full,
    /// permanent-style deactivation, prefer `deactivate_did`.
    ///
    /// Shares its core logic with `deactivate_did` (see `deactivate_core`):
    ///
    /// 1. Sets the `Deactivated` flag in storage so `is_deactivated`
    ///    returns `true` and `is_verified` / credit scoring are suppressed.
    /// 2. Marks **all** active VC anchors as revoked, making revocation
    ///    visible to query functions that check the on-chain revoked flag.
    /// 3. Returns the number of VCs that were transitioned to revoked.
    ///
    /// The only difference from `deactivate_did` is that the DID document
    /// CID is left untouched.
    ///
    /// This is **reversible** via `reactivate_identity` (which clears the
    /// flag but does not restore previously-revoked VCs).
    ///
    /// Auth: The `subject` must provide a valid signature.
    pub fn deactivate_identity(env: Env, subject: Address) -> u32 {
        let reason = String::from_str(&env, "unspecified");
        Self::deactivate_identity_with_reason(env, subject, reason)
            .expect("default deactivation reason is valid")
    }

    /// Deactivate a subject's identity without removing their DID document,
    /// and record a reason in the `IdDeact` event.
    ///
    /// The reason is limited to 256 bytes. Validation occurs before any state
    /// change or event emission.
    ///
    /// Auth: The `subject` must provide a valid signature.
    pub fn deactivate_identity_with_reason(
        env: Env,
        subject: Address,
        reason: String,
    ) -> Result<u32, IdentityOracleError> {
        subject.require_auth();
        validate_deactivation_reason(&reason)?;

        let revoked_count = deactivate_core(&env, &subject);

        // Emit event
        env.events().publish(
            (symbol_short!("IdDeact"),),
            (subject, revoked_count, reason),
        );

        Ok(revoked_count)
    }

    /// Re-activate a previously deactivated identity.
    ///
    /// Clears the `Deactivated` flag set by either `deactivate_did` or
    /// `deactivate_identity`. Does **not** restore previously-revoked VCs
    /// (those remain revoked and must be re-anchored by their original
    /// issuers) and does **not** restore a DID document CID that was
    /// removed by `deactivate_did` (the subject must call `anchor_did`
    /// again). On-chain DID recovery is out of scope for this function.
    ///
    /// Auth: The `subject` must provide a valid signature.
    pub fn reactivate_identity(env: Env, subject: Address) {
        if let Err(error) = ensure_not_paused(&env) {
            soroban_sdk::panic_with_error!(&env, error);
        }
        subject.require_auth();

        env.storage()
            .persistent()
            .remove(&DataKey::Deactivated(subject.clone()));

        record_last_state_change(&env, &subject);

        env.events().publish((symbol_short!("IdReact"),), subject);
    }

    /// Check if a subject has at least one non-revoked verifiable credential anchored.
    ///
    /// Returns `false` immediately if the subject has deactivated their
    /// identity via `deactivate_identity`, regardless of VC count.
    pub fn is_verified(env: Env, subject: Address) -> bool {
        // Deactivated subjects are never considered verified
        if env
            .storage()
            .persistent()
            .get(&DataKey::Deactivated(subject.clone()))
            .unwrap_or(false)
        {
            return false;
        }

        let key = DataKey::VCAnchors(subject);
        let anchors: Vec<IdentityVCRecord> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or(Vec::new(&env));

        for record in anchors.iter() {
            if !is_record_revoked(&env, &record) {
                return true;
            }
        }
        false
    }

    /// Returns the total number of anchored VC records for `subject`, including revoked entries.
    pub fn get_total_vc_count(env: Env, subject: Address) -> u32 {
        let key = DataKey::VCAnchors(subject);
        let anchors: Vec<IdentityVCRecord> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or(Vec::new(&env));
        anchors.len()
    }

    pub fn get_active_vc_count(env: Env, subject: Address) -> u32 {
        let key = DataKey::ActiveVCCount(subject.clone());
        if let Some(count) = env.storage().persistent().get(&key) {
            env.storage()
                .persistent()
                .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            return count;
        }

        seed_active_vc_count(&env, &subject)
    }

    /// Returns active (non-revoked) VC anchor records for `subject`.
    ///
    /// Revocations from both on-chain flags and the linked revocation registry
    /// are excluded. Use this for credit scoring and verification audits.
    pub fn get_vc_details(env: Env, subject: Address) -> Vec<IdentityVCRecord> {
        let key = DataKey::VCAnchors(subject);
        let anchors: Vec<IdentityVCRecord> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or(Vec::new(&env));

        let mut active = Vec::new(&env);
        for record in anchors.iter() {
            if !is_record_revoked(&env, &record) {
                active.push_back(record);
            }
        }
        active
    }

    /// Returns the VC hashes of revoked VC anchor records for `subject`.
    ///
    /// A record counts as revoked if it was locally marked via
    /// `mark_vc_revoked` (which the revocation registry calls from
    /// `revoke(issuer, subject, vc_hash)`) or if the linked revocation
    /// registry reports its hash as revoked. Complements `get_vc_details`,
    /// which returns only the active records.
    pub fn list_revoked_for_subject(env: Env, subject: Address) -> Vec<BytesN<32>> {
        let key = DataKey::VCAnchors(subject);
        let anchors: Vec<IdentityVCRecord> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or(Vec::new(&env));

        let mut revoked = Vec::new(&env);
        for record in anchors.iter() {
            if is_record_revoked(&env, &record) {
                revoked.push_back(record.vc_hash);
            }
        }
        revoked
    }

    /// Returns the credential type label for an anchored VC, defaulting to `generic`.
    pub fn get_vc_credential_type(
        env: Env,
        subject: Address,
        vc_hash: BytesN<32>,
    ) -> CredentialType {
        get_stored_credential_type(&env, &subject, &vc_hash)
    }

    /// Returns `true` if `subject` has at least one active (non-revoked)
    /// credential whose type label equals `cred_type`.
    ///
    /// A credential counts as revoked if it was marked via `mark_vc_revoked`
    /// or the linked revocation registry reports its hash as revoked (same rule
    /// as `is_verified` / `get_vc_details`). Like `is_verified`, this returns
    /// `false` for a subject that has deactivated their identity. Credentials
    /// anchored with `anchor_vc` (no type) carry the default `generic` label.
    ///
    /// Read-only: avoids fetching and filtering every credential off-chain.
    pub fn has_credential_type(env: Env, subject: Address, cred_type: Symbol) -> bool {
        if env
            .storage()
            .persistent()
            .get(&DataKey::Deactivated(subject.clone()))
            .unwrap_or(false)
        {
            return false;
        }

        let anchors: Vec<IdentityVCRecord> = env
            .storage()
            .persistent()
            .get(&DataKey::VCAnchors(subject.clone()))
            .unwrap_or(Vec::new(&env));

        for record in anchors.iter() {
            // Check the (cheap) type label first so the cross-contract
            // revocation lookup only runs for credentials that could match.
            if get_stored_credential_type(&env, &subject, &record.vc_hash) == cred_type
                && !is_record_revoked(&env, &record)
            {
                return true;
            }
        }
        false
    }

    /// Set an issuer's trust multiplier in basis points (100 = 1Ã—, 200 = 2Ã—).
    ///
    /// Auth: admin only â€” verified via `require_admin`.
    pub fn set_issuer_tier(
        env: Env,
        admin: Address,
        issuer: Address,
        weight_bps: u32,
    ) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        let stored = require_admin(&env);
        if admin != stored {
            return Err(IdentityOracleError::NotAuthorized);
        }
        if weight_bps == 0 || weight_bps > MAX_ISSUER_TIER_BPS {
            return Err(IdentityOracleError::InvalidIssuerTier);
        }
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        let tier_key = DataKey::IssuerTier(issuer.clone());
        env.storage().persistent().set(&tier_key, &weight_bps);
        env.storage()
            .persistent()
            .extend_ttl(&tier_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        env.events()
            .publish((symbol_short!("IssTier"),), (issuer, weight_bps));
        Ok(())
    }

    /// Returns the issuer trust multiplier in basis points (default 100).
    pub fn get_issuer_tier(env: Env, issuer: Address) -> u32 {
        env.storage()
            .persistent()
            .get(&DataKey::IssuerTier(issuer))
            .unwrap_or(DEFAULT_ISSUER_TIER_BPS)
    }

    /// Backwards-compatible wrapper.
    ///
    /// **Deprecated:** This function includes revoked entries in its count.
    /// For credit scoring and verification, use `get_active_vc_count` instead,
    /// which excludes revoked credentials and provides accurate scores.
    #[deprecated(note = "use get_active_vc_count for accurate non-revoked VC counts")]
    pub fn get_vc_count(env: Env, subject: Address) -> u32 {
        Self::get_total_vc_count(env, subject)
    }

    /// Verify whether a subject has a matching active verifiable credential anchor.
    ///
    /// Parameters:
    /// - `env`: Soroban contract environment used to read persistent storage.
    /// - `subject`: Address whose anchored VC records are searched.
    /// - `vc_hash`: SHA-256 hash of the off-chain VC JSON to verify.
    ///
    /// Returns `true` when `subject` has an anchored VC record with `vc_hash`
    /// that has not been revoked, and `false` when no matching active record
    /// exists. This function is read-only and does not require authentication.
    pub fn verify_vc(env: Env, subject: Address, vc_hash: BytesN<32>) -> bool {
        if Self::is_deactivated(env.clone(), subject.clone()) {
            return false;
        }
        let key = DataKey::VCAnchors(subject);
        let anchors: Vec<IdentityVCRecord> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or(Vec::new(&env));

        for record in anchors.iter() {
            if record.vc_hash == vc_hash && !is_record_revoked(&env, &record) {
                return true;
            }
        }
        false
    }

    /// Verify multiple verifiable credentials for a subject in a single atomic invocation.
    ///
    /// Parameters:
    /// - `env`: Soroban contract environment used to read persistent storage.
    /// - `subject`: Address whose anchored VC records are searched.
    /// - `vc_hashes`: Vector of SHA-256 hashes of off-chain VC JSONs to verify.
    ///
    /// Returns a vector of booleans of equal length to `vc_hashes`, where each
    /// element is `true` if the corresponding VC is anchored and active (not revoked),
    /// and `false` otherwise (unanchored or revoked). An empty input vector returns
    /// an empty vector. Batches larger than `MAX_VERIFY_BATCH_SIZE` are
    /// rejected with `BatchTooLarge`. This function is read-only and does not
    /// require authentication.
    pub fn batch_verify_vc(
        env: Env,
        subject: Address,
        vc_hashes: Vec<BytesN<32>>,
    ) -> Result<Vec<bool>, IdentityOracleError> {
        if vc_hashes.len() > MAX_VERIFY_BATCH_SIZE {
            return Err(IdentityOracleError::BatchTooLarge);
        }
        if env
            .storage()
            .persistent()
            .get::<_, bool>(&DataKey::Deactivated(subject.clone()))
            .unwrap_or(false)
        {
            let mut results = Vec::new(&env);
            for _ in vc_hashes.iter() {
                results.push_back(false);
            }
            return Ok(results);
        }
        let key = DataKey::VCAnchors(subject);
        let anchors: Vec<IdentityVCRecord> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or(Vec::new(&env));

        let mut results = Vec::new(&env);
        for vc_hash in vc_hashes.iter() {
            let mut is_valid = false;
            for record in anchors.iter() {
                if record.vc_hash == vc_hash && !is_record_revoked(&env, &record) {
                    is_valid = true;
                    break;
                }
            }
            results.push_back(is_valid);
        }
        Ok(results)
    }

    /// Propose a new contract admin (step 1 of two-step admin transfer).
    ///
    /// Stores `new_admin` under `DataKey::PendingAdmin` in instance storage.
    /// The transfer only completes once `new_admin` calls `accept_admin`.
    ///
    /// Auth: current admin only â€” verified via `require_admin`.
    pub fn propose_new_admin(env: Env, new_admin: Address) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        let admin = require_admin(&env);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage()
            .instance()
            .set(&DataKey::PendingAdmin, &new_admin);
        env.events()
            .publish((symbol_short!("AdProp"),), (admin, new_admin));
        Ok(())
    }

    /// Accept a pending admin proposal (step 2 of two-step admin transfer).
    ///
    /// Reads `DataKey::PendingAdmin` from instance storage and verifies that
    /// `new_admin` matches, then promotes `new_admin` to `DataKey::Admin` and
    /// clears the pending entry.
    ///
    /// Auth: the proposed `new_admin` address must sign the transaction.
    pub fn accept_admin(env: Env, new_admin: Address) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        let pending: Option<Address> = env.storage().instance().get(&DataKey::PendingAdmin);
        match pending {
            Some(p) => {
                if p != new_admin {
                    return Err(IdentityOracleError::NotAuthorized);
                }
            }
            None => return Err(IdentityOracleError::NoPendingAdmin),
        }
        new_admin.require_auth();
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        let previous: Address = env
            .storage()
            .instance()
            .get(&DataKey::Admin)
            .expect("not initialized");
        env.storage().instance().set(&DataKey::Admin, &new_admin);
        env.storage().instance().remove(&DataKey::PendingAdmin);
        env.events()
            .publish((symbol_short!("AdAccept"),), (previous, new_admin));
        Ok(())
    }

    /// Upgrade the contract WASM in-place, preserving address and all stored state.
    ///
    /// Auth: admin only â€” verified via `require_admin`.
    pub fn upgrade(env: Env, new_wasm_hash: BytesN<32>) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        require_admin(&env);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.deployer()
            .update_current_contract_wasm(new_wasm_hash.clone());
        env.events()
            .publish((symbol_short!("Upgrade"),), new_wasm_hash);
        Ok(())
    }

    /// Returns the currently configured revocation registry contract ID, or
    /// `None` if no registry has been configured yet.
    ///
    /// # Important
    ///
    /// If `None` is returned, `is_verified`, `get_active_vc_count`, and
    /// `verify_vc` will **only** check the local `mark_vc_revoked` flag â€”
    /// any revocations performed through the `RevocationRegistry` contract
    /// will be **silently ignored**.
    ///
    /// Deployers must call `set_revocation_registry` after deploying the
    /// revocation-registry contract to enable cross-contract revocation
    /// checking.
    ///
    /// See `docs/mainnet-deployment.md` for the required deployment order.
    pub fn get_revocation_registry(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::RevocationRegistryId)
    }

    /// Admin-only maintenance: extend instance storage TTL so critical
    /// configuration (Admin, RevocationRegistryId) does not expire on
    /// an idle contract.
    ///
    /// Auth: admin only â€” verified via `require_admin`.
    pub fn maintain_storage(env: Env) -> Result<(), IdentityOracleError> {
        ensure_not_paused(&env)?;
        require_admin(&env);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        Ok(())
    }

    /// Returns the total count of currently registered (active) trusted issuers.
    ///
    /// O(1) once migrated: the indexed entries hold exactly the trusted set,
    /// so this is a single `IssuerCount` read. Pre-v3 deployments that have
    /// not migrated yet fall back to counting the legacy index.
    pub fn get_issuer_count(env: Env) -> u32 {
        match issuer_index_count(&env) {
            Some(count) => count,
            None => get_active_issuers(&env).len(),
        }
    }

    /// Returns a paginated sub-slice of currently registered (active) trusted issuers.
    ///
    /// `start_index` is the zero-based offset into the active issuer list.
    /// `limit` is bounded to at most `MAX_ISSUER_PAGE_LIMIT` (50).
    /// If `start_index` is at or beyond the total number of issuers, an empty vector is returned.
    ///
    /// O(limit) once migrated: only the requested `IssuerIndex` entries are
    /// read, never the full issuer set.
    pub fn get_issuers_paginated(env: Env, start_index: u32, limit: u32) -> Vec<Address> {
        let bounded_limit = limit.min(MAX_ISSUER_PAGE_LIMIT);
        let mut result = Vec::new(&env);
        match issuer_index_count(&env) {
            Some(total) => {
                if start_index < total {
                    let end_index = start_index.saturating_add(bounded_limit).min(total);
                    for i in start_index..end_index {
                        let issuer: Address = env
                            .storage()
                            .persistent()
                            .get(&DataKey::IssuerIndex(i))
                            .expect("issuer index entry missing");
                        result.push_back(issuer);
                    }
                }
            }
            None => {
                let active = get_active_issuers(&env);
                let total = active.len();
                if start_index < total {
                    let end_index = start_index.saturating_add(bounded_limit).min(total);
                    for i in start_index..end_index {
                        result.push_back(active.get(i).unwrap());
                    }
                }
            }
        }
        result
    }

    /// Return whether an issuer is currently trusted to issue credentials.
    pub fn is_trusted_issuer(env: Env, issuer: Address) -> bool {
        env.storage()
            .persistent()
            .get(&DataKey::TrustedIssuer(issuer))
            .unwrap_or(false)
    }

    /// Returns the currently registered (non-deregistered) trusted issuers, bounded to the first page.
    ///
    /// Deprecated: Prefer `get_issuers_paginated` to avoid unbounded return vectors
    /// and gas exhaustion on networks with many issuers.
    #[deprecated(note = "use `get_issuers_paginated` instead")]
    pub fn list_issuers(env: Env) -> Vec<Address> {
        Self::get_issuers_paginated(env, 0, MAX_ISSUER_PAGE_LIMIT)
    }

    /// Returns aggregate protocol-level counters.
    ///
    /// These counters are updated on every write operation and provide
    /// on-chain operational metrics without requiring an external indexer.
    pub fn get_protocol_stats(env: Env) -> ProtocolStats {
        load_protocol_stats(&env)
    }

    /// Returns the ledger sequence number when the subject's on-chain identity
    /// state last changed, or `None` if no change has ever been recorded.
    ///
    /// Tracked on every identity mutation (`anchor_did`, `anchor_vc`,
    /// `mark_vc_revoked`, deactivation, reactivation). The credit-oracle uses
    /// this to mark a cached score stale when
    /// `ScoreRecord.computed_at_ledger < get_last_state_change_ledger(subject)`.
    pub fn get_last_state_change_ledger(env: Env, subject: Address) -> Option<u32> {
        env.storage()
            .persistent()
            .get(&DataKey::LastStateChange(subject))
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use soroban_sdk::testutils::storage::Persistent;
    use soroban_sdk::testutils::{Address as _, Events, Ledger};
    use soroban_sdk::TryIntoVal;

    #[contract]
    pub struct MockRevocationRegistry;

    #[contractimpl]
    impl MockRevocationRegistry {
        pub fn is_revoked(_env: Env, _vc_hash: BytesN<32>) -> bool {
            false
        }
        pub fn set_identity_oracle(_env: Env, _oracle: Address) {}
    }

    #[test]
    fn test_deactivate_did_removes_did_and_revokes_vcs() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDID");
        client.anchor_did(&subject, &cid);

        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        assert!(client.is_verified(&subject));
        assert!(client.get_did_document(&subject).is_some());

        client.deactivate_did(&subject);

        assert!(!client.is_verified(&subject));
        assert!(client.get_did_document(&subject).is_none());
    }

    #[test]
    fn test_deactivate_did_with_reason_emits_reason() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let subject = Address::generate(&env);
        let reason = String::from_str(&env, "Key compromised");

        client.deactivate_did_with_reason(&subject, &reason);

        let events = env.events().all();
        assert_eq!(events.len(), 1);
        let (_, topics, data) = events.get(0).unwrap();
        let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic, symbol_short!("DIDDeact"));
        let (event_subject, event_reason): (Address, String) = data
            .try_into_val(&env)
            .expect("data should include the reason");
        assert_eq!(event_subject, subject);
        assert_eq!(event_reason, reason);
    }

    #[test]
    fn test_deactivate_identity_with_reason_emits_reason() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let subject = Address::generate(&env);
        let reason = String::from_str(&env, "User requested deletion");

        assert_eq!(client.deactivate_identity_with_reason(&subject, &reason), 0);

        let events = env.events().all();
        assert_eq!(events.len(), 1);
        let (_, topics, data) = events.get(0).unwrap();
        let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic, symbol_short!("IdDeact"));
        let (event_subject, revoked_count, event_reason): (Address, u32, String) = data
            .try_into_val(&env)
            .expect("data should include the reason");
        assert_eq!(event_subject, subject);
        assert_eq!(revoked_count, 0);
        assert_eq!(event_reason, reason);
    }

    #[test]
    fn test_deactivate_wrappers_emit_unspecified_reason() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let did_subject = Address::generate(&env);
        let identity_subject = Address::generate(&env);
        let unspecified = String::from_str(&env, "unspecified");

        client.deactivate_did(&did_subject);
        let events = env.events().all();
        assert_eq!(events.len(), 1);

        let (_, did_topics, did_data) = events.get(0).unwrap();
        let did_topic: Symbol = did_topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(did_topic, symbol_short!("DIDDeact"));
        let (event_did_subject, did_reason): (Address, String) = did_data
            .try_into_val(&env)
            .expect("DIDDeact data should include a reason");
        assert_eq!(event_did_subject, did_subject);
        assert_eq!(did_reason, unspecified);

        client.deactivate_identity(&identity_subject);
        let events = env.events().all();
        assert_eq!(events.len(), 1);

        let (_, identity_topics, identity_data) = events.get(0).unwrap();
        let identity_topic: Symbol = identity_topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(identity_topic, symbol_short!("IdDeact"));
        let (event_identity_subject, revoked_count, identity_reason): (Address, u32, String) =
            identity_data
                .try_into_val(&env)
                .expect("IdDeact data should include a reason");
        assert_eq!(event_identity_subject, identity_subject);
        assert_eq!(revoked_count, 0);
        assert_eq!(identity_reason, unspecified);
    }

    #[test]
    fn test_deactivation_reason_length_boundaries() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let max_reason = String::from_str(&env, &"r".repeat(256));
        let too_long_reason = String::from_str(&env, &"r".repeat(257));
        let empty_reason = String::from_str(&env, "");
        let valid_subject = Address::generate(&env);
        let empty_reason_subject = Address::generate(&env);
        let invalid_did_subject = Address::generate(&env);
        let invalid_identity_subject = Address::generate(&env);
        let issuer = Address::generate(&env);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        client.register_issuer(&issuer);

        for subject in [&invalid_did_subject, &invalid_identity_subject] {
            let cid = String::from_str(&env, "ipfs://QmReasonLengthTest");
            client.anchor_did(subject, &cid);
            let vc_hash = BytesN::from_array(&env, &[42u8; 32]);
            client.anchor_vc(&issuer, subject, &vc_hash);
        }

        client.deactivate_did_with_reason(&valid_subject, &max_reason);
        assert!(client.is_deactivated(&valid_subject));

        env.events().all();
        assert_eq!(
            client.try_deactivate_identity_with_reason(&empty_reason_subject, &empty_reason),
            Ok(Ok(0))
        );
        assert!(client.is_deactivated(&empty_reason_subject));
        env.events().all();

        assert_eq!(
            client.try_deactivate_did_with_reason(&invalid_did_subject, &too_long_reason),
            Err(Ok(IdentityOracleError::ReasonTooLong))
        );
        assert!(!client.is_deactivated(&invalid_did_subject));
        assert_eq!(
            client.get_did_document(&invalid_did_subject),
            Some(String::from_str(&env, "ipfs://QmReasonLengthTest"))
        );
        assert_eq!(client.get_active_vc_count(&invalid_did_subject), 1);
        assert!(env.events().all().is_empty());

        assert_eq!(
            client.try_deactivate_identity_with_reason(&invalid_identity_subject, &too_long_reason),
            Err(Ok(IdentityOracleError::ReasonTooLong))
        );
        assert!(!client.is_deactivated(&invalid_identity_subject));
        assert_eq!(
            client.get_did_document(&invalid_identity_subject),
            Some(String::from_str(&env, "ipfs://QmReasonLengthTest"))
        );
        assert_eq!(client.get_active_vc_count(&invalid_identity_subject), 1);
        assert!(env.events().all().is_empty());
    }

    #[test]
    fn test_anchor_vc_by_trusted_issuer() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);
    }

    #[test]
    fn test_unregistered_issuer_fails() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        let result = client.try_anchor_vc(&issuer, &subject, &vc_hash);
        assert_eq!(result, Err(Ok(IdentityOracleError::IssuerNotRegistered)));
    }

    #[test]
    fn test_deregister_issuer_succeeds() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        env.ledger().with_mut(|ledger| {
            ledger.sequence_number += PERS_TTL_EXTEND - PERS_TTL_THRESHOLD + 1;
        });

        client.deregister_issuer(&issuer);

        let (is_trusted, count_ttl, count, entry_present): (bool, u32, u32, bool) =
            env.as_contract(&contract_id, || {
                (
                    env.storage()
                        .persistent()
                        .get(&DataKey::TrustedIssuer(issuer.clone()))
                        .unwrap_or(true),
                    env.storage().persistent().get_ttl(&DataKey::IssuerCount),
                    env.storage()
                        .persistent()
                        .get(&DataKey::IssuerCount)
                        .unwrap_or(u32::MAX),
                    env.storage()
                        .persistent()
                        .has(&DataKey::IssuerIndex(0)),
                )
            });
        assert!(!is_trusted);
        assert_eq!(count, 0);
        assert!(!entry_present);
        assert!(count_ttl > PERS_TTL_THRESHOLD);
    }

    #[test]
    fn test_deregistered_issuer_cannot_anchor_vc() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        client.deregister_issuer(&issuer);

        let vc_hash2 = BytesN::from_array(&env, &[2u8; 32]);
        let result = client.try_anchor_vc(&issuer, &subject, &vc_hash2);
        assert_eq!(result, Err(Ok(IdentityOracleError::IssuerNotRegistered)));
    }

    #[test]
    fn test_list_issuers_reflects_register_and_deregister_operations() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer1 = Address::generate(&env);
        let issuer2 = Address::generate(&env);
        let issuer3 = Address::generate(&env);

        assert_eq!(client.list_issuers(), Vec::new(&env));

        client.register_issuer(&issuer1);
        assert_eq!(
            client.list_issuers(),
            Vec::from_array(&env, [issuer1.clone()])
        );

        client.register_issuer(&issuer2);
        assert_eq!(
            client.list_issuers(),
            Vec::from_array(&env, [issuer1.clone(), issuer2.clone()])
        );

        client.register_issuer(&issuer3);
        assert_eq!(
            client.list_issuers(),
            Vec::from_array(&env, [issuer1.clone(), issuer2.clone(), issuer3.clone()])
        );

        client.register_issuer(&issuer1);
        assert_eq!(
            client.list_issuers(),
            Vec::from_array(&env, [issuer1.clone(), issuer2.clone(), issuer3.clone()])
        );

        client.deregister_issuer(&issuer1);
        assert_eq!(
            client.list_issuers(),
            Vec::from_array(&env, [issuer2, issuer3])
        );
    }

    #[test]
    fn test_reregistering_deregistered_issuer_does_not_duplicate_index() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        client.deregister_issuer(&issuer);
        client.register_issuer(&issuer);

        // list_issuers must show the issuer exactly once even though it went
        // through register -> deregister -> register.
        assert_eq!(
            client.list_issuers(),
            Vec::from_array(&env, [issuer.clone()])
        );

        // And it must be able to anchor VCs again now that it's re-trusted.
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[3u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);
    }

    #[test]
    fn test_get_issuer_count_and_paginated_basic() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Initially zero issuers
        assert_eq!(client.get_issuer_count(), 0);
        assert_eq!(client.get_issuers_paginated(&0, &10), Vec::new(&env));
        assert_eq!(client.get_issuers_paginated(&5, &10), Vec::new(&env));

        let issuer1 = Address::generate(&env);
        let issuer2 = Address::generate(&env);
        let issuer3 = Address::generate(&env);
        let issuer4 = Address::generate(&env);
        let issuer5 = Address::generate(&env);

        client.register_issuer(&issuer1);
        client.register_issuer(&issuer2);
        client.register_issuer(&issuer3);
        client.register_issuer(&issuer4);
        client.register_issuer(&issuer5);

        assert_eq!(client.get_issuer_count(), 5);

        // Page 1: offset 0, limit 2
        let page1 = client.get_issuers_paginated(&0, &2);
        assert_eq!(page1.len(), 2);
        assert_eq!(page1.get(0).unwrap(), issuer1);
        assert_eq!(page1.get(1).unwrap(), issuer2);

        // Page 2: offset 2, limit 2
        let page2 = client.get_issuers_paginated(&2, &2);
        assert_eq!(page2.len(), 2);
        assert_eq!(page2.get(0).unwrap(), issuer3);
        assert_eq!(page2.get(1).unwrap(), issuer4);

        // Page 3: offset 4, limit 2 (only 1 item remains)
        let page3 = client.get_issuers_paginated(&4, &2);
        assert_eq!(page3.len(), 1);
        assert_eq!(page3.get(0).unwrap(), issuer5);

        // Offset equal to total count returns empty
        let page_exact_end = client.get_issuers_paginated(&5, &2);
        assert_eq!(page_exact_end.len(), 0);

        // Offset beyond total count returns empty
        let page_beyond = client.get_issuers_paginated(&100, &10);
        assert_eq!(page_beyond.len(), 0);

        // Zero limit returns empty
        let page_zero_limit = client.get_issuers_paginated(&0, &0);
        assert_eq!(page_zero_limit.len(), 0);
    }

    #[test]
    fn test_get_issuers_paginated_enforces_max_limit_50() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Register 55 issuers
        let mut registered = std::vec::Vec::new();
        for _ in 0..55 {
            let issuer = Address::generate(&env);
            client.register_issuer(&issuer);
            registered.push(issuer);
        }

        assert_eq!(client.get_issuer_count(), 55);

        // Requesting limit 100 must be clamped to 50
        let page = client.get_issuers_paginated(&0, &100);
        assert_eq!(page.len(), 50);
        for i in 0..50 {
            assert_eq!(page.get(i as u32).unwrap(), registered[i]);
        }

        // Fetch remaining 5
        let remainder = client.get_issuers_paginated(&50, &50);
        assert_eq!(remainder.len(), 5);
        for i in 0..5 {
            assert_eq!(remainder.get(i as u32).unwrap(), registered[50 + i]);
        }

        // list_issuers returns the first page bounded to 50
        let first_page = client.list_issuers();
        assert_eq!(first_page.len(), 50);

        // Deregister the first issuer and verify pagination shifts correctly
        client.deregister_issuer(&registered[0]);
        assert_eq!(client.get_issuer_count(), 54);
        let page_after_dereg = client.get_issuers_paginated(&0, &2);
        assert_eq!(page_after_dereg.get(0).unwrap(), registered[1]);
        assert_eq!(page_after_dereg.get(1).unwrap(), registered[2]);
    }

    #[test]
    fn test_is_verified_true_after_vc_anchored() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        assert!(!client.is_verified(&subject));

        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        assert!(client.is_verified(&subject));
    }

    #[test]
    fn test_anchor_did_stores_cid() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://Qm...");
        client.anchor_did(&subject, &cid);
    }

    #[test]
    fn test_anchor_did_rejects_empty_cid() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "");
        let result = client.try_anchor_did(&subject, &cid);
        assert_eq!(result, Err(Ok(IdentityOracleError::InvalidCID)));
    }

    #[test]
    fn test_anchor_did_rejects_single_space_cid() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, " ");
        let result = client.try_anchor_did(&subject, &cid);
        assert_eq!(result, Err(Ok(IdentityOracleError::InvalidCID)));
    }

    #[test]
    fn test_anchor_did_rejects_invalid_prefix() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "invalid-cid-data");
        let result = client.try_anchor_did(&subject, &cid);
        assert_eq!(result, Err(Ok(IdentityOracleError::InvalidCID)));
    }

    #[test]
    #[test]
    fn anchor_did_cid_validation_v0() {
        // CIDv0: base58btc multihash, starts with "Qm", 46 chars total.
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "QmYwAPJzagoJzrKSTTkG8w6zWZSNxrCYhpDkxQottEwHym");
        assert_eq!(cid.len(), 46);
        client.anchor_did(&subject, &cid);
        assert_eq!(client.get_did_document(&subject), Some(cid));
    }

    #[test]
    fn anchor_did_cid_validation_v1() {
        // CIDv1: multibase base32, starts with "bafy".
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(
            &env,
            "bafy2bzacedw4hc6k2vxtcmfmr3jtcl6yvqohqmvtqj7lhyzuejcxgxvl6yv4",
        );
        assert!(cid.len() <= MAX_CID_LENGTH);
        client.anchor_did(&subject, &cid);
        assert_eq!(client.get_did_document(&subject), Some(cid));
    }

    #[test]
    fn anchor_did_cid_validation_invalid() {
        // Strings that are not valid IPFS CIDs must be rejected.
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);

        // Empty string.
        let empty = String::from_str(&env, "");
        assert_eq!(
            client.try_anchor_did(&subject, &empty),
            Err(Ok(IdentityOracleError::InvalidCID))
        );

        // Wrong prefix (not "Qm", "bafy", or "ipfs://").
        let bad_prefix = String::from_str(&env, "notacidvalue");
        assert_eq!(
            client.try_anchor_did(&subject, &bad_prefix),
            Err(Ok(IdentityOracleError::InvalidCID))
        );

        // Arbitrary text that is neither a CID nor a valid prefix.
        let gibberish = String::from_str(&env, "hello world");
        assert_eq!(
            client.try_anchor_did(&subject, &gibberish),
            Err(Ok(IdentityOracleError::InvalidCID))
        );
    }

    fn test_anchor_did_accepts_valid_ipfs_cid() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(
            &env,
            "ipfs://QmYwAPJzagoJzrKSTTkG8w6zWZSNxrCYhpDkxQottEwHym",
        );
        client.anchor_did(&subject, &cid);

        let subject2 = Address::generate(&env);
        let cid2 = String::from_str(
            &env,
            "bafy2bzacedw4hc6k2vxtcmfmr3jtcl6yvqohqmvtqj7lhyzuejcxgxvl6yv4",
        );
        client.anchor_did(&subject2, &cid2);

        let subject3 = Address::generate(&env);
        let cid3 = String::from_str(&env, "QmVocdeKSNbd9jkc3pDjq9FdAVLpiHrfQFwcJMgB7aXZi3");
        client.anchor_did(&subject3, &cid3);
    }

    #[test]
    fn test_get_did_document_returns_cid_after_anchor() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDIDDocument");

        // Before anchoring, get_did_document returns None
        assert!(client.get_did_document(&subject).is_none());

        // Anchor the DID
        client.anchor_did(&subject, &cid);

        // After anchoring, get_did_document returns the CID
        let result = client.get_did_document(&subject);
        assert!(result.is_some());
        assert_eq!(result.unwrap(), cid);
    }

    #[test]
    fn test_get_did_document_returns_none_for_unknown_subject() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);

        // Subject has never anchored a DID
        assert!(client.get_did_document(&subject).is_none());
    }

    #[test]
    fn test_anchor_did_overwrite() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let cid_first = String::from_str(&env, "ipfs://QmFirstCID123456789");
        client.anchor_did(&subject, &cid_first);

        // Second call with different CID overwrites the first
        let cid_second = String::from_str(&env, "ipfs://QmSecondCID987654321");
        client.anchor_did(&subject, &cid_second);

        // Verify storage contains the second CID
        let stored: String = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .get(&DataKey::DIDDocument(subject.clone()))
                .unwrap()
        });
        assert_eq!(stored, cid_second);
    }

    #[test]
    fn test_vc_count_increments_correctly() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        assert_eq!(client.get_vc_count(&subject), 0);

        for i in 0..3u8 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            client.anchor_vc(&issuer, &subject, &vc_hash);
        }

        assert_eq!(client.get_vc_count(&subject), 3);
    }

    #[test]
    fn test_duplicate_vc_hash_same_issuer_returns_error() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[42u8; 32]);

        // First anchor should succeed
        assert!(client.try_anchor_vc(&issuer, &subject, &vc_hash).is_ok());

        // A repeat is explicitly rejected, with the original record unchanged.
        assert_eq!(
            client.try_anchor_vc(&issuer, &subject, &vc_hash),
            Err(Ok(IdentityOracleError::DuplicateVC))
        );

        // Count should be 1, not 2
        assert_eq!(client.get_total_vc_count(&subject), 1);
        assert_eq!(client.get_active_vc_count(&subject), 1);
    }

    #[test]
    fn test_cross_issuer_duplicate_cannot_overwrite_credential_type() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let issuer_a = Address::generate(&env);
        let issuer_b = Address::generate(&env);
        let subject = Address::generate(&env);
        let other_subject = Address::generate(&env);
        let hash = BytesN::from_array(&env, &[42; 32]);
        let kyc = Symbol::new(&env, "kyc");
        let income = Symbol::new(&env, "income");
        client.initialize(&admin);
        client.register_issuer(&issuer_a);
        client.register_issuer(&issuer_b);

        client.anchor_vc_typed(&issuer_a, &subject, &hash, &kyc);
        assert_eq!(
            client.try_anchor_vc_typed(&issuer_b, &subject, &hash, &income),
            Err(Ok(IdentityOracleError::DuplicateVC))
        );
        assert_eq!(client.get_vc_credential_type(&subject, &hash), kyc);
        assert!(client.has_credential_type(&subject, &kyc));
        assert!(!client.has_credential_type(&subject, &income));
        assert_eq!(client.get_total_vc_count(&subject), 1);
        assert_eq!(client.get_active_vc_count(&subject), 1);

        // A revoked record retains the reservation, preventing historical
        // type metadata from being reassigned by a different issuer.
        client.mark_vc_revoked(&issuer_a, &subject, &hash);
        assert_eq!(
            client.try_anchor_vc_typed(&issuer_b, &subject, &hash, &income),
            Err(Ok(IdentityOracleError::DuplicateVC))
        );
        assert_eq!(client.get_vc_credential_type(&subject, &hash), kyc);
        assert_eq!(client.get_total_vc_count(&subject), 1);

        // Uniqueness is scoped to a subject, not the entire contract.
        client.anchor_vc_typed(&issuer_b, &other_subject, &hash, &income);
        assert_eq!(client.get_vc_credential_type(&other_subject, &hash), income);
    }

    #[test]
    fn test_get_active_vc_count_survives_extended_ttl() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);

        client.initialize(&admin);
        client.register_issuer(&issuer);

        let vc_hash_1 = BytesN::from_array(&env, &[1u8; 32]);
        let vc_hash_2 = BytesN::from_array(&env, &[2u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash_1);
        client.anchor_vc(&issuer, &subject, &vc_hash_2);

        env.as_contract(&contract_id, || {
            env.storage().instance().extend_ttl(6_000_000, 6_000_000);
        });

        env.ledger().with_mut(|l| {
            l.sequence_number += PERS_TTL_EXTEND - 1;
        });

        assert_eq!(client.get_active_vc_count(&subject), 2);
    }

    #[test]
    fn test_get_active_vc_count_excludes_revoked() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);

        for i in 0..3u8 {
            let hash_arr = [i; 32];
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            client.anchor_vc(&issuer, &subject, &vc_hash);
        }

        for i in 0..2u8 {
            let hash_arr = [i; 32];
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            client.mark_vc_revoked(&issuer, &subject, &vc_hash);
        }

        assert_eq!(client.get_active_vc_count(&subject), 1);
    }

    #[test]
    fn test_get_active_vc_count_cached_cost_stays_flat() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let mut costs = Vec::new(&env);
        for vc_total in [5u32, 10u32, 20u32] {
            let subject = Address::generate(&env);
            for i in 0..vc_total {
                let mut hash_arr = [0u8; 32];
                hash_arr[0] = i as u8;
                let vc_hash = BytesN::from_array(&env, &hash_arr);
                client.anchor_vc(&issuer, &subject, &vc_hash);
            }

            let count = client.get_active_vc_count(&subject);
            assert_eq!(count, vc_total);

            costs.push_back(env.cost_estimate().budget().cpu_instruction_cost());
        }

        let cost_5 = costs.get(0).unwrap();
        let cost_10 = costs.get(1).unwrap();
        let cost_20 = costs.get(2).unwrap();

        std::println!(
            "get_active_vc_count cached cpu instructions: 5 VCs = {}, 10 VCs = {}, 20 VCs = {}",
            cost_5,
            cost_10,
            cost_20
        );

        let max_cost = core::cmp::max(core::cmp::max(cost_5, cost_10), cost_20);
        let min_cost = core::cmp::min(core::cmp::min(cost_5, cost_10), cost_20);
        assert!(
            max_cost - min_cost <= 25_000,
            "expected cached get_active_vc_count costs to stay roughly flat, got 5={} 10={} 20={}",
            cost_5,
            cost_10,
            cost_20
        );

        const MAINNET_CPU_LIMIT: u64 = 600_000_000;
        assert!(
            max_cost < MAINNET_CPU_LIMIT,
            "expected cached get_active_vc_count to stay under the mainnet CPU limit"
        );
    }

    #[test]
    fn test_get_active_vc_count_cached_cost_stays_flat_with_registry() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let registry_id = env.register(MockRevocationRegistry, ());
        client.set_revocation_registry(&registry_id);

        let mut costs = Vec::new(&env);
        for vc_total in [5u32, 10u32, 20u32] {
            let subject = Address::generate(&env);
            for i in 0..vc_total {
                let mut hash_arr = [0u8; 32];
                hash_arr[0] = i as u8;
                let vc_hash = BytesN::from_array(&env, &hash_arr);
                client.anchor_vc(&issuer, &subject, &vc_hash);
            }

            let count = client.get_active_vc_count(&subject);
            assert_eq!(count, vc_total);

            costs.push_back(env.cost_estimate().budget().cpu_instruction_cost());
        }

        let cost_5 = costs.get(0).unwrap();
        let cost_10 = costs.get(1).unwrap();
        let cost_20 = costs.get(2).unwrap();

        std::println!(
            "get_active_vc_count cached (registry configured) cpu instructions: 5 VCs = {}, 10 VCs = {}, 20 VCs = {}",
            cost_5,
            cost_10,
            cost_20
        );

        let max_cost = core::cmp::max(core::cmp::max(cost_5, cost_10), cost_20);
        let min_cost = core::cmp::min(core::cmp::min(cost_5, cost_10), cost_20);
        assert!(
            max_cost - min_cost <= 25_000,
            "expected get_active_vc_count with registry configured to cost O(1) (flat), got 5={} 10={} 20={}",
            cost_5,
            cost_10,
            cost_20
        );

        const MAINNET_CPU_LIMIT: u64 = 600_000_000;
        assert!(
            max_cost < MAINNET_CPU_LIMIT,
            "expected get_active_vc_count with registry configured to stay under the mainnet CPU limit"
        );
    }

    #[test]
    fn test_mark_vc_revoked_panics_for_unknown_hash() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let known_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &known_hash);

        let unknown_hash = BytesN::from_array(&env, &[2u8; 32]);
        let res = client.try_mark_vc_revoked(&issuer, &subject, &unknown_hash);
        assert_eq!(res, Err(Ok(IdentityOracleError::VCNotFound)));
    }

    #[test]
    fn test_revoked_vc_fails_is_verified() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        assert!(client.is_verified(&subject));

        client.mark_vc_revoked(&issuer, &subject, &vc_hash);

        assert!(!client.is_verified(&subject));
    }

    #[test]
    fn test_list_revoked_for_subject() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let hash1 = BytesN::from_array(&env, &[1u8; 32]);
        let hash2 = BytesN::from_array(&env, &[2u8; 32]);
        let hash3 = BytesN::from_array(&env, &[3u8; 32]);
        client.anchor_vc(&issuer, &subject, &hash1);
        client.anchor_vc(&issuer, &subject, &hash2);
        client.anchor_vc(&issuer, &subject, &hash3);

        assert_eq!(client.list_revoked_for_subject(&subject).len(), 0);

        client.mark_vc_revoked(&issuer, &subject, &hash2);

        let revoked = client.list_revoked_for_subject(&subject);
        assert_eq!(revoked.len(), 1);
        assert_eq!(revoked.get(0).unwrap(), hash2);
    }

    #[test]
    fn test_upgrade_emits_wasm_hash() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        client.initialize(&Address::generate(&env));
        // Soroban SDK 22.0.11 doctest contract, used as a valid upgrade target.
        let wasm = include_bytes!("../test_fixtures/upgrade_target.wasm");
        let hash = env.deployer().upload_contract_wasm(wasm.as_slice());
        client.upgrade(&hash);
        let (id, topics, data) = env.events().all().last().unwrap();
        assert_eq!(id, contract_id);
        assert_eq!(topics, (symbol_short!("Upgrade"),).into_val(&env));
        let emitted: BytesN<32> = data.try_into_val(&env).unwrap();
        assert_eq!(emitted, hash);
    }

    #[test]
    fn test_upgrade_rejects_without_admin_auth() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Withdraw the blanket auth mock: with an empty auth list, admin's
        // require_auth() inside require_admin() has nothing authorizing the
        // invocation, so it fails before the call ever reaches
        // deployer().update_current_contract_wasm() (which would separately
        // fail on an unregistered hash regardless of auth â€” that's not what
        // this test is checking).
        env.mock_auths(&[]);
        let res = client.try_upgrade(&BytesN::from_array(&env, &[0u8; 32]));
        assert!(res.is_err());
    }

    #[test]
    fn test_initialize_sets_admin_and_emits_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let stored: Address = env.as_contract(&contract_id, || {
            env.storage().instance().get(&DataKey::Admin).unwrap()
        });
        assert_eq!(stored, admin);
    }

    #[test]
    fn test_get_admin_returns_none_until_initialized_then_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        assert_eq!(client.get_admin(), None);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        assert_eq!(client.get_admin(), Some(admin));
    }

    #[test]
    fn test_is_paused_default_false_and_pause_unpause() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        assert!(!client.is_paused());

        let admin = Address::generate(&env);
        client.initialize(&admin);
        assert!(!client.is_paused());

        client.pause();
        assert!(client.is_paused());

        client.unpause();
        assert!(!client.is_paused());
    }

    #[test]
    fn test_paused_issuer_management_migration_and_reactivation() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let new_issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.register_issuer(&issuer);
        client.deactivate_identity(&subject);
        client.pause();

        assert_eq!(
            client.try_register_issuer(&new_issuer),
            Err(Ok(IdentityOracleError::ContractPaused))
        );
        assert_eq!(
            client.try_deregister_issuer(&issuer),
            Err(Ok(IdentityOracleError::ContractPaused))
        );
        assert_eq!(
            client.try_migrate(),
            Err(Ok(IdentityOracleError::ContractPaused))
        );
        assert_eq!(
            client.try_reactivate_identity(&subject),
            Err(Ok(soroban_sdk::Error::from_contract_error(
                IdentityOracleError::ContractPaused as u32,
            )))
        );
        env.as_contract(&contract_id, || {
            assert_eq!(
                env.storage()
                    .persistent()
                    .get::<_, bool>(&DataKey::TrustedIssuer(issuer.clone())),
                Some(true)
            );
            assert_eq!(
                env.storage()
                    .persistent()
                    .get::<_, bool>(&DataKey::TrustedIssuer(new_issuer.clone())),
                None
            );
            assert_eq!(
                env.storage()
                    .persistent()
                    .get::<_, bool>(&DataKey::Deactivated(subject.clone())),
                Some(true)
            );
        });
        client.unpause();
        client.register_issuer(&new_issuer);
        client.deregister_issuer(&issuer);
        client.migrate();
        client.reactivate_identity(&subject);
    }

    #[test]
    fn test_delegation_requires_registered_issuer() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let delegate = Address::generate(&env);
        client.initialize(&admin);
        assert_eq!(
            client.try_add_issuer_delegate(&issuer, &delegate),
            Err(Ok(IdentityOracleError::IssuerNotRegistered))
        );
        env.as_contract(&contract_id, || {
            assert!(!env
                .storage()
                .persistent()
                .has(&DataKey::IssuerDelegate(issuer.clone(), delegate.clone())));
        });
        client.register_issuer(&issuer);
        client.add_issuer_delegate(&issuer, &delegate);
        client.remove_issuer_delegate(&issuer, &delegate);
        client.deregister_issuer(&issuer);
        assert_eq!(
            client.try_add_issuer_delegate(&issuer, &delegate),
            Err(Ok(IdentityOracleError::IssuerNotRegistered))
        );
    }

    #[test]
    fn test_admin_transfer_two_step() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin1 = Address::generate(&env);
        let admin2 = Address::generate(&env);
        let issuer = Address::generate(&env);

        client.initialize(&admin1);

        // propose new admin
        client.propose_new_admin(&admin2);

        // accept by proposed admin
        client.accept_admin(&admin2);

        // new admin can register issuer
        client.register_issuer(&issuer);
    }

    #[test]
    fn test_non_pending_admin_cannot_accept() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin1 = Address::generate(&env);
        let admin2 = Address::generate(&env);
        let non_admin = Address::generate(&env);

        client.initialize(&admin1);
        client.propose_new_admin(&admin2);

        // non_admin tries to accept
        let res = client.try_accept_admin(&non_admin);
        assert_eq!(res, Err(Ok(IdentityOracleError::NotAuthorized)));
    }
    #[test]
    fn test_maintain_storage_succeeds_for_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Admin can call maintain_storage without error
        let res = client.try_maintain_storage();
        assert!(res.is_ok());
    }

    #[test]
    fn test_maintain_storage_fails_for_non_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Withdraw blanket auth so require_admin fails
        env.mock_auths(&[]);
        let res = client.try_maintain_storage();
        assert!(res.is_err());
    }

    #[test]
    #[should_panic(expected = "Error(Contract, #1)")]
    fn test_initialize_already_initialized() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let admin2 = Address::generate(&env);
        client.initialize(&admin2);
    }

    // -----------------------------------------------------------------------
    // Revocation Registry configuration tests
    // -----------------------------------------------------------------------

    /// Verifies that `get_revocation_registry` returns `None` before
    /// configuration, matching the intended initial state.
    #[test]
    fn test_get_revocation_registry_returns_none_after_initialize() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let registry = client.get_revocation_registry();
        assert!(
            registry.is_none(),
            "RevocationRegistryId should be None after initialization"
        );
    }

    // -----------------------------------------------------------------------
    // Revocation Registry configuration tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_protocol_stats_default_zero() {
        let env = Env::default();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_dids_anchored, 0);
        assert_eq!(stats.total_vcs_anchored, 0);
        assert_eq!(stats.total_vcs_revoked, 0);
    }

    #[test]
    fn test_protocol_stats_increments_on_anchor_did() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDIDStats");
        client.anchor_did(&subject, &cid);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_dids_anchored, 1);

        let updated_cid = String::from_str(&env, "ipfs://QmUpdatedDIDStats");
        client.anchor_did(&subject, &updated_cid);
        assert_eq!(client.get_protocol_stats().total_dids_anchored, 1);
        assert_eq!(client.get_did_document(&subject), Some(updated_cid));

        let subject2 = Address::generate(&env);
        let cid2 = String::from_str(&env, "ipfs://QmTestDIDStats2");
        client.anchor_did(&subject2, &cid2);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_dids_anchored, 2);
    }

    /// Verifies that `set_revocation_registry` correctly stores the address
    /// and `get_revocation_registry` returns it.
    #[test]
    fn test_set_revocation_registry_sets_address() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let registry_id = env.register(MockRevocationRegistry, ());

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Initially None
        assert!(client.get_revocation_registry().is_none());

        // Set the registry
        client.set_revocation_registry(&registry_id);

        // Now should return Some
        let stored = client.get_revocation_registry();
        assert!(
            stored.is_some(),
            "RevocationRegistryId should be Some after set_revocation_registry"
        );
        assert_eq!(stored.unwrap(), registry_id);
    }

    #[test]
    fn test_protocol_stats_increments_on_anchor_vc() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_vcs_anchored, 1);

        let vc_hash2 = BytesN::from_array(&env, &[2u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash2);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_vcs_anchored, 2);
    }

    /// Verifies that `set_revocation_registry` can update an existing
    /// registry address to a new one.
    #[test]
    fn test_set_revocation_registry_can_update() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let registry_id_1 = env.register(MockRevocationRegistry, ());
        let registry_id_2 = env.register(MockRevocationRegistry, ());

        let admin = Address::generate(&env);
        client.initialize(&admin);

        // Set to first registry
        client.set_revocation_registry(&registry_id_1);
        assert_eq!(client.get_revocation_registry().unwrap(), registry_id_1);

        // Update to second registry
        client.set_revocation_registry(&registry_id_2);
        assert_eq!(client.get_revocation_registry().unwrap(), registry_id_2);
    }

    #[test]
    fn test_protocol_stats_increments_on_mark_vc_revoked() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        client.mark_vc_revoked(&issuer, &subject, &vc_hash);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_vcs_anchored, 1);
        assert_eq!(stats.total_vcs_revoked, 1);
    }

    #[test]
    fn test_protocol_stats_increments_on_deactivate_did() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDIDDeact");
        client.anchor_did(&subject, &cid);

        let vc_hash1 = BytesN::from_array(&env, &[1u8; 32]);
        let vc_hash2 = BytesN::from_array(&env, &[2u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash1);
        client.anchor_vc(&issuer, &subject, &vc_hash2);

        client.deactivate_did(&subject);

        let stats = client.get_protocol_stats();
        assert_eq!(stats.total_dids_anchored, 1);
        assert_eq!(stats.total_vcs_anchored, 2);
        assert_eq!(stats.total_vcs_revoked, 2);
    }

    #[test]
    fn test_deactivate_did_sets_deactivated_flag_and_removes_did_document() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDeactivateDidFlag");
        client.anchor_did(&subject, &cid);

        let vc_hash = BytesN::from_array(&env, &[7u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        assert!(client.is_verified(&subject));
        assert!(!client.is_deactivated(&subject));
        assert!(client.get_did_document(&subject).is_some());

        client.deactivate_did(&subject);

        // Regression test for the bug this issue reports: previously
        // `deactivate_did` never set the `Deactivated` flag, so
        // `is_deactivated` (which `credit-oracle` relies on via
        // cross-contract call) kept returning `false` after a subject
        // called `deactivate_did`, letting their score still be computed.
        assert!(client.is_deactivated(&subject));

        // Full deactivation also removes the DID document.
        assert!(client.get_did_document(&subject).is_none());

        // And, as before, VCs are revoked / not verified / active count 0.
        assert!(!client.is_verified(&subject));
        assert_eq!(client.get_active_vc_count(&subject), 0);
    }

    #[test]
    fn test_deactivate_identity_does_not_remove_did_document() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDeactivateIdentityKeepsDid");
        client.anchor_did(&subject, &cid);

        client.deactivate_identity(&subject);

        // Unlike `deactivate_did`, `deactivate_identity` leaves the DID
        // document CID in place.
        assert_eq!(client.get_did_document(&subject), Some(cid));
        assert!(client.is_deactivated(&subject));
    }

    #[test]
    fn test_deactivate_identity_sets_flag_and_revokes_vcs() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let cid = String::from_str(&env, "ipfs://QmTestDID");
        client.anchor_did(&subject, &cid);

        // Anchor 3 VCs
        let vc_hash1 = BytesN::from_array(&env, &[1u8; 32]);
        let vc_hash2 = BytesN::from_array(&env, &[2u8; 32]);
        let vc_hash3 = BytesN::from_array(&env, &[3u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash1);
        client.anchor_vc(&issuer, &subject, &vc_hash2);
        client.anchor_vc(&issuer, &subject, &vc_hash3);

        assert!(client.is_verified(&subject));
        assert_eq!(client.get_active_vc_count(&subject), 3);
        assert!(!client.is_deactivated(&subject));

        // Deactivate
        let revoked = client.deactivate_identity(&subject);
        assert_eq!(revoked, 3);

        // Verify flag is set
        assert!(client.is_deactivated(&subject));

        // is_verified returns false
        assert!(!client.is_verified(&subject));

        // Active VC count is 0
        assert_eq!(client.get_active_vc_count(&subject), 0);

        // Total VC count unchanged
        assert_eq!(client.get_total_vc_count(&subject), 3);
    }

    #[test]
    fn test_reactivate_identity_clears_flag() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        assert!(client.is_verified(&subject));

        // Deactivate
        client.deactivate_identity(&subject);
        assert!(client.is_deactivated(&subject));
        assert!(!client.is_verified(&subject));

        // Reactivate
        client.reactivate_identity(&subject);

        // Flag is cleared
        assert!(!client.is_deactivated(&subject));

        // is_verified still returns false because VCs were revoked during deactivation
        assert!(!client.is_verified(&subject));

        // Active VC count is still 0
        assert_eq!(client.get_active_vc_count(&subject), 0);
    }

    #[test]
    fn test_deactivate_reactivate_full_lifecycle() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        // Initial: verified
        assert!(client.is_verified(&subject));
        assert_eq!(client.get_active_vc_count(&subject), 1);

        // Deactivate
        let revoked = client.deactivate_identity(&subject);
        assert_eq!(revoked, 1);
        assert!(client.is_deactivated(&subject));
        assert!(!client.is_verified(&subject));
        assert_eq!(client.get_active_vc_count(&subject), 0);

        // Reactivate
        client.reactivate_identity(&subject);
        assert!(!client.is_deactivated(&subject));

        // VCs are still revoked, so not verified
        assert!(!client.is_verified(&subject));
        assert_eq!(client.get_active_vc_count(&subject), 0);

        // Issue a new VC - should become verified again
        let vc_hash2 = BytesN::from_array(&env, &[2u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash2);
        assert!(client.is_verified(&subject));
        assert_eq!(client.get_active_vc_count(&subject), 1);
    }

    #[test]
    fn test_deactivate_identity_with_no_vcs_returns_zero() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let subject = Address::generate(&env);

        // No VCs at all
        assert!(!client.is_verified(&subject));
        assert!(!client.is_deactivated(&subject));

        let revoked = client.deactivate_identity(&subject);
        assert_eq!(revoked, 0);
        assert!(client.is_deactivated(&subject));
    }

    #[test]
    fn test_protocol_stats_no_increment_on_dedup_vc() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[42u8; 32]);

        client.anchor_vc(&issuer, &subject, &vc_hash);
        let stats_after_first = client.get_protocol_stats();
        assert_eq!(stats_after_first.total_vcs_anchored, 1);

        // A rejected duplicate must not change protocol counters.
        assert_eq!(
            client.try_anchor_vc(&issuer, &subject, &vc_hash),
            Err(Ok(IdentityOracleError::DuplicateVC))
        );
        let stats_after_dedup = client.get_protocol_stats();
        assert_eq!(stats_after_dedup.total_vcs_anchored, 1);
    }

    #[test]
    fn test_vc_limit_reached_at_max() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);

        for i in 0..100u8 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            hash_arr[1] = 1;
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            client.anchor_vc(&issuer, &subject, &vc_hash);
        }

        let mut hash_arr = [0u8; 32];
        hash_arr[0] = 101;
        hash_arr[1] = 1;
        let vc_hash_101 = BytesN::from_array(&env, &hash_arr);
        let result = client.try_anchor_vc(&issuer, &subject, &vc_hash_101);
        assert_eq!(result, Err(Ok(IdentityOracleError::VCLimitReached)));
    }

    #[test]
    fn test_revoked_vcs_do_not_count_toward_limit() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);

        for i in 0..100u8 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            hash_arr[1] = 2;
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            client.anchor_vc(&issuer, &subject, &vc_hash);
        }
        for i in 0..50u8 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            hash_arr[1] = 2;
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            client.mark_vc_revoked(&issuer, &subject, &vc_hash);
        }

        for i in 0..50u8 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            hash_arr[1] = 3;
            let vc_hash = BytesN::from_array(&env, &hash_arr);
            client.anchor_vc(&issuer, &subject, &vc_hash);
        }

        assert_eq!(client.get_active_vc_count(&subject), 100);
    }

    #[test]
    fn test_total_vc_anchor_cap_bounds_revoked_growth() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);

        let hash = |batch: u8, i: u8| {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            hash_arr[1] = batch;
            BytesN::from_array(&env, &hash_arr)
        };

        // Fill the active cap, revoke everything, refill: 200 total entries,
        // 100 of them revoked. The active cap alone would allow this cycle
        // to repeat forever.
        for i in 0..100u8 {
            client.anchor_vc(&issuer, &subject, &hash(4, i));
        }
        for i in 0..100u8 {
            client.mark_vc_revoked(&issuer, &subject, &hash(4, i));
        }
        for i in 0..100u8 {
            client.anchor_vc(&issuer, &subject, &hash(5, i));
        }
        assert_eq!(client.get_total_vc_count(&subject), MAX_TOTAL_VC_ANCHORS);
        assert_eq!(client.get_active_vc_count(&subject), 100);

        // Freeing an active slot does not free a total slot: the next new
        // credential is rejected by the total cap, not the active cap.
        client.mark_vc_revoked(&issuer, &subject, &hash(5, 0));
        assert_eq!(client.get_active_vc_count(&subject), 99);
        let result = client.try_anchor_vc(&issuer, &subject, &hash(6, 0));
        assert_eq!(
            result,
            Err(Ok(IdentityOracleError::TotalVCLimitReached))
        );
        assert_eq!(client.get_total_vc_count(&subject), MAX_TOTAL_VC_ANCHORS);

        // Re-anchoring an existing hash is rejected as a duplicate (even at
        // the cap), and existing queries keep working.
        assert_eq!(
            client.try_anchor_vc(&issuer, &subject, &hash(5, 1)),
            Err(Ok(IdentityOracleError::DuplicateVC))
        );
        assert_eq!(client.get_total_vc_count(&subject), MAX_TOTAL_VC_ANCHORS);
        assert!(client.verify_vc(&subject, &hash(5, 1)));
        assert!(!client.verify_vc(&subject, &hash(4, 0)));
        assert_eq!(client.list_revoked_for_subject(&subject).len(), 101);
    }

    #[test]
    fn test_anchor_did_accepts_exactly_65_byte_cid() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let mut cid_str = std::string::String::from("ipfs://");
        while cid_str.len() < 65 {
            cid_str.push('a');
        }
        let cid = String::from_str(&env, &cid_str);

        client.anchor_did(&subject, &cid);

        let stored = client.get_did_document(&subject);
        assert_eq!(stored.unwrap(), cid);
    }

    #[test]
    fn test_anchor_did_rejects_256_byte_cid() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let subject = Address::generate(&env);
        let mut cid_str = std::string::String::from("ipfs://");
        while cid_str.len() < 256 {
            cid_str.push('a');
        }
        let cid = String::from_str(&env, &cid_str);

        let result = client.try_anchor_did(&subject, &cid);
        assert_eq!(result, Err(Ok(IdentityOracleError::InvalidCID)));
    }

    #[test]
    fn test_anchor_vc_typed_with_arbitrary_credential_types() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);

        // Test with various credential types that should work
        let credential_types = [
            "kyc",
            "employment",
            "education",
            "identity",
            "credit_score",
            "test",
            "a",                   // single character
            "very_long_type_name", // longer name
        ];

        for (i, type_name) in credential_types.iter().enumerate() {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i as u8;
            hash_arr[1] = 42; // distinguishing byte
            let vc_hash = BytesN::from_array(&env, &hash_arr);

            let credential_type = Symbol::new(&env, type_name);
            let result = client.try_anchor_vc_typed(&issuer, &subject, &vc_hash, &credential_type);

            // Should succeed for all valid credential types
            assert!(
                result.is_ok(),
                "Failed to anchor VC with credential type: {}",
                type_name
            );
        }
    }

    #[test]
    fn test_anchor_vc_typed_vc_limit_with_credential_types() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);

        let subject = Address::generate(&env);

        // Anchor exactly 100 VCs with different credential types
        for i in 0..100u8 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            hash_arr[1] = 10; // distinguishing byte
            let vc_hash = BytesN::from_array(&env, &hash_arr);

            // Vary credential types to simulate fuzz input
            let credential_type = match i % 4 {
                0 => Symbol::new(&env, "kyc"),
                1 => Symbol::new(&env, "employment"),
                2 => Symbol::new(&env, "education"),
                _ => Symbol::new(&env, "identity"),
            };

            let result = client.try_anchor_vc_typed(&issuer, &subject, &vc_hash, &credential_type);
            assert!(
                result.is_ok(),
                "Failed to anchor VC {} with credential type",
                i
            );
        }

        // The 101st VC should fail with VCLimitReached
        let mut hash_arr = [0u8; 32];
        hash_arr[0] = 101;
        hash_arr[1] = 10;
        let vc_hash_101 = BytesN::from_array(&env, &hash_arr);
        let credential_type = Symbol::new(&env, "test");

        let result = client.try_anchor_vc_typed(&issuer, &subject, &vc_hash_101, &credential_type);
        assert_eq!(result, Err(Ok(IdentityOracleError::VCLimitReached)));
    }

    #[test]
    fn test_get_vc_credential_type_returns_shared_credential_type() {
        // The credit-oracle reads this function cross-contract and treats the
        // result as a `credential_type::CredentialType`. Anchoring a typed VC
        // and reading it back through the shared alias pins that contract: an
        // untyped VC must default to `generic`, a typed one must return its
        // label, and both must round-trip through the shared type.
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let untyped_hash = BytesN::from_array(&env, &[1u8; 32]);
        client.anchor_vc(&issuer, &subject, &untyped_hash);

        let typed_hash = BytesN::from_array(&env, &[2u8; 32]);
        client.anchor_vc_typed(&issuer, &subject, &typed_hash, &Symbol::new(&env, "kyc"));

        let default_type: CredentialType = client.get_vc_credential_type(&subject, &untyped_hash);
        assert_eq!(default_type, symbol_short!("generic"));

        let stored_type: CredentialType = client.get_vc_credential_type(&subject, &typed_hash);
        assert_eq!(stored_type, Symbol::new(&env, "kyc"));
    }

    #[test]
    fn test_has_credential_type_true_for_active_matching_credential() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let kyc = Symbol::new(&env, "kyc");
        client.anchor_vc_typed(
            &issuer,
            &subject,
            &BytesN::from_array(&env, &[1u8; 32]),
            &kyc,
        );
        assert!(client.has_credential_type(&subject, &kyc));
    }

    #[test]
    fn test_has_credential_type_false_when_none_anchored_or_type_absent() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);
        let stranger = Address::generate(&env);

        let kyc = Symbol::new(&env, "kyc");
        // Nothing anchored at all.
        assert!(!client.has_credential_type(&subject, &kyc));

        // Anchored credential of a different type does not match.
        client.anchor_vc_typed(
            &issuer,
            &subject,
            &BytesN::from_array(&env, &[1u8; 32]),
            &Symbol::new(&env, "income"),
        );
        assert!(!client.has_credential_type(&subject, &kyc));
        // Another subject's credentials never leak across subjects.
        assert!(!client.has_credential_type(&stranger, &Symbol::new(&env, "income")));
    }

    #[test]
    fn test_has_credential_type_false_once_all_of_that_type_are_revoked() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let kyc = Symbol::new(&env, "kyc");
        let kyc_a = BytesN::from_array(&env, &[1u8; 32]);
        let kyc_b = BytesN::from_array(&env, &[2u8; 32]);
        client.anchor_vc_typed(&issuer, &subject, &kyc_a, &kyc);
        client.anchor_vc_typed(&issuer, &subject, &kyc_b, &kyc);
        assert!(client.has_credential_type(&subject, &kyc));

        // One of two revoked: still true.
        client.mark_vc_revoked(&issuer, &subject, &kyc_a);
        assert!(client.has_credential_type(&subject, &kyc));

        // All revoked: false.
        client.mark_vc_revoked(&issuer, &subject, &kyc_b);
        assert!(!client.has_credential_type(&subject, &kyc));
    }

    #[test]
    fn test_has_credential_type_with_multiple_credential_types() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let kyc = Symbol::new(&env, "kyc");
        let income = Symbol::new(&env, "income");
        let employment = Symbol::new(&env, "employment");
        let kyc_hash = BytesN::from_array(&env, &[1u8; 32]);
        let income_hash = BytesN::from_array(&env, &[2u8; 32]);
        let employment_hash = BytesN::from_array(&env, &[3u8; 32]);
        client.anchor_vc_typed(&issuer, &subject, &kyc_hash, &kyc);
        client.anchor_vc_typed(&issuer, &subject, &income_hash, &income);
        client.anchor_vc_typed(&issuer, &subject, &employment_hash, &employment);

        assert!(client.has_credential_type(&subject, &kyc));
        assert!(client.has_credential_type(&subject, &income));
        assert!(client.has_credential_type(&subject, &employment));
        assert!(!client.has_credential_type(&subject, &Symbol::new(&env, "education")));

        // Revoking one type leaves the others untouched.
        client.mark_vc_revoked(&issuer, &subject, &income_hash);
        assert!(client.has_credential_type(&subject, &kyc));
        assert!(!client.has_credential_type(&subject, &income));
        assert!(client.has_credential_type(&subject, &employment));
    }

    #[test]
    fn test_has_credential_type_untyped_credentials_are_generic() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        client.anchor_vc(&issuer, &subject, &BytesN::from_array(&env, &[9u8; 32]));
        assert!(client.has_credential_type(&subject, &symbol_short!("generic")));
        assert!(!client.has_credential_type(&subject, &Symbol::new(&env, "kyc")));
    }

    #[test]
    fn test_has_credential_type_false_after_identity_deactivation() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let kyc = Symbol::new(&env, "kyc");
        client.anchor_vc_typed(
            &issuer,
            &subject,
            &BytesN::from_array(&env, &[1u8; 32]),
            &kyc,
        );
        assert!(client.has_credential_type(&subject, &kyc));
        client.deactivate_identity(&subject);
        assert!(!client.has_credential_type(&subject, &kyc));
    }

    #[test]
    fn test_deactivated_subject_cannot_anchor_credentials() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let delegate = Address::generate(&env);
        let subject = Address::generate(&env);
        let hash = BytesN::from_array(&env, &[1; 32]);
        let credential_type = Symbol::new(&env, "kyc");
        client.initialize(&admin);
        client.register_issuer(&issuer);
        client.add_issuer_delegate(&issuer, &delegate);
        client.deactivate_identity(&subject);

        let rejected = Err(Ok(IdentityOracleError::SubjectDeactivated));
        assert_eq!(client.try_anchor_vc(&issuer, &subject, &hash), rejected);
        assert_eq!(
            client.try_anchor_vc_typed(&issuer, &subject, &hash, &credential_type),
            rejected
        );
        assert_eq!(
            client.try_anchor_vc_as_delegate(&issuer, &delegate, &subject, &hash),
            rejected
        );
        assert_eq!(
            client.try_anchor_vc_typed_as_delegate(
                &issuer, &delegate, &subject, &hash, &credential_type
            ),
            rejected
        );
        assert_eq!(client.get_total_vc_count(&subject), 0);
        client.reactivate_identity(&subject);
        assert!(client.try_anchor_vc(&issuer, &subject, &hash).is_ok());
        assert!(client.verify_vc(&subject, &hash));
    }

    #[test]
    fn test_deactivated_subject_verification_rejects_active_legacy_records() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let hash = BytesN::from_array(&env, &[2; 32]);
        let missing = BytesN::from_array(&env, &[3; 32]);
        client.initialize(&admin);
        client.register_issuer(&issuer);
        client.anchor_vc(&issuer, &subject, &hash);
        assert!(client.verify_vc(&subject, &hash));

        // Model a legacy state with a live record and a deactivated subject;
        // the current deactivation method normally revokes existing records.
        env.as_contract(&id, || {
            env.storage().persistent().set(&DataKey::Deactivated(subject.clone()), &true);
        });
        assert!(!client.verify_vc(&subject, &hash));
        let mut hashes = Vec::new(&env);
        hashes.push_back(hash.clone());
        hashes.push_back(missing);
        hashes.push_back(hash);
        let results = client.batch_verify_vc(&subject, &hashes);
        assert_eq!(results.len(), 3);
        assert!(results.iter().all(|value| !value));
        let empty: Vec<BytesN<32>> = Vec::new(&env);
        assert_eq!(client.batch_verify_vc(&subject, &empty).len(), 0);
    }

    #[test]
    fn test_batch_verify_vc_mixed_credentials() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let vc_valid1 = BytesN::from_array(&env, &[10u8; 32]);
        let vc_valid2 = BytesN::from_array(&env, &[20u8; 32]);
        let vc_revoked = BytesN::from_array(&env, &[30u8; 32]);
        let vc_unknown = BytesN::from_array(&env, &[40u8; 32]);

        client.anchor_vc(&issuer, &subject, &vc_valid1);
        client.anchor_vc(&issuer, &subject, &vc_valid2);
        client.anchor_vc(&issuer, &subject, &vc_revoked);

        // Revoke vc_revoked
        client.mark_vc_revoked(&issuer, &subject, &vc_revoked);

        let mut hashes = Vec::new(&env);
        hashes.push_back(vc_valid1.clone());
        hashes.push_back(vc_unknown.clone());
        hashes.push_back(vc_valid2.clone());
        hashes.push_back(vc_revoked.clone());

        let results = client.batch_verify_vc(&subject, &hashes);
        assert_eq!(results.len(), 4);
        assert_eq!(results.get(0).unwrap(), true);
        assert_eq!(results.get(1).unwrap(), false);
        assert_eq!(results.get(2).unwrap(), true);
        assert_eq!(results.get(3).unwrap(), false);

        // Verify matches individual verify_vc
        assert_eq!(
            results.get(0).unwrap(),
            client.verify_vc(&subject, &vc_valid1)
        );
        assert_eq!(
            results.get(1).unwrap(),
            client.verify_vc(&subject, &vc_unknown)
        );
        assert_eq!(
            results.get(2).unwrap(),
            client.verify_vc(&subject, &vc_valid2)
        );
        assert_eq!(
            results.get(3).unwrap(),
            client.verify_vc(&subject, &vc_revoked)
        );
    }

    #[test]
    fn test_batch_verify_vc_empty_input() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        let subject = Address::generate(&env);

        let empty_hashes: Vec<BytesN<32>> = Vec::new(&env);
        let results = client.batch_verify_vc(&subject, &empty_hashes);
        assert_eq!(results.len(), 0);
    }

    #[test]
    fn test_batch_verify_vc_rejects_oversized_batch() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        client.register_issuer(&issuer);
        let subject = Address::generate(&env);

        let vc_hash = BytesN::from_array(&env, &[42u8; 32]);
        client.anchor_vc(&issuer, &subject, &vc_hash);

        // Exactly at the cap succeeds.
        let mut at_cap = Vec::new(&env);
        for _ in 0..MAX_VERIFY_BATCH_SIZE {
            at_cap.push_back(vc_hash.clone());
        }
        let results = client.batch_verify_vc(&subject, &at_cap);
        assert_eq!(results.len(), MAX_VERIFY_BATCH_SIZE);
        assert!(results.iter().all(|valid| valid));

        // One over the cap is rejected with the typed error, before any
        // anchor scanning happens.
        let mut over_cap = at_cap.clone();
        over_cap.push_back(vc_hash.clone());
        let result = client.try_batch_verify_vc(&subject, &over_cap);
        assert_eq!(result, Err(Ok(IdentityOracleError::BatchTooLarge)));
    }

    #[test]
    fn test_migrate_converts_legacy_issuers_index() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(IdentityOracle, ());
        let client = IdentityOracleClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer1 = Address::generate(&env);
        let issuer2 = Address::generate(&env);
        let issuer3 = Address::generate(&env);

        // Seed pre-v3 state directly: legacy vector holding a tombstoned
        // issuer between two trusted ones, no indexed entries, version 2.
        env.as_contract(&contract_id, || {
            let mut legacy = Vec::new(&env);
            legacy.push_back(issuer1.clone());
            legacy.push_back(issuer2.clone());
            legacy.push_back(issuer3.clone());
            env.storage()
                .persistent()
                .set(&DataKey::IssuersIndex, &legacy);
            env.storage()
                .persistent()
                .set(&DataKey::TrustedIssuer(issuer1.clone()), &true);
            env.storage()
                .persistent()
                .set(&DataKey::TrustedIssuer(issuer2.clone()), &false);
            env.storage()
                .persistent()
                .set(&DataKey::TrustedIssuer(issuer3.clone()), &true);
            env.storage().persistent().remove(&DataKey::IssuerCount);
            env.storage()
                .instance()
                .set(&DataKey::StorageVersion, &2u32);
        });

        // Read paths stay correct before migration via the legacy fallback.
        assert_eq!(client.get_issuer_count(), 2);
        let page = client.get_issuers_paginated(&0, &10);
        assert_eq!(page.len(), 2);
        assert_eq!(page.get(0).unwrap(), issuer1);
        assert_eq!(page.get(1).unwrap(), issuer3);

        client.migrate();

        // Tombstoned issuer dropped, order preserved, legacy entry removed.
        assert_eq!(client.get_issuer_count(), 2);
        let page = client.get_issuers_paginated(&0, &10);
        assert_eq!(page.len(), 2);
        assert_eq!(page.get(0).unwrap(), issuer1);
        assert_eq!(page.get(1).unwrap(), issuer3);
        env.as_contract(&contract_id, || {
            assert!(!env.storage().persistent().has(&DataKey::IssuersIndex));
            assert_eq!(
                env.storage()
                    .persistent()
                    .get::<_, u32>(&DataKey::IssuerCount),
                Some(2)
            );
            assert_eq!(
                env.storage()
                    .instance()
                    .get::<_, u32>(&DataKey::StorageVersion),
                Some(3)
            );
        });

        // Migration is idempotent, and indexed writes keep working after it:
        // deregistering shifts later entries down, re-registering appends.
        client.migrate();
        client.deregister_issuer(&issuer1);
        assert_eq!(client.get_issuer_count(), 1);
        assert_eq!(
            client.get_issuers_paginated(&0, &10).get(0).unwrap(),
            issuer3
        );
        client.register_issuer(&issuer1);
        assert_eq!(client.get_issuer_count(), 2);
        let page = client.get_issuers_paginated(&0, &10);
        assert_eq!(page.get(0).unwrap(), issuer3);
        assert_eq!(page.get(1).unwrap(), issuer1);
    }
}
