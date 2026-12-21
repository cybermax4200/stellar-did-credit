# Event Indexing Guide

This guide describes the on-chain events emitted by the `stellar-did-credit` contracts and how off-chain data feeders/indexers can subscribe to and process these events to maintain synchronized off-chain states.

## Event Catalog

Soroban events are structured as a topic vector and a data payload. By convention, the first topic is a symbol representing the event name.

### 0. Common Events

#### Initialized

The `identity-oracle`, `credit-oracle`, and `revocation-registry` contracts emit an `Initialized` event during their `initialize` function with the admin address. The `governance` contract emits `Initialized` with both its admin and the credit-oracle it governs. Each event is emitted exactly once per contract; the `AlreadyInitialized` error prevents re-initialization.

- **Topic:** `[Symbol("Initialized")]`
- **Data:** `admin: Address` for `identity-oracle`, `credit-oracle`, and `revocation-registry`; `(admin: Address, credit_oracle: Address)` for `governance`
- **Emitted When:** The contract is initialized with an administrator address.
- **Verifier note:** `score-range-verifier` emits `Init` rather than `Initialized`; see [Score Range Verifier Events](#5-score-range-verifier-events).
- **feeder Action:** None (metadata tracking).

---

### 1. Identity Oracle Events

#### DIDAnch

- **Topic:** `[Symbol("DIDAnch")]`
- **Data:** `(subject: Address, did_doc_cid: String)`
- **Emitted When:** A subject anchors or updates their DID document CID.
- **feeder Action:** None (metadata tracking).

#### DIDDeact

- **Topic:** `[Symbol("DIDDeact")]`
- **Data:** `(subject: Address, reason: String)`; `reason` is limited to 256 bytes and defaults to `"unspecified"` when the legacy `deactivate_did` entry point is used.
- **Emitted When:** A subject deactivates their DID, removing the DID document CID and revoking their active VCs.

#### IdDeact

- **Topic:** `[Symbol("IdDeact")]`
- **Data:** `(subject: Address, revoked_count: u32, reason: String)`; `reason` is limited to 256 bytes and defaults to `"unspecified"` when the legacy `deactivate_identity` entry point is used.
- **Emitted When:** A subject deactivates their identity while retaining the DID document CID and revoking their active VCs.

**Decoder update:** The payloads for both deactivation events have changed to include `reason`. Indexers must update their event decoders before consuming events emitted by the updated contract.

#### VCAnch

- **Topic:** `[Symbol("VCAnch")]`
- **Data:** `(issuer: Address, subject: Address, vc_hash: BytesN<32>)`
- **Emitted When:** A trusted issuer anchors a new Verifiable Credential for a subject.
- **feeder Action:** Trigger a sync for `subject`. Once `credit-oracle` has `IdentityOracleId` configured, it reads the live VC count from `identity-oracle` during `compute_score`; do not call the deprecated `set_vc_count`. Only legacy deployments without an identity-oracle link use that fallback.

#### VCRev

- **Topic:** `[Symbol("VCRev")]`
- **Data:** `(issuer: Address, subject: Address, vc_hash: BytesN<32>)`
- **Emitted When:** A locally anchored credential transitions to revoked via the issuer or an authorized delegate. Repeated revocations do not emit this event. Identity deactivation and revocation-registry events are reported separately.
- **feeder Action:** Refresh the subject's active VC state and recompute or queue score computation according to feeder policy.

#### RevocationRegistryUpdated

- **Topic:** `[Symbol("RegSet")]`
- **Data:** `(previous_registry: Option<Address>, new_registry: Address)`
- **Emitted When:** The admin updates the revocation registry contract ID on the identity oracle.
- **feeder Action:** None (configuration tracking). Update local cache of the revocation registry address.

#### AdProp / AdAccept

- **Topic:** `[Symbol("AdProp")]` or `[Symbol("AdAccept")]`
- **Data:** `(previous_admin: Address, new_admin: Address)`
- **Emitted When:** The current admin proposes a transfer (`AdProp`), or the proposed admin accepts it (`AdAccept`). A replacement proposal emits another `AdProp`.

#### Upgrade

- **Topic:** `[Symbol("Upgrade")]`
- **Data:** `new_wasm_hash: BytesN<32>`
- **Emitted When:** The admin successfully schedules a contract WASM upgrade.

#### IssReg / IssDeReg

- **Topic:** `[Symbol("IssReg")]` or `[Symbol("IssDeReg")]`
- **Data:** `issuer: Address`
- **Emitted When:** An issuer is registered or deregistered by the admin.

---

### 2. Revocation Registry Events

#### Revoked

- **Topic:** `[Symbol("Revoked")]`
- **Data:** `(issuer: Address, vc_hash: BytesN<32>, reason: u32)`
- **Emitted When:** An issuer revokes a single VC hash via `revoke` or `revoke_with_reason`, or for each individual VC hash revoked during `batch_revoke` or `batch_revoke_with_subjects`.
- **Reason codes:** `0` Unspecified, `1` KeyCompromise, `2` AffiliationChanged, `3` Superseded, `4` CessationOfOperation. `revoke` and `batch_revoke` record `0`; `revoke_with_reason` and `batch_revoke_with_subjects` record the supplied code and reject values above `4`.
- **Note:** The payload carries no `subject` — the registry stores revocations keyed only by `vc_hash`. For `revoke`/`revoke_with_reason` and `batch_revoke_with_subjects`, the subject is forwarded to `identity-oracle.mark_vc_revoked` when the identity oracle is linked. Indexers can resolve per-subject revocations with `IdentityOracle::list_revoked_for_subject(subject)`.
- **feeder Action:** Record the revocation and reason. When `credit-oracle` has `IdentityOracleId` configured, do not call the deprecated `set_vc_count`: `compute_score` reads the live VC count from `identity-oracle`, which already received the revocation. For legacy deployments without an identity-oracle link, map `vc_hash` to `subject` and use `set_vc_count` only as a fallback.

#### BatchRev

- **Topic:** `[Symbol("BatchRev")]`
- **Data:** `(issuer: Address, count: u32)`
- **Emitted When:** An issuer revokes a batch of VC hashes via `batch_revoke` or `batch_revoke_with_subjects`. Emitted once at the completion of the batch after all per-VC `Revoked` events for the batch have been emitted. `batch_revoke` emits each `Revoked` with reason `0`; `batch_revoke_with_subjects` emits each entry's supplied reason.
- **feeder Action:** Optional aggregate tracking or metric collection. Indexers synchronizing credential status rely on the preceding per-VC `Revoked` events emitted for each item in the batch.

---

#### IdentityOracleUpdated

- **Topic:** `[Symbol("IdOSet")]`
- **Data:** `identity_oracle_id: Address`
- **Emitted When:** The admin configures the identity-oracle contract ID on the revocation registry.
- **feeder Action:** None (configuration tracking). Update local cache of the identity-oracle address.

#### BatchLim

- **Topic:** `[Symbol("BatchLim")]`
- **Data:** `(admin: Address, limit: u32)`
- **Emitted When:** The admin successfully sets the batch revocation limit.

#### AdProp / AdAccept

- **Topic:** `[Symbol("AdProp")]` or `[Symbol("AdAccept")]`
- **Data:** `(previous_admin: Address, new_admin: Address)`
- **Emitted When:** The current admin proposes a transfer, or the proposed admin accepts it. A replacement proposal emits another `AdProp`.

#### Upgrade

- **Topic:** `[Symbol("Upgrade")]`
- **Data:** `new_wasm_hash: BytesN<32>`
- **Emitted When:** The admin successfully schedules a contract WASM upgrade.

### 3. Credit Oracle Events

#### IdentityOracleUpdated

- **Topic:** `[Symbol("IdentityOracleUpdated")]`
- **Data:** `identity_oracle_id: Address`
- **Emitted When:** The admin sets or updates the identity-oracle contract ID on the credit oracle via `set_identity_oracle`.
- **feeder Action:** None (configuration tracking). Update local cache of the identity-oracle address.

#### Score

- **Topic:** `[Symbol("Score")]`
- **Data:** `(subject: Address, score: u32)`
- **Emitted When:** A subject's credit score is recomputed and updated.
- **feeder Action:** None required; downstream consumers can refresh cached scores or lending decisions from this event.

#### RepaymentRecorded

- **Topic:** `[Symbol("RepaymentRecorded"), subject: Address, lender: Address]`
- **Data:** `(amount: i128, on_time: bool)`
- **Emitted When:** A trusted lender records a repayment for a subject via `record_repayment`, or once per entry when recording a batch via `batch_record_repayments`. Both entrypoints emit the identical topic/payload schema, so indexers need only one parser.
- **feeder Action:** Update the off-chain repayment history for `subject` using `amount` and `on_time`, then recompute or refresh the repayment-rate input before the next score computation.
- **Note:** Earlier versions of `batch_record_repayments` emitted a legacy `Repay` event (topic `[Symbol("Repay")]`, data `(lender, subject, amount, on_time)`); that event is no longer emitted.

#### TxStatsUpdated

- **Topic:** `[Symbol("TxStatsUpdated"), subject: Address, feeder: Address]`
- **Data:** `(volume_30d: i128, tx_count_30d: u32, avg_counterparties: u32)`
- **Emitted When:** A trusted feeder pushes 30-day transaction statistics for a subject via `update_tx_stats`, or once per entry when pushing a batch via `batch_update_tx_stats`. Both entrypoints emit the identical topic/payload schema.
- **feeder Action:** None required (the event is the write acknowledgement). Indexers and dashboards can cache the new `volume_30d`, `tx_count_30d`, and `avg_counterparties` values directly from the payload.

#### DisputeBondSet

- **Topic:** `[Symbol("DisputeBondSet")]`
- **Data:** `amount: i128`
- **Emitted When:** The admin sets the dispute bond amount via `set_dispute_bond`. `0` means dispute bonds are disabled.
- **feeder Action:** None (configuration tracking). Update the cached bond amount subjects must escrow to file a dispute.

#### DisputeBondTokenSet

- **Topic:** `[Symbol("DisputeBondTokenSet")]`
- **Data:** `token: Address`
- **Emitted When:** The admin configures the SEP-41 token contract used to collect dispute bonds via `set_dispute_bond_token`.
- **feeder Action:** None (configuration tracking). Update the cached bond token address.

#### Upgrade

- **Topic:** `[Symbol("Upgrade")]`
- **Data:** `new_wasm_hash: BytesN<32>`
- **Emitted When:** The admin successfully upgrades the credit-oracle contract WASM via `upgrade` (same schema as the identity-oracle and revocation-registry `Upgrade` events).
- **feeder Action:** None (lifecycle tracking). Re-check the event catalog for the new contract version before consuming further events.

#### FdrReg / FdrDeReg

- **Topic:** `[Symbol("FdrReg")]` / `[Symbol("FdrDeReg")]`
- **Data:** `feeder: Address`
- **Emitted When:** A feeder is registered or deregistered.

#### LndReg / LndDeReg

- **Topic:** `[Symbol("LndReg")]` / `[Symbol("LndDeReg")]`
- **Data:** `lender: Address`
- **Emitted When:** A lender is registered or deregistered.

#### WtProp

- **Topic:** `[Symbol("WtProp")]`
- **Data:** `(vc_weight: u32, tx_weight: u32, repayment_weight: u32, effective_ledger: u32)`
- **Emitted When:** New scoring weights are proposed.

#### WtApply

- **Topic:** `[Symbol("WtApply")]`
- **Data:** `(vc_weight: u32, tx_weight: u32, repayment_weight: u32)`
- **Emitted When:** Pending or direct weights are applied.

#### VcCntDep

- **Topic:** `[Symbol("VcCntDep")]`
- **Data:** `(subject: Address, count: u32)`
- **Emitted When:** The deprecated `set_vc_count` entry point is called while `IdentityOracleId` is configured on the credit oracle.
- **feeder Action:** Stop calling `set_vc_count`. The cached count is ignored for score computation when an identity oracle is configured; `compute_score` reads `get_active_vc_count` from `identity-oracle` directly. Use `set_vc_count` only for legacy deployments without an identity-oracle link.

#### CooldownUpdated

- **Topic:** `[Symbol("CooldownUpdated")]`
- **Data:** `ledgers: u32`
- **Emitted When:** The compute cooldown ledgers value is updated by the admin.

#### VcWtSet

- **Topic:** `[Symbol("VcWtSet")]`
- **Data:** `(type_name: Symbol, weight: u32)`
- **Emitted When:** The admin sets the score weight for a VC credential type.

#### RecDecay

- **Topic:** `[Symbol("RecDecay")]`
- **Data:** `(enabled: bool, decay_bps_per_day: u32, min_recency_bps: u32, decay_floor_score: u32)`
- **Emitted When:** The admin updates the recency-decay configuration used by score computation and the circuit witness.

#### DisputeTimeoutUpdated

- **Topic:** `[Symbol("DisputeTimeoutUpdated")]`
- **Data:** `ledgers: u32`
- **Emitted When:** The admin updates the dispute review timeout in ledgers.

#### AdmProp / AdmAccept

- **Topic:** `[Symbol("AdmProp")]` or `[Symbol("AdmAccept")]`
- **Data:** `new_admin: Address`
- **Emitted When:** The current credit-oracle admin proposes a transfer (`AdmProp`) or the proposed admin accepts it (`AdmAccept`).

#### DsptFild

- **Topic:** `[Symbol("DsptFild")]`
- **Data:** `(subject: Address, input_key: Symbol)`
- **Emitted When:** A subject flags one of their score inputs as possibly incorrect via `flag_score_input`. `input_key` is one of `tx_stats`, `repayment`, or `vc_count`, and the stored `DisputeRecord` starts as `Pending`.
- **feeder Action:** Review the flagged input. Only one pending dispute per `(subject, input_key)` is allowed, so a second `flag_score_input` for the same key fails with `DisputeAlreadyPending`.
- **Bond:** If a dispute bond is configured (`set_dispute_bond`), the bond amount is escrowed from the subject when the event is emitted. It is refunded on `DsptRslv` (accepted) and forfeited to the contract on `DsptRjct` (rejected).

#### DsptRslv

- **Topic:** `[Symbol("DsptRslv")]`
- **Data:** `(subject: Address, input_key: Symbol)`
- **Emitted When:** The admin accepts the dispute with `resolve_dispute(subject, input_key, true)`, moving the record to `Resolved`.
- **feeder Action:** Re-fetch and correct the flagged input, then resubmit it so the score is recomputed from clean data. For `tx_stats`, call `update_tx_stats`; for `repayment`, call `record_repayment`. For `vc_count`, do not call the deprecated `set_vc_count` when `IdentityOracleId` is configured — `compute_score` reads the live count from `identity-oracle`. Only legacy deployments without an identity-oracle link use the deprecated fallback (which emits `VcCntDep`).

#### DsptRjct

- **Topic:** `[Symbol("DsptRjct")]`
- **Data:** `(subject: Address, input_key: Symbol)`
- **Emitted When:** The admin rejects the dispute with `resolve_dispute(subject, input_key, false)`, moving the record to `Rejected`. The flagged input stands, so no re-fetch is needed.
- **feeder Action:** None. The subject may file a new dispute for the same key afterwards.

#### DsptExpr

- **Topic:** `[Symbol("DsptExpr")]`
- **Data:** `(subject: Address, input_key: Symbol)`
- **Emitted When:** Anyone calls `expire_dispute(subject, input_key)` after the dispute has been `Pending` for `dispute_timeout_ledgers`, moving the record to `Expired` and refunding any escrowed bond. This is a liveness fallback, not a ruling: the flagged input is unchanged.
- **feeder Action:** None (no re-fetch). The subject may file a new dispute for the same key afterwards.

`get_dispute(subject, input_key)` and `list_disputes(subject)` return the stored `DisputeRecord` (`subject`, `input_key`, `reason`, `created_at_ledger`, `status`) for consumers that prefer a storage read over indexing.

---

### 4. Governance Events

The governance initialization event is documented once under [Common Events](#0-common-events). The remaining governance events are:

#### PropCreat

- **Topic:** `[Symbol("PropCreat"), proposal_id: u64]`
- **Data:** `(proposer: Address, expiry_ledger: u32, metadata_cid: String)`
- **Emitted When:** A new governance proposal is created.

#### Voted

- **Topic:** `[Symbol("Voted"), proposal_id: u64]`
- **Data:** `(voter: Address, vote_for: bool, vote_weight: i128)`
- **Emitted When:** A registered voter casts a vote on an open proposal.

#### PropExec

- **Topic:** `[Symbol("PropExec"), proposal_id: u64]`
- **Data:** `(votes_for: i128, votes_against: i128)`
- **Emitted When:** An expired governance proposal is executed.

#### VCln

- **Topic:** `[Symbol("VCln"), proposal_id: u64]`
- **Data:** `voter_count: u32`
- **Emitted When:** A finished proposal's per-voter tracking entries are cleaned up.

#### WtApplied

- **Topic:** `[Symbol("WtApplied")]`
- **Data:** `ledger_sequence: u32`
- **Emitted When:** Governance successfully calls the credit-oracle's `apply_weights` after the timelock expires. The credit-oracle also emits its own `WtApply` event with the applied weights.

#### OracleAdminAccepted

- **Topic:** `[Symbol("OracleAdminAccepted")]`
- **Data:** `(admin: Address, credit_oracle: Address)`
- **Emitted When:** Governance accepts the credit-oracle admin role through `accept_oracle_admin`.

#### VoterReg / VoterUpd / VoterDer

- **Topic:** `[Symbol("VoterReg"), voter: Address]`, `[Symbol("VoterUpd"), voter: Address]`, or `[Symbol("VoterDer"), voter: Address]`
- **Data:** `weight: i128` for `VoterReg`/`VoterUpd`; `()` for `VoterDer`
- **Emitted When:** The governance admin registers a voter, updates a voter's weight (including setting it to zero), or deregisters a voter.

#### PropCanc

- **Topic:** `[Symbol("PropCanc"), proposal_id: u64]`
- **Data:** `canceller: Address`
- **Emitted When:** The proposer or governance admin cancels a proposal.

#### ProposalVetoed

- **Topic:** `[Symbol("ProposalVetoed"), proposal_id: u64]`
- **Data:** `(guardian: Address, reason: String)`
- **Emitted When:** The designated emergency guardian calls `emergency_veto` to cancel a proposal before execution. The proposal becomes unexecutable immediately, even if it passed voting and is inside the execution-delay timelock.
- **Indexer Action:** Treat the proposal as permanently cancelled. The reason is also readable via `get_veto_reason(proposal_id)`.

#### QuorumSet / QuorumPercentSet / QuorumBpsSet / GuardianSet

- **Topic:** `[Symbol("QuorumSet")]`, `[Symbol("QuorumPercentSet")]`, `[Symbol("QuorumBpsSet")]`, or `[Symbol("GuardianSet")]`
- **Data:** `(admin: Address, value)` where `value` is the new quorum, percentage, basis points, or guardian address
- **Emitted When:** The governance admin updates quorum configuration or designates the emergency guardian.

#### MinVotingPeriodUpdated / MinExecutionDelayUpdated / MinProposerWeightUpdated

- **Topic:** `[Symbol("MinVotingPeriodUpdated")]`, `[Symbol("MinExecutionDelayUpdated")]`, or `[Symbol("MinProposerWeightUpdated")]`
- **Data:** The new minimum value (`u32` for voting period and execution delay; `i128` for proposer weight)
- **Emitted When:** The governance admin updates a proposal-creation guard. Existing proposals are unaffected.

#### AdProp / AdAccept

- **Topic:** `[Symbol("AdProp")]` or `[Symbol("AdAccept")]`
- **Data:** `(previous_admin: Address, new_admin: Address)`
- **Emitted When:** The governance admin proposes an admin transfer or the proposed admin accepts it.

#### Upgrade

- **Topic:** `[Symbol("Upgrade")]`
- **Data:** `new_wasm_hash: BytesN<32>`
- **Emitted When:** The governance admin upgrades the governance contract WASM.

#### Paused / Unpaused

- **Topic:** `[Symbol("Paused")]` or `[Symbol("Unpaused")]`
- **Data:** `()`
- **Emitted When:** The governance admin pauses or resumes proposal creation, voting, and execution.

---

### 5. Score Range Verifier Events

#### Init

- **Topic:** `[Symbol("Init")]`
- **Data:** `(admin: Address, vk_hash: BytesN<32>, circuit_version: u32)`
- **Emitted When:** `initialize` stores the verifier admin, verification-key hash, and circuit version. Emitted exactly once; re-initialization fails with `AlreadyInitialized`.
- **Note:** The verifier emits `Init`, not `Initialized`. Verification methods do not emit events; `verify_and_consume` and `verify_tier_and_consume` update replay-protection storage without emitting an event.
- **Indexer Action:** Record the verifier's configured `vk_hash` and `circuit_version` and alert if they differ from the published trusted-setup output or expected deployment version.

---

## Subscribing to Events with the SDK

The TypeScript SDK provides polling helpers for the events most useful to
off-chain lenders, feeders, and analytics services. Each helper polls
Soroban RPC's `getEvents` method and returns an unsubscribe function. Configure
the polling interval with `pollIntervalMs`; no WebSocket connection is
required.

```typescript
import StellarDIDCreditSDK from "@stellar-did-credit/sdk";

const sdkConfig = {
  identityOracleId: "C...", // Identity Oracle contract ID
  creditOracleId: "C...", // Credit Oracle contract ID
  revocationRegistryId: "C...", // Revocation Registry contract ID
  networkPassphrase: "Test SDF Network ; September 2015",
  rpcUrl: "https://soroban-testnet.stellar.org",
  simAccount: "G...", // Account used for read-only simulations
  pollIntervalMs: 5_000,
};
const sdk = new StellarDIDCreditSDK(sdkConfig);

const stopAnchored = sdk.onVCAnchored(
  sdkConfig.identityOracleId,
  (issuer, subject, vcHash) => {
    console.log("VC anchored", { issuer, subject, vcHash });
    // Trigger your feeder sync logic here.
  },
);

const stopScored = sdk.onScoreComputed(
  sdkConfig.creditOracleId,
  (subject, score) => {
    console.log("Score computed", { subject, score });
  },
);

const stopRevoked = sdk.onVCRevoked(
  sdkConfig.revocationRegistryId,
  (issuer, vcHash) => {
    console.log("VC revoked", { issuer, vcHash });
  },
);

// All three dispute topics for one subject share a single poll per interval.
const stopDisputes = sdk.subscribeToDisputeEvents(
  "G...", // Subject address whose disputes to watch
  (event) => {
    console.log("Dispute", event);
    // event: { eventType, subject, inputKey, status }
  },
);

// Call the returned functions during shutdown.
void stopAnchored;
void stopScored;
void stopRevoked;
void stopDisputes;
```

The first poll begins at the latest ledger available from the RPC server.
After each successful response, the SDK advances the subscription cursor to the
next ledger after the latest ledger seen, so events are not delivered again by
later polls.

---

## Feeder Event-Driven Sync Algorithm

To maintain a real-time credit score, the off-chain feeder performs the following event-driven loops:

### Scenario A: VC Anchored

1. Subscribe to `VCAnch` events on `identity-oracle`.
2. Extract the `subject` address from the event payload.
3. When `credit-oracle` has `IdentityOracleId` configured, `compute_score` reads the live VC count from `identity-oracle` through `get_active_vc_count`; the feeder does not need to write a cached count. Trigger or queue score computation according to feeder policy.
4. Only on legacy deployments without an identity-oracle link, fetch `get_active_vc_count(subject)` via read-only RPC simulation and call the deprecated `set_vc_count(feeder, subject, count)`. That call emits `VcCntDep` when an identity oracle is configured and should not be used once the link exists.

### Scenario B: VC Revoked

1. Subscribe to `Revoked` events on `revocation-registry`.
2. Extract `(issuer, vc_hash, reason)` from the event payload. The event does not carry a subject address.
3. Resolve the `subject` address associated with that `vc_hash` from the local indexing database. For `revoke`/`revoke_with_reason` and `batch_revoke_with_subjects`, the linked `identity-oracle` has already received `mark_vc_revoked`.
4. When `IdentityOracleId` is configured on `credit-oracle`, do not call `set_vc_count`; the next `compute_score` reads the decremented live count from `identity-oracle`. Trigger or queue score computation according to feeder policy.
5. Only on legacy deployments without an identity-oracle link, fetch the active count via read-only RPC simulation and call the deprecated `set_vc_count(feeder, subject, count)` fallback.

### Scenario C: Dispute Resolved

1. Subscribe to `DsptFild`, `DsptRslv`, `DsptRjct`, and `DsptExpr` on `credit-oracle` with `sdk.subscribeToDisputeEvents(subject, callback)`.
2. On a `DsptRslv` event, re-fetch the input named by `inputKey` (`tx_stats`, `repayment`, or `vc_count`) from its source of truth.
3. Resubmit corrected `tx_stats` with `update_tx_stats` or corrected repayment data with `record_repayment`. For `vc_count`, do not call the deprecated `set_vc_count` when `IdentityOracleId` is configured: `compute_score` reads the live count from `identity-oracle`. Only legacy deployments without that link use the deprecated fallback, which emits `VcCntDep`.
4. `DsptFild` is informational (an admin still has to rule); `DsptRjct` means the existing input was confirmed correct, so no resubmission is needed; `DsptExpr` means the review window elapsed without a decision, so the input is unchanged and the dispute lock is cleared.
