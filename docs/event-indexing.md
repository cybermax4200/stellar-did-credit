# Event Indexing Guide

This guide describes the on-chain events emitted by the `stellar-did-credit` contracts and how off-chain data feeders/indexers can subscribe to and process these events to maintain synchronized off-chain states.

## Event Catalog

Soroban events are structured as a topic vector and a data payload. By convention, the first topic is a symbol representing the event name.

### 0. Common Events

#### Initialized

The `identity-oracle`, `credit-oracle`, and `revocation-registry` contracts emit an `Initialized` event during their `initialize` function. The `governance` contract also emits one — see the Governance section below. In all cases the event is emitted exactly once per contract, immediately after the admin address and target wiring is stored.

- **Topic:** `[Symbol("Initialized")]`
- **Data:** `admin: Address` (governance uses `(admin: Address, credit_oracle: Address)` — see below)
- **Emitted When:** The contract is initialized with an administrator address.
- **feeder Action:** None (metadata tracking).

---

### 1. Identity Oracle Events

#### Initialized

- **Topic:** `[Symbol("Initialized")]`
- **Data:** `admin: Address`
- **Emitted When:** The contract is initialized with an admin address.
- **Note:** Emitted exactly once — the `AlreadyInitialized` error prevents re-initialization.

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
- **feeder Action:** Trigger sync for `subject` (fetch new VC count, submit `set_vc_count`).

#### VCRev

- **Topic:** `[Symbol("VCRev")]`
- **Data:** `(issuer: Address, subject: Address, vc_hash: BytesN<32>)`
- **Emitted When:** A locally anchored credential transitions to revoked via the issuer or an authorized delegate. Repeated revocations do not emit this event. Identity deactivation and revocation-registry events are reported separately.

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

#### Initialized

- **Topic:** `[Symbol("Initialized")]`
- **Data:** `admin: Address`
- **Emitted When:** The contract is initialized with an admin address.
- **Note:** Emitted exactly once — the `AlreadyInitialized` error prevents re-initialization.

#### Revoked

- **Topic:** `[Symbol("Revoked")]`
- **Data:** `(issuer: Address, vc_hash: BytesN<32>)`
- **Emitted When:** An issuer revokes a single VC hash, or for each individual VC hash revoked during `batch_revoke`.
- **Note:** The payload carries no `subject` — the registry stores revocations keyed only by `vc_hash`. The subject forwarded to `revoke` is recorded through the identity-oracle's `mark_vc_revoked`; indexers can resolve per-subject revocations with `IdentityOracle::list_revoked_for_subject(subject)`.
- **feeder Action:** Map the `vc_hash` to the subject, decrement their VC count, and submit `set_vc_count` to the credit oracle.

#### BatchRev

- **Topic:** `[Symbol("BatchRev")]`
- **Data:** `(issuer: Address, count: u32)`
- **Emitted When:** An issuer revokes a batch of VC hashes via `batch_revoke`. Emitted once at the completion of `batch_revoke` after all per-VC `Revoked` events for the batch have been emitted.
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
* **Data:** `identity_oracle_id: Address`
* **Emitted When:** The admin sets or updates the identity-oracle contract ID on the credit oracle via `set_identity_oracle`.
* **Feeder Action:** None (configuration tracking). Update local cache of the identity-oracle address.

#### Score

- **Topic:** `[Symbol("Score")]`
- **Data:** `(subject: Address, score: u32)`
- **Emitted When:** A subject's credit score is recomputed and updated.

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

#### CdSet

- **Topic:** `[Symbol("CdSet")]`
- **Data:** `(ledgers: u32, admin: Address)`
- **Emitted When:** The compute cooldown ledgers value is updated by the admin.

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
- **feeder Action:** Re-fetch and correct the flagged input, then resubmit it (`update_tx_stats`, `record_repayment`, or `set_vc_count`) so the score is recomputed from clean data.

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

#### Initialized

- **Topic:** `[Symbol("Initialized")]`
- **Data:** `(admin: Address, credit_oracle: Address)`
- **Emitted When:** The governance contract is initialized with an admin address and the credit-oracle it will govern. The admin address must be passed in by the caller (matches the `initialize` parameter); `credit_oracle` is also passed in at init time and must match the address stored under `DataKey::CreditOracle`.
- **Note:** The data format differs from the other contracts because governance's `initialize` signature includes the credit-oracle target. The identity-oracle address is not currently stored by governance (a specific follow-up to issue #39 would make this consistent — for now governance is the only contract that emits more than just the admin on init). Emitted exactly once — the `AlreadyInitialized` error prevents re-initialization.

#### ProposalCreated

- **Topic:** `[Symbol("PropCreat"), proposal_id: u64]`
- **Data:** `(proposer: Address, expiry_ledger: u32, metadata_cid: String)`
- **Emitted When:** A new governance proposal is created.

#### ProposalExecuted

- **Topic:** `[Symbol("PropExec"), proposal_id: u64]`
- **Data:** `(votes_for: i128, votes_against: i128)`
- **Emitted When:** An expired governance proposal is executed.

#### ProposalCancelled
* **Topic:** `[Symbol("PropCanc"), proposal_id: u64]`
* **Data:** `canceller: Address`
* **Emitted When:** A governance proposal is cancelled.

#### ProposalVetoed

- **Topic:** `[Symbol("ProposalVetoed"), proposal_id: u64]`
- **Data:** `(guardian: Address, reason: String)`
- **Emitted When:** The designated emergency guardian calls `emergency_veto` to cancel a proposal before execution. The proposal becomes unexecutable immediately, even if it passed voting and is inside the execution-delay timelock.
- **Indexer Action:** Treat the proposal as permanently cancelled. The reason is also readable via `get_veto_reason(proposal_id)`.

#### WeightsApplied

- **Topic:** `[Symbol("WtApplied")]`
- **Data:** `ledger_sequence: u32`
- **Emitted When:** The credit-oracle's pending weights have reached their effective ledger and are successfully applied.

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
3. Call `get_active_vc_count(subject)` on `identity-oracle` via read-only RPC simulation to get the latest count.
4. Call `set_vc_count(feeder, subject, count)` on `credit-oracle`.

### Scenario B: VC Revoked

1. Subscribe to `Revoked` events on `revocation-registry`.
2. Extract the `vc_hash`.
3. Resolve the `subject` address associated with that `vc_hash` (e.g. from local indexing database).
4. Call `get_active_vc_count(subject)` on `identity-oracle` via read-only RPC simulation to get the decremented count.
5. Call `set_vc_count(feeder, subject, count)` on `credit-oracle`.

### Scenario C: Dispute Resolved

1. Subscribe to `DsptFild`, `DsptRslv`, `DsptRjct`, and `DsptExpr` on `credit-oracle` with `sdk.subscribeToDisputeEvents(subject, callback)`.
2. On a `DsptRslv` event, re-fetch the input named by `inputKey` (`tx_stats`, `repayment`, or `vc_count`) from its source of truth.
3. Resubmit the corrected value with `update_tx_stats`, `record_repayment`, or `set_vc_count`.
4. `DsptFild` is informational (an admin still has to rule); `DsptRjct` means the existing input was confirmed correct, so no resubmission is needed; `DsptExpr` means the review window elapsed without a decision, so the input is unchanged and the dispute lock is cleared.
