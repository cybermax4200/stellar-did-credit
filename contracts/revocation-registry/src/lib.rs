#![no_std]
//! Revocation registry contract for the Stellar DID Credit protocol.
//!
//! Maintains an on-chain list of revoked verifiable credential hashes.
use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, Address, BytesN, Env,
    IntoVal, Symbol, Vec,
};

// ---------------------------------------------------------------------------
// Auth helper
// ---------------------------------------------------------------------------

fn require_admin(env: &Env) -> Result<Address, RevocationRegistryError> {
    let admin: Address = env
        .storage()
        .instance()
        .get(&RevocationKey::Admin)
        .ok_or(RevocationRegistryError::NotAuthorized)?;
    admin.require_auth();
    Ok(admin)
}

fn ensure_not_paused(env: &Env) -> Result<(), RevocationRegistryError> {
    if env
        .storage()
        .instance()
        .get(&RevocationKey::Paused)
        .unwrap_or(false)
    {
        Err(RevocationRegistryError::ContractPaused)
    } else {
        Ok(())
    }
}

fn enter_guard(env: &Env) -> Result<(), RevocationRegistryError> {
    if env
        .storage()
        .temporary()
        .has(&RevocationKey::ReentrancyLock)
    {
        return Err(RevocationRegistryError::ReentrancyDetected);
    }
    env.storage()
        .temporary()
        .set(&RevocationKey::ReentrancyLock, &true);
    Ok(())
}

fn exit_guard(env: &Env) {
    env.storage()
        .temporary()
        .remove(&RevocationKey::ReentrancyLock);
}

/// Enforce the linked oracle's trust decision before claiming any hash.
/// Standalone deployments retain their legacy issuer-auth-only behavior.
fn ensure_trusted_issuer(env: &Env, issuer: &Address) -> Result<(), RevocationRegistryError> {
    if let Some(oracle) = env
        .storage()
        .instance()
        .get::<_, Address>(&RevocationKey::IdentityOracleId)
    {
        enter_guard(env)?;
        let result = env.try_invoke_contract::<bool, soroban_sdk::InvokeError>(
            &oracle,
            &Symbol::new(env, "is_trusted_issuer"),
            soroban_sdk::vec![env, issuer.clone().into_val(env)],
        );
        exit_guard(env);
        if !matches!(result, Ok(Ok(true))) {
            return Err(RevocationRegistryError::NotAuthorized);
        }
    }
    Ok(())
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum RevocationRegistryError {
    AlreadyInitialized = 1,
    NotAuthorized = 2,
    IssuerMismatch = 3,
    NoPendingAdmin = 4,
    BatchTooLarge = 5,
    ContractPaused = 6,
    ReentrancyDetected = 7,
    /// Batch limit must be between 1 and MAX_BATCH_SIZE.
    InvalidBatchLimit = 8,
    EmptyBatch = 9,
    /// Revocation reason code must be between 0 and 4.
    InvalidRevocationReason = 10,
    /// `unpause` was called while the contract is not paused.
    NotPaused = 11,
}

/// Standard revocation reason codes.
#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum RevocationReason {
    /// No specific reason provided.
    Unspecified = 0,
    /// The credential subject's signing key was compromised.
    KeyCompromise = 1,
    /// The subject's affiliation changed.
    AffiliationChanged = 2,
    /// The credential was replaced by a newer credential.
    Superseded = 3,
    /// The credential's purpose or the subject's operation ceased.
    CessationOfOperation = 4,
}

/// Entry for `batch_revoke_with_subjects`, pairing a credential hash with its
/// subject address and standard revocation reason code (`0..=4`).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchRevocationEntry {
    pub subject: Address,
    pub vc_hash: BytesN<32>,
    pub reason: u32,
}

#[contracttype]
pub enum RevocationKey {
    Admin,
    Paused,
    PendingAdmin,
    IdentityOracleId,
    RegisteredVCIssuer(BytesN<32>),
    Status(BytesN<32>),
    IssuerOfVC(BytesN<32>),
    /// Legacy unbounded key retained for compatibility; no longer read or written.
    IssuerRevokedList(Address),
    IssuerRevokedIndex(Address, u32),
    IssuerRevokedCount(Address),
    IsRevokedByIssuer(Address, BytesN<32>),
    ReentrancyLock,
    BatchLimit,
    RevocationReason(BytesN<32>),
}

const INSTANCE_BUMP_THRESHOLD: u32 = 5000;
const INSTANCE_BUMP_AMOUNT: u32 = 500_000;

const PERS_TTL_THRESHOLD: u32 = 120_960; // ~7 days
const PERS_TTL_EXTEND: u32 = 518_400; // ~30 days

/// Hard safety cap for batch revoke operations.
const MAX_BATCH_SIZE: u32 = 100;
/// Maximum number of revocation hashes returned by a single list query.
const MAX_PAGE_SIZE: u32 = 100;

fn append_issuer_revocation(
    env: &Env,
    issuer: &Address,
    vc_hash: &BytesN<32>,
    count: &mut u32,
) -> bool {
    let revoked_key = RevocationKey::IsRevokedByIssuer(issuer.clone(), vc_hash.clone());
    if env.storage().persistent().has(&revoked_key) {
        return false;
    }

    env.storage().persistent().set(
        &RevocationKey::IssuerRevokedIndex(issuer.clone(), *count),
        vc_hash,
    );
    env.storage().persistent().set(&revoked_key, &true);
    *count += 1;
    true
}

fn list_issuer_revocations(
    env: &Env,
    issuer: &Address,
    cursor: u32,
    limit: u32,
) -> Vec<BytesN<32>> {
    let mut result = Vec::new(env);
    let count: u32 = env
        .storage()
        .persistent()
        .get(&RevocationKey::IssuerRevokedCount(issuer.clone()))
        .unwrap_or(0);
    let end = cursor.saturating_add(limit.min(MAX_PAGE_SIZE)).min(count);

    for index in cursor.min(count)..end {
        if let Some(hash) = env
            .storage()
            .persistent()
            .get(&RevocationKey::IssuerRevokedIndex(issuer.clone(), index))
        {
            result.push_back(hash);
        }
    }
    result
}

fn validate_batch_size(env: &Env, len: u32) -> Result<(), RevocationRegistryError> {
    if len == 0 {
        return Err(RevocationRegistryError::EmptyBatch);
    }
    if len > MAX_BATCH_SIZE {
        return Err(RevocationRegistryError::BatchTooLarge);
    }

    let batch_limit: u32 = env
        .storage()
        .instance()
        .get(&RevocationKey::BatchLimit)
        .unwrap_or(MAX_BATCH_SIZE);
    if len > batch_limit {
        return Err(RevocationRegistryError::BatchTooLarge);
    }
    Ok(())
}

fn record_revocation_entry(
    env: &Env,
    issuer: &Address,
    vc_hash: &BytesN<32>,
    reason: u32,
    count: &mut u32,
) -> Result<bool, RevocationRegistryError> {
    let registered: Option<Address> = env
        .storage()
        .persistent()
        .get(&RevocationKey::RegisteredVCIssuer(vc_hash.clone()));

    match registered {
        Some(existing) => {
            if existing != *issuer {
                return Err(RevocationRegistryError::IssuerMismatch);
            }
        }
        None => {
            env.storage()
                .persistent()
                .set(&RevocationKey::RegisteredVCIssuer(vc_hash.clone()), issuer);
        }
    }

    env.storage()
        .persistent()
        .set(&RevocationKey::Status(vc_hash.clone()), &true);
    env.storage()
        .persistent()
        .set(&RevocationKey::IssuerOfVC(vc_hash.clone()), issuer);
    env.storage()
        .persistent()
        .set(&RevocationKey::RevocationReason(vc_hash.clone()), &reason);
    env.storage().persistent().extend_ttl(
        &RevocationKey::Status(vc_hash.clone()),
        PERS_TTL_THRESHOLD,
        PERS_TTL_EXTEND,
    );
    env.storage().persistent().extend_ttl(
        &RevocationKey::IssuerOfVC(vc_hash.clone()),
        PERS_TTL_THRESHOLD,
        PERS_TTL_EXTEND,
    );
    env.storage().persistent().extend_ttl(
        &RevocationKey::RevocationReason(vc_hash.clone()),
        PERS_TTL_THRESHOLD,
        PERS_TTL_EXTEND,
    );

    let mut appended = false;
    if append_issuer_revocation(env, issuer, vc_hash, count) {
        let index = *count - 1;
        env.storage().persistent().extend_ttl(
            &RevocationKey::IssuerRevokedIndex(issuer.clone(), index),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        env.storage().persistent().extend_ttl(
            &RevocationKey::IsRevokedByIssuer(issuer.clone(), vc_hash.clone()),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        appended = true;
    }

    env.events().publish(
        (symbol_short!("Revoked"),),
        (issuer.clone(), vc_hash.clone(), reason),
    );
    Ok(appended)
}

fn finalize_batch_revocation(
    env: &Env,
    issuer: &Address,
    count_key: &RevocationKey,
    count: u32,
    list_modified: bool,
    batch_len: u32,
) {
    if list_modified {
        env.storage().persistent().set(count_key, &count);
        env.storage()
            .persistent()
            .extend_ttl(count_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
    }

    env.events()
        .publish((symbol_short!("BatchRev"),), (issuer.clone(), batch_len));
}

fn execute_batch_revoke_with_subjects(
    env: &Env,
    issuer: &Address,
    entries: &Vec<BatchRevocationEntry>,
) -> Result<(), RevocationRegistryError> {
    let identity_oracle_id = env
        .storage()
        .instance()
        .get::<_, Address>(&RevocationKey::IdentityOracleId);
    let count_key = RevocationKey::IssuerRevokedCount(issuer.clone());
    let mut count: u32 = env.storage().persistent().get(&count_key).unwrap_or(0);
    let mut list_modified = false;

    for entry in entries.iter() {
        if record_revocation_entry(env, issuer, &entry.vc_hash, entry.reason, &mut count)? {
            list_modified = true;
        }

        if let Some(ref oracle_id) = identity_oracle_id {
            env.invoke_contract::<()>(
                oracle_id,
                &Symbol::new(env, "mark_vc_revoked"),
                soroban_sdk::vec![
                    env,
                    issuer.clone().into_val(env),
                    entry.subject.clone().into_val(env),
                    entry.vc_hash.clone().into_val(env)
                ],
            );
        }
    }

    finalize_batch_revocation(env, issuer, &count_key, count, list_modified, entries.len());
    Ok(())
}

#[contract]
pub struct RevocationRegistry;

#[contractimpl]
impl RevocationRegistry {
    /// Initialize the registry. Production deployments must link an updated
    /// identity oracle with `set_identity_oracle` before accepting revocations.
    /// Without that link, any signing issuer can claim an unregistered hash.
    pub fn initialize(env: Env, admin: Address) -> Result<(), RevocationRegistryError> {
        if env.storage().instance().has(&RevocationKey::Admin) {
            return Err(RevocationRegistryError::AlreadyInitialized);
        }
        admin.require_auth();
        env.storage().instance().set(&RevocationKey::Admin, &admin);
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.events()
            .publish((Symbol::new(&env, "Initialized"),), admin);
        env.storage()
            .instance()
            .set(&RevocationKey::BatchLimit, &MAX_BATCH_SIZE);
        Ok(())
    }

    /// Pause revocations; returns ContractPaused if already paused.
    pub fn pause(env: Env) -> Result<(), RevocationRegistryError> {
        require_admin(&env)?;
        ensure_not_paused(&env)?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage().instance().set(&RevocationKey::Paused, &true);
        env.events().publish((symbol_short!("Paused"),), ());
        Ok(())
    }

    /// Resume revocations after an emergency `pause`.
    ///
    /// Auth: `admin` must be the stored admin and must authorize the call. The
    /// admin may be a Stellar multi-signature account (or a custom account
    /// contract), in which case the network enforces its signing thresholds
    /// before this function runs; no separate multi-sig logic is needed here.
    ///
    /// Errors:
    /// - `NotAuthorized` if `admin` is not the stored admin (or the contract is
    ///   not initialized).
    /// - `NotPaused` if the contract is not currently paused. No state is
    ///   written and no event is emitted in that case.
    ///
    /// On success sets `Paused` to `false` and emits `Unpaused`; revocations
    /// resume immediately.
    pub fn unpause(env: Env, admin: Address) -> Result<(), RevocationRegistryError> {
        let stored_admin: Address = env
            .storage()
            .instance()
            .get(&RevocationKey::Admin)
            .ok_or(RevocationRegistryError::NotAuthorized)?;
        if admin != stored_admin {
            return Err(RevocationRegistryError::NotAuthorized);
        }
        admin.require_auth();

        let paused: bool = env
            .storage()
            .instance()
            .get(&RevocationKey::Paused)
            .unwrap_or(false);
        if !paused {
            return Err(RevocationRegistryError::NotPaused);
        }

        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage().instance().set(&RevocationKey::Paused, &false);
        env.events().publish((symbol_short!("Unpaused"),), ());
        Ok(())
    }

    pub fn is_paused(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&RevocationKey::Paused)
            .unwrap_or(false)
    }

    pub fn get_batch_limit(env: Env) -> u32 {
        env.storage()
            .instance()
            .get(&RevocationKey::BatchLimit)
            .unwrap_or(MAX_BATCH_SIZE)
    }

    pub fn set_batch_limit(
        env: Env,
        admin: Address,
        limit: u32,
    ) -> Result<(), RevocationRegistryError> {
        ensure_not_paused(&env)?;
        let stored_admin = require_admin(&env)?;
        if admin != stored_admin {
            return Err(RevocationRegistryError::NotAuthorized);
        }
        if limit == 0 || limit > MAX_BATCH_SIZE {
            return Err(RevocationRegistryError::InvalidBatchLimit);
        }
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage()
            .instance()
            .set(&RevocationKey::BatchLimit, &limit);
        env.events()
            .publish((symbol_short!("BatchLim"),), (admin, limit));
        Ok(())
    }

    /// Link an identity oracle implementing `is_trusted_issuer`. Thereafter,
    /// issuer trust checks fail closed if the oracle is unavailable or incompatible.
    pub fn set_identity_oracle(
        env: Env,
        identity_oracle_id: Address,
    ) -> Result<(), RevocationRegistryError> {
        ensure_not_paused(&env)?;
        require_admin(&env)?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage()
            .instance()
            .set(&RevocationKey::IdentityOracleId, &identity_oracle_id);
        env.events()
            .publish((symbol_short!("IdOSet"),), identity_oracle_id);
        Ok(())
    }

    pub fn propose_new_admin(env: Env, new_admin: Address) -> Result<(), RevocationRegistryError> {
        let admin = require_admin(&env)?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.storage()
            .instance()
            .set(&RevocationKey::PendingAdmin, &new_admin);
        env.events()
            .publish((symbol_short!("AdProp"),), (admin, new_admin));
        Ok(())
    }

    pub fn accept_admin(env: Env, new_admin: Address) -> Result<(), RevocationRegistryError> {
        ensure_not_paused(&env)?;
        let pending: Option<Address> = env.storage().instance().get(&RevocationKey::PendingAdmin);
        match pending {
            Some(p) => {
                if p != new_admin {
                    return Err(RevocationRegistryError::NotAuthorized);
                }
            }
            None => return Err(RevocationRegistryError::NoPendingAdmin),
        }

        new_admin.require_auth();
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        let previous: Address = env
            .storage()
            .instance()
            .get(&RevocationKey::Admin)
            .ok_or(RevocationRegistryError::NotAuthorized)?;
        env.storage()
            .instance()
            .set(&RevocationKey::Admin, &new_admin);
        env.storage()
            .instance()
            .remove(&RevocationKey::PendingAdmin);
        env.events()
            .publish((symbol_short!("AdAccept"),), (previous, new_admin));
        Ok(())
    }

    /// Revoke a single verifiable credential by its hash.
    ///
    /// Revocation status is stored globally keyed by `vc_hash`
    /// (`Status` / `IssuerOfVC` / `RegisteredVCIssuer`); no subject entry is
    /// persisted in this contract. `subject` is still required: when an
    /// identity oracle is linked via `set_identity_oracle`, `revoke` forwards
    /// `(issuer, subject, vc_hash)` to its `mark_vc_revoked`, which flags the
    /// subject's anchor record. The resulting per-subject view is queryable
    /// through `IdentityOracle::list_revoked_for_subject`.
    /// Records `RevocationReason::Unspecified` as the default reason.
    pub fn revoke(
        env: Env,
        issuer: Address,
        subject: Address,
        vc_hash: BytesN<32>,
    ) -> Result<(), RevocationRegistryError> {
        Self::revoke_with_reason(env, issuer, subject, vc_hash, 0)
    }

    /// Revoke a credential and record a standard reason code in `0..=4`.
    pub fn revoke_with_reason(
        env: Env,
        issuer: Address,
        subject: Address,
        vc_hash: BytesN<32>,
        reason: u32,
    ) -> Result<(), RevocationRegistryError> {
        if reason > RevocationReason::CessationOfOperation as u32 {
            return Err(RevocationRegistryError::InvalidRevocationReason);
        }
        ensure_not_paused(&env)?;
        issuer.require_auth();
        ensure_trusted_issuer(&env, &issuer)?;

        let registered: Option<Address> = env
            .storage()
            .persistent()
            .get(&RevocationKey::RegisteredVCIssuer(vc_hash.clone()));

        match registered {
            Some(existing) => {
                if existing != issuer {
                    return Err(RevocationRegistryError::IssuerMismatch);
                }
            }
            None => {
                env.storage()
                    .persistent()
                    .set(&RevocationKey::RegisteredVCIssuer(vc_hash.clone()), &issuer);
            }
        }

        env.storage()
            .persistent()
            .set(&RevocationKey::Status(vc_hash.clone()), &true);
        env.storage()
            .persistent()
            .set(&RevocationKey::IssuerOfVC(vc_hash.clone()), &issuer);
        env.storage()
            .persistent()
            .set(&RevocationKey::RevocationReason(vc_hash.clone()), &reason);
        if let Some(identity_oracle_id) = env
            .storage()
            .instance()
            .get::<_, Address>(&RevocationKey::IdentityOracleId)
        {
            enter_guard(&env)?;
            env.invoke_contract::<()>(
                &identity_oracle_id,
                &soroban_sdk::Symbol::new(&env, "mark_vc_revoked"),
                soroban_sdk::vec![
                    &env,
                    issuer.into_val(&env),
                    subject.into_val(&env),
                    vc_hash.clone().into_val(&env)
                ],
            );
            exit_guard(&env);
        }
        env.storage().persistent().extend_ttl(
            &RevocationKey::Status(vc_hash.clone()),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        env.storage().persistent().extend_ttl(
            &RevocationKey::IssuerOfVC(vc_hash.clone()),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        env.storage().persistent().extend_ttl(
            &RevocationKey::RevocationReason(vc_hash.clone()),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );
        env.storage().persistent().extend_ttl(
            &RevocationKey::RegisteredVCIssuer(vc_hash.clone()),
            PERS_TTL_THRESHOLD,
            PERS_TTL_EXTEND,
        );

        let count_key = RevocationKey::IssuerRevokedCount(issuer.clone());
        let mut count: u32 = env.storage().persistent().get(&count_key).unwrap_or(0);
        if append_issuer_revocation(&env, &issuer, &vc_hash, &mut count) {
            env.storage().persistent().set(&count_key, &count);
            env.storage().persistent().extend_ttl(
                &RevocationKey::IssuerRevokedIndex(issuer.clone(), count - 1),
                PERS_TTL_THRESHOLD,
                PERS_TTL_EXTEND,
            );
            env.storage().persistent().extend_ttl(
                &RevocationKey::IsRevokedByIssuer(issuer.clone(), vc_hash.clone()),
                PERS_TTL_THRESHOLD,
                PERS_TTL_EXTEND,
            );
            env.storage()
                .persistent()
                .extend_ttl(&count_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
        }
        env.events()
            .publish((symbol_short!("Revoked"),), (issuer, vc_hash, reason));
        Ok(())
    }

    pub fn is_revoked(env: Env, vc_hash: BytesN<32>) -> bool {
        env.storage()
            .persistent()
            .get(&RevocationKey::Status(vc_hash))
            .unwrap_or(false)
    }

    pub fn get_revocation_record(env: Env, vc_hash: BytesN<32>) -> Option<Address> {
        env.storage()
            .persistent()
            .get(&RevocationKey::IssuerOfVC(vc_hash))
    }

    /// Return the standard revocation reason code recorded for a credential.
    pub fn get_revocation_reason(env: Env, vc_hash: BytesN<32>) -> Option<u32> {
        if let Some(reason) = env
            .storage()
            .persistent()
            .get(&RevocationKey::RevocationReason(vc_hash.clone()))
        {
            Some(reason)
        } else if env
            .storage()
            .persistent()
            .get(&RevocationKey::Status(vc_hash))
            .unwrap_or(false)
        {
            Some(RevocationReason::Unspecified as u32)
        } else {
            None
        }
    }

    pub fn get_revocation_count(env: Env, issuer: Address) -> u32 {
        env.storage()
            .persistent()
            .get(&RevocationKey::IssuerRevokedCount(issuer))
            .unwrap_or(0)
    }

    /// List a range of index positions. Missing entries are skipped, so callers
    /// must advance the cursor by the requested range, not the number returned.
    /// Archived persistent entries must be restored before they can be read.
    pub fn list_revoked(env: Env, issuer: Address, cursor: u32, limit: u32) -> Vec<BytesN<32>> {
        list_issuer_revocations(&env, &issuer, cursor, limit)
    }

    pub fn list_revoked_for_issuer(
        env: Env,
        issuer: Address,
        page: u32,
        limit: u32,
    ) -> Vec<BytesN<32>> {
        let bounded_limit = limit.min(MAX_PAGE_SIZE);
        let cursor = page.saturating_mul(bounded_limit);
        list_issuer_revocations(&env, &issuer, cursor, bounded_limit)
    }

    /// Permissionlessly extend TTL for up to 100 live index entries. `start_index`
    /// and `count` describe index positions, including gaps. Returns the number
    /// of existing entries visited. This cannot restore an archived entry: its
    /// ledger footprint must first be restored by a separate transaction.
    pub fn extend_revocation_ttl(env: Env, issuer: Address, start_index: u32, count: u32) -> u32 {
        let count_key = RevocationKey::IssuerRevokedCount(issuer.clone());
        let total: u32 = env.storage().persistent().get(&count_key).unwrap_or(0);
        let end = start_index
            .saturating_add(count.min(MAX_PAGE_SIZE))
            .min(total);
        let mut visited = 0;
        for index in start_index.min(total)..end {
            let key = RevocationKey::IssuerRevokedIndex(issuer.clone(), index);
            if env.storage().persistent().has(&key) {
                env.storage()
                    .persistent()
                    .extend_ttl(&key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
                visited += 1;
            }
        }
        if visited > 0 {
            env.storage()
                .persistent()
                .extend_ttl(&count_key, PERS_TTL_THRESHOLD, PERS_TTL_EXTEND);
            env.storage()
                .instance()
                .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        }
        visited
    }

    pub fn batch_revoke(
        env: Env,
        issuer: Address,
        vc_hashes: Vec<BytesN<32>>,
    ) -> Result<(), RevocationRegistryError> {
        issuer.require_auth();
        ensure_not_paused(&env)?;
        validate_batch_size(&env, vc_hashes.len())?;
        ensure_trusted_issuer(&env, &issuer)?;

        let count_key = RevocationKey::IssuerRevokedCount(issuer.clone());
        let mut count: u32 = env.storage().persistent().get(&count_key).unwrap_or(0);
        let mut list_modified = false;

        for vc_hash in vc_hashes.iter() {
            if record_revocation_entry(&env, &issuer, &vc_hash, 0u32, &mut count)? {
                list_modified = true;
            }
        }

            env.storage()
                .persistent()
                .set(&RevocationKey::Status(vc_hash.clone()), &true);
            env.storage()
                .persistent()
                .set(&RevocationKey::IssuerOfVC(vc_hash.clone()), &issuer);
            env.storage()
                .persistent()
                .set(&RevocationKey::RevocationReason(vc_hash.clone()), &0u32);
            env.storage().persistent().extend_ttl(
                &RevocationKey::Status(vc_hash.clone()),
                PERS_TTL_THRESHOLD,
                PERS_TTL_EXTEND,
            );
            env.storage().persistent().extend_ttl(
                &RevocationKey::IssuerOfVC(vc_hash.clone()),
                PERS_TTL_THRESHOLD,
                PERS_TTL_EXTEND,
            );
            env.storage().persistent().extend_ttl(
                &RevocationKey::RevocationReason(vc_hash.clone()),
                PERS_TTL_THRESHOLD,
                PERS_TTL_EXTEND,
            );
            env.storage().persistent().extend_ttl(
                &RevocationKey::RegisteredVCIssuer(vc_hash.clone()),
                PERS_TTL_THRESHOLD,
                PERS_TTL_EXTEND,
            );

    /// Batch-revoke credentials with per-entry subject addresses and reason codes (`0..=4`).
    ///
    /// When an `IdentityOracle` is linked via `set_identity_oracle`, each entry is
    /// forwarded to `mark_vc_revoked` inside a `ReentrancyLock`-protected loop so
    /// `ActiveVCCount`, `LastStateChange`, and `ProtocolStats.total_vcs_revoked`
    /// remain synchronized.
    pub fn batch_revoke_with_subjects(
        env: Env,
        issuer: Address,
        entries: Vec<BatchRevocationEntry>,
    ) -> Result<(), RevocationRegistryError> {
        issuer.require_auth();
        ensure_not_paused(&env)?;
        validate_batch_size(&env, entries.len())?;

        for entry in entries.iter() {
            if entry.reason > RevocationReason::CessationOfOperation as u32 {
                return Err(RevocationRegistryError::InvalidRevocationReason);
            }
        }

        ensure_trusted_issuer(&env, &issuer)?;

        // Hold the reentrancy guard across the entire batch loop so no callback
        // during `mark_vc_revoked` can re-enter revocation entrypoints mid-batch.
        enter_guard(&env)?;
        let result = execute_batch_revoke_with_subjects(&env, &issuer, &entries);
        exit_guard(&env);
        result
    }

    pub fn maintain_storage(env: Env) -> Result<(), RevocationRegistryError> {
        ensure_not_paused(&env)?;
        require_admin(&env)?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        Ok(())
    }

    pub fn upgrade(env: Env, new_wasm_hash: BytesN<32>) -> Result<(), RevocationRegistryError> {
        ensure_not_paused(&env)?;
        require_admin(&env)?;
        env.storage()
            .instance()
            .extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
        env.deployer()
            .update_current_contract_wasm(new_wasm_hash.clone());
        env.events()
            .publish((symbol_short!("Upgrade"),), new_wasm_hash);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use soroban_sdk::testutils::storage::Persistent as _;
    use soroban_sdk::testutils::Events;
    use soroban_sdk::testutils::Ledger as _;
    use soroban_sdk::TryIntoVal;
    use soroban_sdk::{testutils::Address as _, Env};

    #[test]
    fn admin_operations_return_typed_error_before_initialization() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &id);
        let admin = Address::generate(&env);
        let hash = BytesN::from_array(&env, &[0; 32]);
        let expected = Err(Ok(RevocationRegistryError::NotAuthorized));
        assert_eq!(client.try_pause(), expected);
        assert_eq!(client.try_set_batch_limit(&admin, &10), expected);
        assert_eq!(client.try_set_identity_oracle(&admin), expected);
        assert_eq!(client.try_propose_new_admin(&admin), expected);
        assert_eq!(client.try_maintain_storage(), expected);
        assert_eq!(client.try_upgrade(&hash), expected);
        assert!(env.events().all().is_empty());
    }

    #[test]
    fn repeated_pause_is_rejected_without_event() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &id);
        let admin = Address::generate(&env);
        client.initialize(&admin);
        client.pause();
        assert_eq!(
            client.try_pause(),
            Err(Ok(RevocationRegistryError::ContractPaused))
        );
        assert!(env.events().all().is_empty());
        assert!(client.is_paused());
        client.unpause(&admin);
        client.pause();
        assert!(client.is_paused());
    }

    #[test]
    fn admin_and_batch_limit_events_include_payloads() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &id);
        let admin = Address::generate(&env);
        let next = Address::generate(&env);
        client.initialize(&admin);
        assert_eq!(
            client.try_set_batch_limit(&admin, &0),
            Err(Ok(RevocationRegistryError::InvalidBatchLimit))
        );
        assert!(env.events().all().is_empty());
        client.set_batch_limit(&admin, &10);
        let (contract, topics, data) = env.events().all().last().unwrap();
        assert_eq!(contract, id);
        assert_eq!(topics, (symbol_short!("BatchLim"),).into_val(&env));
        let value: (Address, u32) = data.try_into_val(&env).unwrap();
        assert_eq!(value, (admin.clone(), 10));
        client.propose_new_admin(&next);
        let (_, topics, data) = env.events().all().last().unwrap();
        assert_eq!(topics, (symbol_short!("AdProp"),).into_val(&env));
        let value: (Address, Address) = data.try_into_val(&env).unwrap();
        assert_eq!(value, (admin.clone(), next.clone()));
        assert_eq!(
            client.try_accept_admin(&Address::generate(&env)),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        assert!(env.events().all().is_empty());
        client.accept_admin(&next);
        let (_, topics, data) = env.events().all().last().unwrap();
        assert_eq!(topics, (symbol_short!("AdAccept"),).into_val(&env));
        let value: (Address, Address) = data.try_into_val(&env).unwrap();
        assert_eq!(value, (admin, next));
    }

    #[test]
    fn upgrade_emits_new_wasm_hash() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &id);
        client.initialize(&Address::generate(&env));
        // Soroban SDK 22.0.11 doctest contract, used as a valid upgrade target.
        let wasm = include_bytes!("../test_fixtures/upgrade_target.wasm");
        let hash = env.deployer().upload_contract_wasm(wasm.as_slice());
        client.upgrade(&hash);
        let (contract, topics, data) = env.events().all().last().unwrap();
        assert_eq!(contract, id);
        assert_eq!(topics, (symbol_short!("Upgrade"),).into_val(&env));
        let value: BytesN<32> = data.try_into_val(&env).unwrap();
        assert_eq!(value, hash);
    }

    #[test]
    fn test_set_batch_limit_and_enforce() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        assert_eq!(client.get_batch_limit(), 100);

        client.set_batch_limit(&admin, &5);
        assert_eq!(client.get_batch_limit(), 5);

        let issuer = Address::generate(&env);
        let mut vc_hashes = Vec::new(&env);
        for i in 0..6 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i as u8;
            vc_hashes.push_back(BytesN::from_array(&env, &hash_arr));
        }

        let res = client.try_batch_revoke(&issuer, &vc_hashes);
        assert_eq!(res, Err(Ok(RevocationRegistryError::BatchTooLarge)));
    }

    #[test]
    fn test_set_batch_limit_rejects_invalid() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let res = client.try_set_batch_limit(&admin, &0);
        assert_eq!(res, Err(Ok(RevocationRegistryError::InvalidBatchLimit)));

        let res = client.try_set_batch_limit(&admin, &101);
        assert_eq!(res, Err(Ok(RevocationRegistryError::InvalidBatchLimit)));
    }

    #[test]
    fn set_identity_oracle_event() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        let identity_oracle_id = Address::generate(&env);
        client.initialize(&admin);
        env.events().all();

        client.set_identity_oracle(&identity_oracle_id);

        let events = env.events().all();
        assert_eq!(events.len(), 1, "expected exactly one event");
        let (event_contract_id, topics, data) = events.get(0).unwrap();
        assert_eq!(event_contract_id, contract_id, "event contract id mismatch");
        assert_eq!(topics.len(), 1, "expected 1 topic element");
        let topic: Symbol = topics
            .get(0)
            .unwrap()
            .try_into_val(&env)
            .expect("topic should be a Symbol");
        assert_eq!(topic, symbol_short!("IdOSet"));
        let event_identity_oracle_id: Address =
            data.try_into_val(&env).expect("data should be an Address");
        assert_eq!(event_identity_oracle_id, identity_oracle_id);
    }

    #[test]
    fn linked_invalid_oracle_fails_closed_for_both_revocation_paths() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let hash = BytesN::from_array(&env, &[11; 32]);
        client.initialize(&Address::generate(&env));
        client.set_identity_oracle(&Address::generate(&env));
        assert_eq!(
            client.try_revoke_with_reason(&issuer, &subject, &hash, &0),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        assert_eq!(
            client.try_batch_revoke(&issuer, &soroban_sdk::vec![&env, hash.clone()]),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        assert!(!client.is_revoked(&hash));
        assert_eq!(client.get_revocation_record(&hash), None);
    }

    #[test]
    fn test_revoke_and_check() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[1u8; 32]);

        assert!(!client.is_revoked(&vc_hash));
        client.revoke(&issuer, &subject, &vc_hash);
        assert!(client.is_revoked(&vc_hash));
        assert_eq!(client.get_revocation_reason(&vc_hash), Some(0));
    }

    #[test]
    fn test_revoke_with_reason_and_reject_invalid_reason() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register_contract(None, RevocationRegistry);
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[9u8; 32]);

        env.events().all();
        client.revoke_with_reason(
            &issuer,
            &subject,
            &vc_hash,
            &(RevocationReason::KeyCompromise as u32),
        );
        let events = env.events().all();
        assert_eq!(client.get_revocation_reason(&vc_hash), Some(1));
        let cessation_hash = BytesN::from_array(&env, &[11u8; 32]);
        client.revoke_with_reason(
            &issuer,
            &subject,
            &cessation_hash,
            &(RevocationReason::CessationOfOperation as u32),
        );
        assert_eq!(client.get_revocation_reason(&cessation_hash), Some(4));
        let mut found_reason_event = false;
        for i in 0..events.len() {
            let (_, topics, data) = events.get(i).unwrap();
            if topics.len() != 1 {
                continue;
            }
            let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if topic != symbol_short!("Revoked") {
                continue;
            }
            let (event_issuer, event_hash, event_reason): (Address, BytesN<32>, u32) =
                data.try_into_val(&env).unwrap();
            if event_hash == vc_hash {
                assert_eq!(event_issuer, issuer);
                assert_eq!(event_reason, 1);
                found_reason_event = true;
            }
        }
        assert!(found_reason_event);

        let invalid_hash = BytesN::from_array(&env, &[10u8; 32]);
        let result = client.try_revoke_with_reason(&issuer, &subject, &invalid_hash, &5);
        assert_eq!(
            result,
            Err(Ok(RevocationRegistryError::InvalidRevocationReason))
        );
        assert!(!client.is_revoked(&invalid_hash));
    }

    #[test]
    fn test_unknown_hash_not_revoked() {
        let env = Env::default();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let vc_hash = BytesN::from_array(&env, &[2u8; 32]);
        assert!(!client.is_revoked(&vc_hash));
        assert_eq!(client.get_revocation_reason(&vc_hash), None);

        env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .set(&RevocationKey::Status(vc_hash.clone()), &true);
        });
        assert_eq!(client.get_revocation_reason(&vc_hash), Some(0));
    }

    #[test]
    fn test_only_registered_issuer_can_revoke() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer_a = Address::generate(&env);
        let issuer_b = Address::generate(&env);
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[3u8; 32]);

        client.revoke(&issuer_a, &subject, &vc_hash);
        client.revoke(&issuer_a, &subject, &vc_hash);

        let res = client.try_revoke(&issuer_b, &subject, &vc_hash);
        assert_eq!(res, Err(Ok(RevocationRegistryError::IssuerMismatch)));
    }

    fn paused_registry(env: &Env) -> (RevocationRegistryClient<'_>, Address) {
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(env, &contract_id);
        let admin = Address::generate(env);
        client.initialize(&admin);
        (client, admin)
    }

    #[test]
    fn test_pause_and_unpause() {
        let env = Env::default();
        let (client, admin) = paused_registry(&env);
        assert!(!client.is_paused());

        client.pause();
        assert!(client.is_paused());
        assert_eq!(
            client.try_set_batch_limit(&admin, &10),
            Err(Ok(RevocationRegistryError::ContractPaused))
        );

        client.unpause(&admin);
        assert!(!client.is_paused());
        assert!(client.try_set_batch_limit(&admin, &10).is_ok());
    }

    /// Lifecycle: revocations work, are blocked while paused, and resume
    /// immediately after `unpause`; the cycle can repeat.
    #[test]
    fn test_pause_unpause_lifecycle_revocations_resume_immediately() {
        let env = Env::default();
        let (client, admin) = paused_registry(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let h1 = BytesN::from_array(&env, &[1u8; 32]);
        let h2 = BytesN::from_array(&env, &[2u8; 32]);
        let h3 = BytesN::from_array(&env, &[3u8; 32]);

        client.revoke(&issuer, &subject, &h1);
        assert!(client.is_revoked(&h1));

        client.pause();
        assert_eq!(
            client.try_revoke(&issuer, &subject, &h2),
            Err(Ok(RevocationRegistryError::ContractPaused))
        );
        assert!(!client.is_revoked(&h2));
        // Reads stay available while paused.
        assert!(client.is_revoked(&h1));

        client.unpause(&admin);
        client.revoke(&issuer, &subject, &h2);
        assert!(client.is_revoked(&h2));

        // A second cycle behaves the same.
        client.pause();
        assert!(client.try_revoke(&issuer, &subject, &h3).is_err());
        client.unpause(&admin);
        client.revoke(&issuer, &subject, &h3);
        assert!(client.is_revoked(&h3));
    }

    #[test]
    fn test_unpause_emits_unpaused_event() {
        let env = Env::default();
        let (client, admin) = paused_registry(&env);
        client.pause();
        env.events().all(); // drain

        client.unpause(&admin);

        let events = env.events().all();
        assert_eq!(events.len(), 1, "expected exactly one event");
        let (_, topics, _) = events.get(0).unwrap();
        assert_eq!(topics.len(), 1);
        let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic, symbol_short!("Unpaused"));
    }

    #[test]
    fn test_unpause_on_unpaused_contract_returns_not_paused() {
        let env = Env::default();
        let (client, admin) = paused_registry(&env);
        assert_eq!(
            client.try_unpause(&admin),
            Err(Ok(RevocationRegistryError::NotPaused))
        );
        assert!(!client.is_paused());

        // After a full cycle, a second unpause is again rejected.
        client.pause();
        client.unpause(&admin);
        assert_eq!(
            client.try_unpause(&admin),
            Err(Ok(RevocationRegistryError::NotPaused))
        );
    }

    #[test]
    fn test_unpause_rejects_non_admin_and_keeps_paused() {
        let env = Env::default();
        let (client, admin) = paused_registry(&env);
        client.pause();

        let intruder = Address::generate(&env);
        assert_eq!(
            client.try_unpause(&intruder),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
        assert!(client.is_paused());

        // The real admin still can.
        client.unpause(&admin);
        assert!(!client.is_paused());
    }

    #[test]
    fn test_unpause_uninitialized_contract_is_not_authorized() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);
        assert_eq!(
            client.try_unpause(&Address::generate(&env)),
            Err(Ok(RevocationRegistryError::NotAuthorized))
        );
    }

    #[test]
    fn test_pause_requires_admin_auth() {
        let env = Env::default();
        let (client, admin) = paused_registry(&env);
        env.mock_auths(&[]);
        assert!(client.try_pause().is_err());
        client.mock_auths(&[]);
        assert!(client.try_unpause(&admin).is_err());
    }

    /// The stored admin must actually authorize `unpause`: passing the right
    /// address without its signature fails and leaves the contract paused.
    #[test]
    fn test_unpause_requires_admin_signature() {
        let env = Env::default();
        let (client, admin) = paused_registry(&env);
        client.pause();
        env.mock_auths(&[]);
        assert!(client.try_unpause(&admin).is_err());
        env.mock_all_auths();
        assert!(client.is_paused());
    }

    #[test]
    fn test_batch_revoke_five_hashes() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let mut vc_hashes = Vec::new(&env);
        for i in 0..5 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i as u8;
            vc_hashes.push_back(BytesN::from_array(&env, &hash_arr));
        }

        client.batch_revoke(&issuer, &vc_hashes);

        for vc_hash in vc_hashes.iter() {
            assert!(client.is_revoked(&vc_hash));
        }
    }

    #[test]
    fn batch_revoke_events() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        let mut vc_hashes = Vec::new(&env);
        for i in 0..3 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = (i + 1) as u8;
            vc_hashes.push_back(BytesN::from_array(&env, &hash_arr));
        }

        // Drain any initialization events
        env.events().all();

        client.batch_revoke(&issuer, &vc_hashes);

        let events = env.events().all();
        assert_eq!(
            events.len(),
            4,
            "expected 3 Revoked events followed by 1 BatchRev event"
        );

        for i in 0..3 {
            let (event_contract_id, topics, data) = events.get(i).unwrap();
            assert_eq!(event_contract_id, contract_id);
            assert_eq!(topics.len(), 1);
            let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            assert_eq!(topic, symbol_short!("Revoked"));
            let (event_issuer, event_hash, event_reason): (Address, BytesN<32>, u32) =
                data.try_into_val(&env).unwrap();
            assert_eq!(event_issuer, issuer);
            assert_eq!(event_hash, vc_hashes.get(i).unwrap());
            assert_eq!(event_reason, 0);
        }

        let (event_contract_id, topics, data) = events.get(3).unwrap();
        assert_eq!(event_contract_id, contract_id);
        assert_eq!(topics.len(), 1);
        let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic, symbol_short!("BatchRev"));
        let (event_issuer, count): (Address, u32) = data.try_into_val(&env).unwrap();
        assert_eq!(event_issuer, issuer);
        assert_eq!(count, 3);
    }

    #[test]
    fn test_batch_revoke_exceeds_limit() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let mut vc_hashes = Vec::new(&env);
        for i in 0..101 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = (i % 256) as u8;
            hash_arr[1] = (i / 256) as u8;
            vc_hashes.push_back(BytesN::from_array(&env, &hash_arr));
        }

        let res = client.try_batch_revoke(&issuer, &vc_hashes);
        assert_eq!(res, Err(Ok(RevocationRegistryError::BatchTooLarge)));
    }

    #[test]
    fn test_batch_revoke_size_boundaries() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);
        let issuer = Address::generate(&env);

        let mut single_hash_batch = Vec::new(&env);
        single_hash_batch.push_back(BytesN::from_array(&env, &[0u8; 32]));
        assert_eq!(
            client.try_batch_revoke(&issuer, &single_hash_batch),
            Ok(Ok(()))
        );

        let mut max_hash_batch = Vec::new(&env);
        for i in 1..=100 {
            let mut hash_arr = [0u8; 32];
            hash_arr[0] = i;
            max_hash_batch.push_back(BytesN::from_array(&env, &hash_arr));
        }
        env.cost_estimate().budget().reset_unlimited();
        assert_eq!(
            client.try_batch_revoke(&issuer, &max_hash_batch),
            Ok(Ok(()))
        );
    }

    #[test]
    fn test_batch_revoke_rejects_empty_batch() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);
        let issuer = Address::generate(&env);
        let vc_hashes = Vec::new(&env);

        assert_eq!(
            client.try_batch_revoke(&issuer, &vc_hashes),
            Err(Ok(RevocationRegistryError::EmptyBatch))
        );
    }

    #[test]
    fn test_admin_transfer_two_step() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin1 = Address::generate(&env);
        let admin2 = Address::generate(&env);
        let admin3 = Address::generate(&env);

        client.initialize(&admin1);
        client.propose_new_admin(&admin2);
        client.accept_admin(&admin2);

        client.propose_new_admin(&admin3);
    }

    #[test]
    #[should_panic(expected = "Error(Contract, #2)")]
    fn test_non_pending_admin_cannot_accept() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin1 = Address::generate(&env);
        let admin2 = Address::generate(&env);
        let non_admin = Address::generate(&env);

        client.initialize(&admin1);
        client.propose_new_admin(&admin2);

        client.accept_admin(&non_admin);
    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]
        #[test]
        fn proptest_batch_revoke_all_marked(
            hash_bytes in proptest::collection::vec(any::<[u8; 32]>(), 1..=50),
        ) {
            let env = Env::default();
            env.mock_all_auths();
            let contract_id = env.register(RevocationRegistry, ());
            let client = RevocationRegistryClient::new(&env, &contract_id);

            let issuer = Address::generate(&env);
            let mut vc_hashes = Vec::new(&env);
            for h in &hash_bytes {
                vc_hashes.push_back(BytesN::from_array(&env, h));
            }

            let result = client.try_batch_revoke(&issuer, &vc_hashes);
            assert!(result.is_ok());

            for h in vc_hashes.iter() {
                prop_assert!(client.is_revoked(&h));
            }
        }
    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]
        #[test]
        fn proptest_is_revoked_idempotent(
            hash_bytes in any::<[u8; 32]>(),
        ) {
            let env = Env::default();
            env.mock_all_auths();
            let contract_id = env.register(RevocationRegistry, ());
            let client = RevocationRegistryClient::new(&env, &contract_id);

            let issuer = Address::generate(&env);
            let subject = Address::generate(&env);
            let vc_hash = BytesN::from_array(&env, &hash_bytes);

            let result = client.try_revoke(&issuer, &subject, &vc_hash);
            assert!(result.is_ok());
            prop_assert!(client.is_revoked(&vc_hash));

            let result = client.try_revoke(&issuer, &subject, &vc_hash);
            assert!(result.is_ok());
            prop_assert!(client.is_revoked(&vc_hash));
        }
    }

    #[test]
    fn test_maintain_storage_succeeds_for_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let res = client.try_maintain_storage();
        assert!(res.is_ok());
    }

    #[test]
    fn test_maintain_storage_fails_for_non_admin() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        env.mock_auths(&[]);
        let res = client.try_maintain_storage();
        assert!(res.is_err());
    }

    #[test]
    fn missing_index_entries_do_not_block_later_positions() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &id);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let first = BytesN::from_array(&env, &[1; 32]);
        let second = BytesN::from_array(&env, &[2; 32]);
        client.revoke(&issuer, &subject, &first);
        client.revoke(&issuer, &subject, &second);
        env.as_contract(&id, || {
            env.storage()
                .persistent()
                .remove(&RevocationKey::IssuerRevokedIndex(issuer.clone(), 0));
        });

        assert!(client.list_revoked(&issuer, &0, &1).is_empty());
        assert_eq!(
            client.list_revoked(&issuer, &0, &2).get(0),
            Some(second.clone())
        );
        assert!(client.list_revoked_for_issuer(&issuer, &0, &1).is_empty());
        assert_eq!(
            client.list_revoked_for_issuer(&issuer, &1, &1).get(0),
            Some(second)
        );
        assert_eq!(client.extend_revocation_ttl(&issuer, &0, &2), 1);
    }

    #[test]
    fn maintenance_extends_only_the_requested_live_range() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        for i in 0..3u8 {
            client.revoke(&issuer, &subject, &BytesN::from_array(&env, &[i; 32]));
        }
        env.as_contract(&id, || {
            env.storage().instance().extend_ttl(6_000_000, 6_000_000)
        });
        env.ledger().set_sequence_number(400_000);
        assert_eq!(client.extend_revocation_ttl(&issuer, &1, &1), 1);
        env.as_contract(&id, || {
            let ttl = |index| {
                env.storage()
                    .persistent()
                    .get_ttl(&RevocationKey::IssuerRevokedIndex(issuer.clone(), index))
            };
            assert_eq!(ttl(1), PERS_TTL_EXTEND);
            assert!(ttl(0) < PERS_TTL_THRESHOLD);
            assert!(ttl(2) < PERS_TTL_THRESHOLD);
            assert_eq!(
                env.storage()
                    .persistent()
                    .get_ttl(&RevocationKey::IssuerRevokedCount(issuer.clone())),
                PERS_TTL_EXTEND
            );
        });
        assert_eq!(
            client.extend_revocation_ttl(&issuer, &u32::MAX, &u32::MAX),
            0
        );
        assert_eq!(client.extend_revocation_ttl(&issuer, &0, &0), 0);
    }

    #[test]
    #[should_panic(expected = "Error(Storage, InternalError)")]
    fn archived_index_requires_external_restoration() {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &id);
        let admin = Address::generate(&env);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        client.initialize(&admin);
        client.revoke(&issuer, &subject, &BytesN::from_array(&env, &[1; 32]));
        client.revoke(&issuer, &subject, &BytesN::from_array(&env, &[2; 32]));
        env.as_contract(&id, || {
            env.storage().instance().extend_ttl(6_000_000, 6_000_000)
        });
        env.ledger().set_sequence_number(400_000);
        assert_eq!(client.extend_revocation_ttl(&issuer, &1, &1), 1);
        env.ledger().set_sequence_number(PERS_TTL_EXTEND + 1);
        // The first index is archived while the count and second index are live.
        // Soroban rejects the read before `Option::None` can be returned.
        client.list_revoked(&issuer, &0, &2);
    }

    #[test]
    fn test_get_revocation_count_and_list_revoked_single_and_batch() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        assert_eq!(client.get_revocation_count(&issuer), 0);
        assert_eq!(client.list_revoked(&issuer, &0, &10), Vec::new(&env));

        let hash1 = BytesN::from_array(&env, &[10u8; 32]);
        let subject = Address::generate(&env);
        client.revoke(&issuer, &subject, &hash1);

        assert_eq!(client.get_revocation_count(&issuer), 1);
        let list1 = client.list_revoked(&issuer, &0, &10);
        assert_eq!(list1.len(), 1);
        assert_eq!(list1.get(0).unwrap(), hash1);

        let mut batch = Vec::new(&env);
        let hash2 = BytesN::from_array(&env, &[20u8; 32]);
        let hash3 = BytesN::from_array(&env, &[30u8; 32]);
        let hash4 = BytesN::from_array(&env, &[40u8; 32]);
        batch.push_back(hash2.clone());
        batch.push_back(hash3.clone());
        batch.push_back(hash4.clone());

        client.batch_revoke(&issuer, &batch);

        assert_eq!(client.get_revocation_count(&issuer), 4);

        let page1 = client.list_revoked(&issuer, &0, &2);
        assert_eq!(page1.len(), 2);
        assert_eq!(page1.get(0).unwrap(), hash1);
        assert_eq!(page1.get(1).unwrap(), hash2);

        let page2 = client.list_revoked(&issuer, &2, &2);
        assert_eq!(page2.len(), 2);
        assert_eq!(page2.get(0).unwrap(), hash3);
        assert_eq!(page2.get(1).unwrap(), hash4);

        let page3 = client.list_revoked(&issuer, &4, &2);
        assert_eq!(page3.len(), 0);

        let zero_limit = client.list_revoked(&issuer, &0, &0);
        assert_eq!(zero_limit.len(), 0);

        let all_revoked = client.list_revoked_for_issuer(&issuer, &0, &100);
        assert_eq!(all_revoked.len(), 4);
        assert_eq!(all_revoked.get(0).unwrap(), hash1);
        assert_eq!(all_revoked.get(1).unwrap(), hash2);
        assert_eq!(all_revoked.get(2).unwrap(), hash3);
        assert_eq!(all_revoked.get(3).unwrap(), hash4);
    }

    #[test]
    fn test_list_revoked_pagination_edge_cases() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);
        let issuer = Address::generate(&env);

        assert_eq!(client.list_revoked(&issuer, &0, &10), Vec::new(&env));

        let hash1 = BytesN::from_array(&env, &[10u8; 32]);
        let hash2 = BytesN::from_array(&env, &[20u8; 32]);
        let hash3 = BytesN::from_array(&env, &[30u8; 32]);
        let subject = Address::generate(&env);
        client.revoke(&issuer, &subject, &hash1);
        client.revoke(&issuer, &subject, &hash2);
        client.revoke(&issuer, &subject, &hash3);

        assert_eq!(client.list_revoked(&issuer, &3, &10), Vec::new(&env));
        assert_eq!(client.list_revoked(&issuer, &4, &10), Vec::new(&env));
        assert_eq!(client.list_revoked(&issuer, &0, &0), Vec::new(&env));

        let final_page = client.list_revoked(&issuer, &2, &10);
        assert_eq!(final_page.len(), 1);
        assert_eq!(final_page.get(0).unwrap(), hash3);
    }

    #[test]
    fn test_list_revoked_for_issuer() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let hash1 = BytesN::from_array(&env, &[1u8; 32]);
        let hash2 = BytesN::from_array(&env, &[2u8; 32]);
        let mut batch = Vec::new(&env);
        batch.push_back(hash2.clone());

        assert_eq!(client.list_revoked_for_issuer(&issuer, &0, &100).len(), 0);
        client.revoke(&issuer, &subject, &hash1);
        client.batch_revoke(&issuer, &batch);

        let revoked = client.list_revoked_for_issuer(&issuer, &0, &100);
        assert_eq!(revoked.len(), 2);
        assert_eq!(revoked.get(0).unwrap(), hash1);
        assert_eq!(revoked.get(1).unwrap(), hash2);
        assert_eq!(
            client.list_revoked_for_issuer(&issuer, &0, &1).get(0),
            Some(hash1)
        );
        assert_eq!(
            client.list_revoked_for_issuer(&issuer, &1, &1).get(0),
            Some(hash2)
        );
        assert_eq!(client.list_revoked_for_issuer(&issuer, &2, &1).len(), 0);
        assert_eq!(client.list_revoked_for_issuer(&issuer, &0, &0).len(), 0);
    }

    #[test]
    fn test_indexed_revocations_scale_and_paginate() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);
        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);

        env.as_contract(&contract_id, || {
            env.storage().persistent().set(
                &RevocationKey::IssuerRevokedCount(issuer.clone()),
                &2_500u32,
            );
        });

        assert_eq!(client.get_revocation_count(&issuer), 2_500);
        let mut next_hash_bytes = [0u8; 32];
        next_hash_bytes[..4].copy_from_slice(&2_500u32.to_be_bytes());
        let next_hash = BytesN::from_array(&env, &next_hash_bytes);
        client.revoke(&issuer, &subject, &next_hash);
        assert_eq!(client.get_revocation_count(&issuer), 2_501);
        let last_page = client.list_revoked_for_issuer(&issuer, &25, &100);
        assert_eq!(last_page.len(), 1);
        assert_eq!(last_page.get(0).unwrap(), next_hash);
        assert_eq!(client.list_revoked_for_issuer(&issuer, &26, &100).len(), 0);
        client.revoke(&issuer, &subject, &next_hash);
        assert_eq!(client.get_revocation_count(&issuer), 2_501);

        let legacy_list_exists = env.as_contract(&contract_id, || {
            env.storage()
                .persistent()
                .has(&RevocationKey::IssuerRevokedList(issuer.clone()))
        });
        assert!(!legacy_list_exists);
    }

    #[test]
    fn test_get_revocation_count_and_list_revoked_idempotent() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[50u8; 32]);

        let subject = Address::generate(&env);
        client.revoke(&issuer, &subject, &vc_hash);
        assert_eq!(client.get_revocation_count(&issuer), 1);

        client.revoke(&issuer, &subject, &vc_hash);
        assert_eq!(client.get_revocation_count(&issuer), 1);
        let mut duplicate_batch = Vec::new(&env);
        duplicate_batch.push_back(vc_hash.clone());
        duplicate_batch.push_back(vc_hash.clone());
        client.batch_revoke(&issuer, &duplicate_batch);
        assert_eq!(client.get_revocation_count(&issuer), 1);
        let list = client.list_revoked(&issuer, &0, &10);
        assert_eq!(list.len(), 1);
        assert_eq!(list.get(0).unwrap(), vc_hash);
    }

    #[test]
    #[should_panic(expected = "Error(Contract, #1)")]
    fn test_initialize_already_initialized() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let admin2 = Address::generate(&env);
        client.initialize(&admin2);
    }

    #[test]
    fn test_guard_absent_without_identity_oracle() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let vc_hash = BytesN::from_array(&env, &[0xAAu8; 32]);

        client.revoke(&issuer, &subject, &vc_hash);
        assert!(client.is_revoked(&vc_hash));

        let lock_present: bool = env.as_contract(&contract_id, || {
            env.storage()
                .temporary()
                .has(&RevocationKey::ReentrancyLock)
        });
        assert!(
            !lock_present,
            "reentrancy lock must be released after revoke"
        );
    }

    #[test]
    fn test_enter_guard_detects_locked_state() {
        let env = Env::default();
        let contract_id = env.register(RevocationRegistry, ());

        env.as_contract(&contract_id, || {
            env.storage()
                .temporary()
                .set(&RevocationKey::ReentrancyLock, &true);
        });

        let result = env.as_contract(&contract_id, || enter_guard(&env));
        assert_eq!(result, Err(RevocationRegistryError::ReentrancyDetected));
    }

    #[test]
    fn test_exit_guard_releases_lock() {
        let env = Env::default();
        let contract_id = env.register(RevocationRegistry, ());

        env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .set(&RevocationKey::ReentrancyLock, &true);
            exit_guard(&env);
            // After exit_guard the lock must be gone.
            assert!(!env
                .storage()
                .temporary()
                .has(&RevocationKey::ReentrancyLock));
            // And enter_guard must now succeed.
            assert!(enter_guard(&env).is_ok());
        });
    }

    #[test]
    fn test_sequential_revokes_succeed() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);

        for i in 0u8..4 {
            let vc_hash = BytesN::from_array(&env, &[i; 32]);
            assert!(client.try_revoke(&issuer, &subject, &vc_hash).is_ok());
            assert!(client.is_revoked(&vc_hash));
        }
    }

    #[contract]
    struct ReentrantMockOracle;

    #[contractimpl]
    impl ReentrantMockOracle {
        pub fn set_registry(env: Env, registry: Address) {
            env.storage()
                .instance()
                .set(&symbol_short!("reg"), &registry);
        }

        pub fn is_trusted_issuer(_env: Env, _issuer: Address) -> bool {
            true
        }

        pub fn mark_vc_revoked(env: Env, issuer: Address, subject: Address, vc_hash: BytesN<32>) {
            let registry: Address = env
                .storage()
                .instance()
                .get(&symbol_short!("reg"))
                .expect("registry must be configured");
            let client = RevocationRegistryClient::new(&env, &registry);
            let nested_entry = BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: vc_hash.clone(),
                reason: RevocationReason::Superseded as u32,
            };
            assert!(
                client
                    .try_batch_revoke_with_subjects(&issuer, &soroban_sdk::vec![&env, nested_entry])
                    .is_err(),
                "reentrant batch_revoke_with_subjects must be rejected"
            );
            assert!(
                client.try_revoke(&issuer, &subject, &vc_hash).is_err(),
                "reentrant revoke must be rejected"
            );
            assert!(
                client
                    .try_batch_revoke(&issuer, &soroban_sdk::vec![&env, vc_hash])
                    .is_err(),
                "reentrant batch_revoke must be rejected"
            );
        }
    }

    #[test]
    fn test_batch_revoke_with_subjects_records_reasons_and_events() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);

        let issuer = Address::generate(&env);
        let subject_a = Address::generate(&env);
        let subject_b = Address::generate(&env);
        let h1 = BytesN::from_array(&env, &[11u8; 32]);
        let h2 = BytesN::from_array(&env, &[12u8; 32]);
        let h3 = BytesN::from_array(&env, &[13u8; 32]);

        let entries = soroban_sdk::vec![
            &env,
            BatchRevocationEntry {
                subject: subject_a.clone(),
                vc_hash: h1.clone(),
                reason: RevocationReason::Unspecified as u32,
            },
            BatchRevocationEntry {
                subject: subject_a,
                vc_hash: h2.clone(),
                reason: RevocationReason::KeyCompromise as u32,
            },
            BatchRevocationEntry {
                subject: subject_b,
                vc_hash: h3.clone(),
                reason: RevocationReason::CessationOfOperation as u32,
            },
        ];

        env.events().all();
        client.batch_revoke_with_subjects(&issuer, &entries);
        let events = env.events().all();

        assert!(client.is_revoked(&h1));
        assert!(client.is_revoked(&h2));
        assert!(client.is_revoked(&h3));
        assert_eq!(client.get_revocation_record(&h1), Some(issuer.clone()));
        assert_eq!(client.get_revocation_record(&h2), Some(issuer.clone()));
        assert_eq!(client.get_revocation_record(&h3), Some(issuer.clone()));
        assert_eq!(client.get_revocation_reason(&h1), Some(0));
        assert_eq!(client.get_revocation_reason(&h2), Some(1));
        assert_eq!(client.get_revocation_reason(&h3), Some(4));
        assert_eq!(client.get_revocation_count(&issuer), 3);

        assert_eq!(events.len(), 4);
        let expected = [(h1, 0u32), (h2, 1u32), (h3, 4u32)];
        for (i, (expected_hash, expected_reason)) in expected.iter().enumerate() {
            let (_, topics, data) = events.get(i as u32).unwrap();
            let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            assert_eq!(topic, symbol_short!("Revoked"));
            let (ev_issuer, ev_hash, ev_reason): (Address, BytesN<32>, u32) =
                data.try_into_val(&env).unwrap();
            assert_eq!(ev_issuer, issuer);
            assert_eq!(ev_hash, *expected_hash);
            assert_eq!(ev_reason, *expected_reason);
        }

        let (_, topics, data) = events.get(3).unwrap();
        let topic: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_eq!(topic, symbol_short!("BatchRev"));
        let (ev_issuer, count): (Address, u32) = data.try_into_val(&env).unwrap();
        assert_eq!(ev_issuer, issuer);
        assert_eq!(count, 3);
    }

    #[test]
    fn test_batch_revoke_with_subjects_validation_errors() {
        let env = Env::default();
        env.mock_all_auths();
        let contract_id = env.register(RevocationRegistry, ());
        let client = RevocationRegistryClient::new(&env, &contract_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        let issuer = Address::generate(&env);
        let other_issuer = Address::generate(&env);
        let subject = Address::generate(&env);

        assert_eq!(
            client.try_batch_revoke_with_subjects(&issuer, &Vec::new(&env)),
            Err(Ok(RevocationRegistryError::EmptyBatch))
        );

        let h1 = BytesN::from_array(&env, &[21u8; 32]);
        let h2 = BytesN::from_array(&env, &[22u8; 32]);
        let invalid_reason_entries = soroban_sdk::vec![
            &env,
            BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: h1.clone(),
                reason: RevocationReason::AffiliationChanged as u32,
            },
            BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: h2.clone(),
                reason: 5,
            },
        ];
        assert_eq!(
            client.try_batch_revoke_with_subjects(&issuer, &invalid_reason_entries),
            Err(Ok(RevocationRegistryError::InvalidRevocationReason))
        );
        assert!(!client.is_revoked(&h1));
        assert!(!client.is_revoked(&h2));

        client.set_batch_limit(&admin, &1);
        let over_limit = soroban_sdk::vec![
            &env,
            BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: h1.clone(),
                reason: 0,
            },
            BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: h2.clone(),
                reason: 0,
            },
        ];
        assert_eq!(
            client.try_batch_revoke_with_subjects(&issuer, &over_limit),
            Err(Ok(RevocationRegistryError::BatchTooLarge))
        );
        client.set_batch_limit(&admin, &MAX_BATCH_SIZE);

        client.revoke(&other_issuer, &subject, &h2);
        let mismatch_entries = soroban_sdk::vec![
            &env,
            BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: h1.clone(),
                reason: 1,
            },
            BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: h2.clone(),
                reason: 1,
            },
        ];
        assert_eq!(
            client.try_batch_revoke_with_subjects(&issuer, &mismatch_entries),
            Err(Ok(RevocationRegistryError::IssuerMismatch))
        );
        assert!(!client.is_revoked(&h1));
        let lock_present = env.as_contract(&contract_id, || {
            env.storage()
                .temporary()
                .has(&RevocationKey::ReentrancyLock)
        });
        assert!(!lock_present);

        client.pause();
        assert_eq!(
            client.try_batch_revoke_with_subjects(
                &issuer,
                &soroban_sdk::vec![
                    &env,
                    BatchRevocationEntry {
                        subject,
                        vc_hash: h1,
                        reason: 0,
                    }
                ],
            ),
            Err(Ok(RevocationRegistryError::ContractPaused))
        );
    }

    #[test]
    fn test_batch_revoke_with_subjects_reentrancy_guard() {
        let env = Env::default();
        env.mock_all_auths();
        let registry_id = env.register(RevocationRegistry, ());
        let oracle_id = env.register(ReentrantMockOracle, ());
        let client = RevocationRegistryClient::new(&env, &registry_id);
        let oracle = ReentrantMockOracleClient::new(&env, &oracle_id);

        let admin = Address::generate(&env);
        client.initialize(&admin);
        oracle.set_registry(&registry_id);
        client.set_identity_oracle(&oracle_id);

        let issuer = Address::generate(&env);
        let subject = Address::generate(&env);
        let h1 = BytesN::from_array(&env, &[31u8; 32]);
        let h2 = BytesN::from_array(&env, &[32u8; 32]);

        let entries = soroban_sdk::vec![
            &env,
            BatchRevocationEntry {
                subject: subject.clone(),
                vc_hash: h1.clone(),
                reason: RevocationReason::KeyCompromise as u32,
            },
            BatchRevocationEntry {
                subject,
                vc_hash: h2.clone(),
                reason: RevocationReason::Superseded as u32,
            },
        ];

        client.batch_revoke_with_subjects(&issuer, &entries);
        assert!(client.is_revoked(&h1));
        assert!(client.is_revoked(&h2));

        let lock_present = env.as_contract(&registry_id, || {
            env.storage()
                .temporary()
                .has(&RevocationKey::ReentrancyLock)
        });
        assert!(
            !lock_present,
            "reentrancy lock must be released after batch"
        );

        let standalone_id = env.register(RevocationRegistry, ());
        let standalone_client = RevocationRegistryClient::new(&env, &standalone_id);
        let h3 = BytesN::from_array(&env, &[33u8; 32]);
        env.as_contract(&standalone_id, || {
            env.storage()
                .temporary()
                .set(&RevocationKey::ReentrancyLock, &true);
        });
        assert_eq!(
            standalone_client.try_batch_revoke_with_subjects(
                &issuer,
                &soroban_sdk::vec![
                    &env,
                    BatchRevocationEntry {
                        subject: Address::generate(&env),
                        vc_hash: h3,
                        reason: 0,
                    }
                ],
            ),
            Err(Ok(RevocationRegistryError::ReentrancyDetected))
        );
    }
}
