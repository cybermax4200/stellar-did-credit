# Architecture Overview

stellar-did-credit is a five-contract protocol on Stellar/Soroban that lets any wallet address build a verifiable, portable credit identity. The five contracts are `identity-oracle`, `credit-oracle`, `revocation-registry`, `governance`, and `score-range-verifier`. Off-chain TypeScript packages wrap the contracts for application developers: the SDK, feeder, CLI, WASM prover, and an issuer example. The contracts are independently deployed and communicate only through explicit cross-contract calls or off-chain coordination via the feeder role.

The repository also contains the `zk/circuit` arkworks Groth16 circuit, the `packages/zk-wasm` browser/Node prover, the `packages/sdk` TypeScript client, the `packages/feeder` indexer, the `packages/cli` operator tool, and the `packages/issuer-example` integration sample.

---

## System diagram

```mermaid
graph TD
    CON_APP[Application / Lender UI]
    CON_SDK[TypeScript SDK]
    CON_CLI[stellar-did CLI]
    PKG_FEEDER[Feeder package]
    PKG_ZKWASM[zk-wasm Prover]
    ZK_CIRCUIT[zk/circuit]

    SC_ID[identity-oracle]
    SC_CR[credit-oracle]
    SC_RV[revocation-registry]
    SC_GOV[governance]
    SC_VER[score-range-verifier]

    OFF_FEEDER[Trusted Feeder\noff-chain indexer]
    OFF_ISSUER[Credential Issuer]
    OFF_SUBJECT[Subject / Wallet]
    OFF_LENDER[Lender / Consumer]

    OFF_SUBJECT -->|anchor_did| SC_ID
    OFF_ISSUER  -->|anchor_vc| SC_ID
    OFF_ISSUER  -->|revoke / batch_revoke| SC_RV
    SC_RV       -->|mark_vc_revoked| SC_ID
    SC_ID       -->|is_revoked| SC_RV

    OFF_FEEDER  -->|update_tx_stats| SC_CR
    OFF_FEEDER  -.->|set_vc_count (deprecated)| SC_CR
    OFF_LENDER  -->|record_repayment| SC_CR
    CON_APP     -->|compute_score / get_score| SC_CR
    SC_CR       -->|get_active_vc_count / verify_vc| SC_ID

    SC_GOV      -->|propose_weights / apply_weights| SC_CR
    OFF_LENDER  -->|verify_score_range / verify_score_tier| SC_VER

    CON_APP     --> CON_SDK
    CON_CLI     --> CON_SDK
    CON_SDK     -->|contract calls| SC_ID
    CON_SDK     -->|contract calls| SC_CR
    CON_SDK     -->|contract calls| SC_RV
    CON_SDK     -->|governance calls| SC_GOV
    CON_SDK     -->|verifyScoreProof| SC_VER
    CON_SDK     -->|proof generation| PKG_ZKWASM
    PKG_ZKWASM  -->|circuit artifacts| ZK_CIRCUIT
    PKG_FEEDER  -->|event sync and updates| SC_CR
    PKG_FEEDER  -->|event sync| SC_ID
    PKG_FEEDER  -->|event sync| SC_RV
```

The `score-range-verifier` verifies proofs against embedded verification keys and the supplied public inputs; it does not make a cross-contract call to `credit-oracle` at verification time. The `credit_oracle_id` public input binds the proof to the oracle deployment.

---

## Contracts

### identity-oracle

Stores decentralised identifiers (DIDs) and verifiable credential (VC) anchors for subjects. It is the source of truth for whether a wallet address has been verified by a trusted issuer.

#### Admin setup

The protocol admin must register each trusted issuer before that address can call `anchor_vc`. This is done through `register_issuer(issuer)` on the identity-oracle contract (the stored admin must authorize); the admin can later revoke trust with `deregister_issuer(issuer)`.

**Key functions**

| Function                                                | Caller   | Description                                                 |
| ------------------------------------------------------- | -------- | ----------------------------------------------------------- |
| `initialize(admin)`                                     | deployer | Sets the contract administrator                             |
| `set_revocation_registry(registry_id)`                  | admin    | Links the revocation-registry contract and calls its `set_identity_oracle` (REQUIRED for cross-contract revocation checks) |
| `get_revocation_registry()`                             | anyone   | Returns the linked revocation-registry address or `None`     |
| `register_issuer(issuer)` / `deregister_issuer(issuer)` | admin    | Whitelists or removes a credential issuer                   |
| `anchor_did(subject, did_doc_cid)`                      | subject  | Stores an IPFS CID pointing to the subject's DID document   |
| `anchor_vc(issuer, subject, vc_hash)`                   | issuer   | Records a SHA-256 hash of an off-chain VC                   |
| `anchor_vc_typed(issuer, subject, vc_hash, credential_type)` | issuer | Records a VC hash with a credential type label          |
| `mark_vc_revoked(issuer, subject, vc_hash)`             | issuer   | Marks a specific VC as revoked                              |
| `deactivate_did(subject)` / `deactivate_identity(subject)` | subject | Revokes active VCs and deactivates the subject; `_with_reason` variants emit a reason string |
| `reactivate_identity(subject)`                          | subject  | Clears the deactivation flag; revoked VCs remain revoked    |
| `get_did_document(subject)`                             | anyone   | Returns the anchored DID document CID, if any               |
| `get_vc_details(subject)`                               | anyone   | Returns active VC records for credit scoring               |
| `list_revoked_for_subject(subject)`                     | anyone   | Returns the VC hashes revoked for a subject (local flags + linked registry) |
| `is_verified(subject)`                                  | anyone   | Returns true if the subject is active and has at least one non-revoked VC |
| `get_active_vc_count(subject)`                          | anyone   | Returns the cached active VC count; seeded lazily from existing anchors and then maintained on `anchor_vc` / `mark_vc_revoked` |
| `verify_vc(subject, vc_hash)` / `batch_verify_vc(...)`  | anyone   | Returns true if specific VCs exist and are not revoked      |
| `set_issuer_tier(admin, issuer, weight_bps)`            | admin    | Sets an issuer trust multiplier in basis points             |
| `pause()` / `unpause()`                                 | admin    | Stops or resumes write entrypoints                          |
| `propose_new_admin(new_admin)` / `accept_admin(new_admin)` | admin / proposed admin | Two-step admin transfer                         |
| `maintain_storage()` / `upgrade(new_wasm_hash)`         | admin    | Refreshes instance TTL / upgrades contract WASM             |

**Storage layout**

| Key                      | Type                    | Description                                            |
| ------------------------ | ----------------------- | ------------------------------------------------------ |
| `Admin`                  | `Address`               | Instance storage — contract admin                      |
| `PendingAdmin`           | `Address`               | Instance storage — pending admin for two-step transfer |
| `TrustedIssuer(Address)` | `bool`                  | Persistent — tombstone flag: `true` while a registered issuer is trusted, `false` once deregistered |
| `IssuerIndex(u32)`       | `Address`               | Persistent — currently-trusted issuer list; `list_issuers()` reads `IssuerCount` entries |
| `IssuerCount`            | `u32`                   | Persistent — number of currently-trusted issuers       |
| `IssuerDelegate(Address, Address)` | `bool`         | Persistent — delegate authorization for an issuer      |
| `DIDDocument(Address)`   | `String`                | Persistent — IPFS CID of the subject's DID document    |
| `VCAnchors(Address)`     | `Vec<IdentityVCRecord>` | Persistent — list of VC anchor records for a subject   |
| `ActiveVCCount(Address)` | `u32`                   | Persistent — cached count of active VC anchors for the subject |
| `IssuerTier(Address)`    | `u32`                   | Persistent — issuer trust multiplier in basis points   |
| `RevocationRegistryId`   | `Address`               | Instance storage — linked revocation-registry contract address (optional, set via `set_revocation_registry`) |

---

### credit-oracle

Computes and stores a credit score (300–850) for any subject address. It combines three weighted components: VC strength, 30-day transaction activity, and repayment history. In the live path, `credit-oracle` resolves active credentials and issuer tiers directly from `identity-oracle` through `IdentityOracleId`; when no identity oracle is configured it falls back to a locally stored `VcList` or a feeder-cached `VcCount`. The scoring formula is deterministic and fully on-chain.

**Key functions**

| Function                                             | Caller   | Description                                        |
| ---------------------------------------------------- | -------- | -------------------------------------------------- |
| `initialize(admin)`                                  | deployer | Sets admin and default scoring weights (40/30/30)  |
| `set_identity_oracle(admin, identity_oracle_id)`     | admin    | Links `identity-oracle` for live cross-contract VC scoring |
| `get_identity_oracle()`                              | anyone   | Returns the linked identity-oracle address, if any |
| `register_feeder(admin, feeder)` / `deregister_feeder(admin, feeder)` | admin | Whitelists or removes a data feeder |
| `register_lender(admin, lender)` / `deregister_lender(admin, lender)` | admin | Whitelists or removes a lender |
| `set_vc_count(feeder, subject, count)`               | feeder   | **Deprecated.** Caches the subject's VC count for the legacy fallback path; ignored when an identity oracle is configured |
| `update_tx_stats(feeder, subject, stats)` / `batch_update_tx_stats(...)` | feeder | Updates 30-day transaction volume, count, and counterparties |
| `record_repayment(lender, subject, amount, on_time)` / `batch_record_repayments(...)` | lender | Records repayment events; current v1 behavior does not verify a real loan relationship and should be treated as a lender attestation rather than proof of disbursement |
| `compute_score(subject)`                             | anyone   | Runs the scoring formula and persists the result and bounded history |
| `get_score(subject)` / `get_score_history(subject)`  | anyone   | Returns the last computed `ScoreRecord` or up to six snapshots, oldest first |
| `is_score_expired(subject, max_age_seconds)`         | anyone   | Reports whether the stored score is older than the supplied age |
| `propose_weights(weights)`                           | admin    | Queues scoring weights (must sum to 100) behind the 24-hour timelock |
| `apply_weights()`                                    | anyone   | Applies pending weights once the timelock expires       |
| `get_pending_weights()` / `get_scoring_weights()`    | anyone   | Reads pending or active scoring weights                 |
| `flag_score_input(subject, input_key, reason)`       | subject  | Files a dispute against a specific score input     |
| `resolve_dispute(subject, input_key, accepted)` / `expire_dispute(...)` | admin / anyone | Accepts, rejects, or expires a pending dispute |
| `get_dispute(subject, input_key)` / `list_disputes(subject)` | anyone | Returns dispute records for a subject |
| `set_compute_cooldown_ledgers(admin, ledgers)`       | admin    | Sets the per-subject score recomputation cooldown |
| `pause(admin)` / `unpause(admin)`                    | admin    | Stops or resumes write entrypoints                 |
| `propose_new_admin(new_admin)` / `accept_admin(new_admin)` | admin / proposed admin | Two-step admin transfer |
| `maintain_storage()` / `upgrade(admin, new_wasm_hash)` | admin  | Refreshes instance TTL / upgrades contract WASM    |

**Storage layout**

| Key                        | Type              | Description                                       |
| -------------------------- | ----------------- | ------------------------------------------------- |
| `Admin` / `PendingAdmin`   | `Address`         | Instance storage — contract admin and pending transfer target |
| `Config`                   | `ScoringWeights`  | Instance storage — active vc/tx/repayment weights |
| `PendingWeights` / `PendingWeightsEffectiveLedger` | `ScoringWeights` / `u32` | Instance storage — queued weights and timelock ledger |
| `IdentityOracleId`         | `Address`         | Instance storage — linked identity-oracle address |
| `TrustedFeeder(Address)`   | `bool`            | Persistent — registered feeder flag               |
| `TrustedLender(Address)`   | `bool`            | Persistent — registered lender flag               |
| `TxStats(Address)`         | `TxStats`         | Persistent — 30-day tx volume, count, and counterparties |
| `RepaymentRecord(Address)` | `RepaymentRecord` | Persistent — on-time, total, and volume repayment data |
| `VcCount(Address)`         | `u32`             | Persistent — deprecated cached VC count for the fallback path |
| `VcList(Address)`          | `Vec<VcEntry>`    | Persistent — locally stored VC list for the legacy fallback path |
| `Score(Address)`           | `ScoreRecord`     | Persistent — last computed score with metadata    |
| `ScoreHistory(Address)`    | `Vec<HistoricalScore>` | Persistent — last six scores with ledger and timestamp |
| `Dispute(Address, Symbol)` / `DisputeBond(Address, Symbol)` | `DisputeRecord` / `DisputeBondRecord` | Persistent — dispute state and escrowed bond |

---

### revocation-registry

A minimal, standalone registry that maps VC hashes to their revocation status. It is intentionally separate from identity-oracle so that revocation can be checked by any party without needing to traverse the full VC anchor list. Revocation status itself is keyed only by `vc_hash` — no subject entry is stored here. `revoke`'s `subject` parameter exists because the registry forwards `(issuer, subject, vc_hash)` to the linked identity-oracle's `mark_vc_revoked`, which maintains the per-subject view queryable via `list_revoked_for_subject`.

**Key functions**

| Function                          | Caller   | Description                                   |
| --------------------------------- | -------- | --------------------------------------------- |
| `initialize(admin)`               | deployer | Sets the contract administrator               |
| `set_identity_oracle(identity_oracle_id)` | admin | Links the identity oracle used for issuer trust and `mark_vc_revoked` forwarding |
| `revoke(issuer, subject, vc_hash)` | issuer   | Marks a VC hash as revoked with reason `0` (Unspecified); forwards `subject` to the linked identity-oracle |
| `revoke_with_reason(issuer, subject, vc_hash, reason)` | issuer | Records a standard revocation reason code (`0`–`4`) and emits it in the `Revoked` event |
| `batch_revoke(issuer, vc_hashes)` | issuer   | Revokes multiple VC hashes in one transaction with reason `0` (issuer authority enforced per `vc_hash`) |
| `batch_revoke_with_subjects(issuer, entries)` | issuer | Batch revocation with per-entry subject and reason codes; forwards each entry to the linked identity-oracle |
| `is_revoked(vc_hash)`             | anyone   | Returns true if the hash has been revoked     |
| `get_revocation_record(vc_hash)` / `get_revocation_reason(vc_hash)` | anyone | Returns the revoking issuer or recorded reason code |
| `get_revocation_count(issuer)` / `list_revoked_for_issuer(issuer, cursor, limit)` | anyone | Returns paginated revocations for an issuer |
| `set_batch_limit(admin, limit)`   | admin    | Sets the maximum batch size                      |
| `pause()` / `unpause(admin)`      | admin    | Stops or resumes write entrypoints               |
| `propose_new_admin(new_admin)` / `accept_admin(new_admin)` | admin / proposed admin | Two-step admin transfer |
| `maintain_storage()` / `upgrade(new_wasm_hash)` | admin | Refreshes instance TTL / upgrades contract WASM |

Revocation reason codes follow the standard enum in the contract: `0` Unspecified, `1` KeyCompromise, `2` AffiliationChanged, `3` Superseded, and `4` CessationOfOperation.

**Storage layout**

| Key                      | Type      | Description                                 |
| ------------------------ | --------- | ------------------------------------------- |
| `Admin` / `PendingAdmin` | `Address` | Instance storage — contract admin and pending transfer target |
| `IdentityOracleId`       | `Address` | Instance storage — linked identity-oracle contract |
| `BatchLimit` / `Paused`  | `u32` / `bool` | Instance storage — batch cap and pause flag |
| `Status(BytesN<32>)`     | `bool`    | Persistent — revocation flag for a VC hash  |
| `RegisteredVCIssuer(BytesN<32>)` | `Address` | Persistent — authority that is allowed to revoke this hash (first issuer wins) |
| `IssuerOfVC(BytesN<32>)` | `Address` | Persistent — which issuer performed the latest revoke call for this hash |
| `RevocationReason(BytesN<32>)` | `u32` | Persistent — standard reason code for the revocation (`0` Unspecified through `4` Cessation of Operation) |
| `IssuerRevokedCount(Address)` / `IssuerRevokedIndex(Address, u32)` | `u32` / `BytesN<32>` | Persistent — paginated per-issuer revocation index |

---

### governance

Controls changes to `credit-oracle` scoring weights through weighted community voting and acts as the `credit-oracle` admin. The contract stores registered voter weights, proposal records, quorum settings, execution delays, and an optional emergency guardian. A passed proposal queues weights on `credit-oracle` via `propose_weights`; after the credit-oracle's 24-hour timelock, anyone can call `apply_weights` to finalize them.

**Key functions**

| Function | Caller | Description |
| -------- | ------ | ----------- |
| `initialize(admin, credit_oracle, quorum_required)` | deployer | Stores admin, target credit-oracle, and initial quorum |
| `register_voter(voter, weight)` / `batch_register_voters(entries)` | admin | Registers voter weights |
| `update_voter_weight(voter, weight)` / `deregister_voter(voter)` | admin | Updates or removes voter weight |
| `create_proposal(proposer, weights, voting_period_ledgers, execution_delay_ledgers, metadata_cid)` | registered proposer | Creates a weight-change proposal and returns its ID |
| `vote(voter, proposal_id, vote_for, vote_weight)` | registered voter | Casts vote weight on an open proposal |
| `execute(proposal_id)` | anyone | Executes a passed proposal after the voting period and execution delay; calls `credit-oracle.propose_weights` |
| `apply_weights()` | anyone | Calls `credit-oracle.apply_weights` after its timelock expires |
| `accept_oracle_admin()` | governance (authorized by admin) | Accepts the pending `credit-oracle` admin role |
| `set_quorum(admin, quorum_required)` / `set_quorum_percent(admin, percent)` / `set_quorum_bps(admin, quorum_bps)` | admin | Configures quorum rules |
| `set_guardian(admin, guardian)` / `emergency_veto(guardian, proposal_id, reason)` | admin / guardian | Designates the emergency guardian or vetoes a proposal |
| `cancel_proposal(canceller, proposal_id)` | proposer or admin | Cancels an unexecuted proposal |
| `set_min_voting_period` / `set_min_execution_delay` / `set_min_proposer_weight` | admin | Configures anti-spam minimums for new proposals |
| `pause(admin)` / `unpause(admin)` / `propose_new_admin(admin, new_admin)` / `accept_admin(new_admin)` | admin / proposed admin | Pause control and two-step admin transfer |
| `maintain_storage()` / `upgrade(admin, new_wasm_hash)` | admin | Refreshes instance TTL / upgrades contract WASM |

**Storage layout**

| Key | Type | Description |
| --- | ---- | ----------- |
| `Admin` / `PendingAdmin` / `Guardian` | `Address` | Instance storage — admin, pending admin, and optional emergency guardian |
| `CreditOracle` | `Address` | Instance storage — governed credit-oracle contract |
| `QuorumRequired` / `QuorumPercent` / `QuorumBps` | `i128` / `u32` / `u32` | Instance storage — quorum configuration |
| `MinVotingPeriod` / `MinExecutionDelay` / `MinProposerWeight` | `u32` / `u32` / `i128` | Instance storage — anti-spam minimums |
| `Proposal(u64)` / `Proposer(u64)` / `VetoReason(u64)` | `GovernanceProposal` / `Address` / `String` | Persistent — proposal data and veto metadata |
| `VoterWeight(Address)` / `VoteWeightUsed(u64, Address)` / `TotalRegisteredWeight` | `i128` | Persistent — voter weights and usage tracking |

---

### score-range-verifier

Verifies Groth16 proofs over BLS12-381 (CAP-0059) for score-threshold and score-tier statements. Read-only verification (`verify_score_range`, `verify_score_tier`) does not mutate state; the stateful variants (`verify_and_consume`, `verify_tier_and_consume`) record a persistent replay-protection hash keyed by proof, public inputs, and nonce. The contract embeds two verification keys generated from `zk/circuit` (threshold and tier). The currently committed keys are development fixed-seed keys and must be replaced with trusted-setup output before mainnet (see `docs/zk-trusted-setup.md`).

**Key functions**

| Function | Caller | Description |
| -------- | ------ | ----------- |
| `initialize(admin, vk_hash, circuit_version)` | deployer/admin | Stores admin, VK hash, and circuit version (currently `CIRCUIT_VERSION = 3`); emits `Init` |
| `verify_score_range(proof, public_inputs) -> bool` | anyone | Verifies a 384-byte threshold proof against the embedded threshold VK |
| `verify_and_consume(consumer, proof, public_inputs, nonce) -> Result<bool, _>` | consumer | Verifies a threshold proof and records a replay-protection hash |
| `verify_score_tier(proof, public_inputs) -> u32` | anyone | Verifies a tier proof; returns `1` Bronze, `2` Silver, `3` Gold, or `0` when invalid |
| `verify_tier_and_consume(consumer, proof, public_inputs, nonce) -> Result<u32, _>` | consumer | Stateful tier verification with replay protection |
| `get_tier_thresholds()` | anyone | Returns `[600, 700, 800]` |
| `get_vk_hash()` / `get_circuit_version()` / `get_admin()` | anyone | Read stored configuration |

**Proof and public-input layout**

- Proof encoding: 384 bytes uncompressed BLS12-381 — `A` (G1, 96 bytes) || `B` (G2, 192 bytes) || `C` (G1, 96 bytes).
- Public inputs (8, in circuit order): `threshold` (or `tier_level`), `subject`, `credit_oracle_id`, `score_commitment`, `snapshot_ledger`, `domain_separator`, `current_timestamp`, `max_validity_window`.
- `Address` public inputs are encoded as the SHA-256 of their XDR bytes; integers are 32-byte big-endian field elements.
- `score_commitment` is the Poseidon commitment defined in `docs/zk-spec.md` (11 score fields plus blinding, domain `sdc::score-commit::v3`).

**Storage layout**

| Key | Type | Description |
| --- | ---- | ----------- |
| `Admin` | `Address` | Instance storage — contract admin |
| `VkHash` | `BytesN<32>` | Instance storage — hash of the embedded verification key |
| `CircuitVersion` | `u32` | Instance storage — must equal `CIRCUIT_VERSION` (`3`) |
| `ConsumedProof(BytesN<32>)` | `bool` | Persistent — replay-protection marker for consumed proofs |

---

## Packages and tooling

| Package / path | Purpose |
| -------------- | ------- |
| `contracts/credit-oracle-types` | Shared Soroban types such as `ScoringWeights`, `IdentityVCRecord`, and `CredentialType` used across contracts. |
| `zk/circuit` | arkworks R1CS circuit for the v3 scoring formula, Poseidon commitment, `ScoreCircuit` (threshold), and `ScoreTierCircuit` (tier bands), plus key-generation and benchmark binaries. |
| `packages/zk-wasm` | WASM Groth16 prover for browsers and Node.js, including Web Worker wrappers (`generateScoreProofAsync`, `generateTierProofAsync`, `computeScoreCommitmentAsync`). Produces 384-byte proofs. |
| `packages/sdk` | TypeScript SDK for contract calls, score reads, governance, event subscriptions, and proof generation/verification (`generateScoreProof`, `verifyScoreProof`). |
| `packages/feeder` | Off-chain indexer/feeder that polls events, updates transaction stats, and optionally submits the deprecated `set_vc_count` fallback. |
| `packages/cli` | `stellar-did` command-line tool for protocol operations, including `prove-score` and governance commands. |
| `packages/issuer-example` | Example issuer integration showing credential anchoring and revocation flows. |

---

## Admin Transfer Two-Step Flow

The `identity-oracle`, `credit-oracle`, `revocation-registry`, and `governance` contracts use a two-step process to transfer the `Admin` role to a new address. This design ensures that the contract never ends up in an unrecoverable state if an incorrect admin address is accidentally proposed (e.g., a typo in the address, or an address the user doesn't possess the private key for). The `score-range-verifier` stores a single admin address set at initialization and does not currently expose an admin-transfer entrypoint.

### Flow Mechanics

1. **`propose_new_admin(env, new_admin)`**
    - **Caller**: The current `Admin`.
    - **Action**: Stores the `new_admin` address in the contract's instance storage under `DataKey::PendingAdmin`.
    - **Note**: The current admin retains full authority until the transfer is accepted.

2. **`accept_admin(env, new_admin)`**
    - **Caller**: The `new_admin` (the proposed pending admin).
    - **Action**: Reads the `PendingAdmin` from storage. If it matches the caller, the contract overwrites the main `Admin` key with the new address and clears the `PendingAdmin` key. The caller now holds full admin authority.

### Governance Edge Case

The `governance` contract acts as an automated admin for the `credit-oracle`. During deployment/setup, the deployer (acting as the initial `credit-oracle` admin) calls `propose_new_admin(gov_contract_address)`.

Subsequently, the `governance` contract calls its own `accept_oracle_admin()` function, which dynamically invokes `accept_admin` on the `credit-oracle`. Thus, the `governance` contract does not itself call `propose_new_admin` during its own adoption phase; it simply accepts the admin role that was already proposed to it by the deployer.

---
## Instance storage TTL management

Soroban entries have a limited time-to-live (TTL) measured in ledgers. If the TTL of a contract's **instance storage** entry reaches zero, the contract becomes archived — all its data is lost and it can never be called again. To prevent this, every function that reads or writes instance storage must periodically call `extend_ttl`.

### Pattern

Each contract defines two constants:

| Constant | Value | Purpose |
|---|---|---|
| `INSTANCE_BUMP_THRESHOLD` | 5 000 | Extend when fewer than ~7 hours of ledgers remain |
| `INSTANCE_BUMP_AMOUNT` | 500 000 | Extend TTL to ~30 days from now |

The call is placed after authentication succeeds in every admin-gated function:

```rust
env.storage().instance().extend_ttl(INSTANCE_BUMP_THRESHOLD, INSTANCE_BUMP_AMOUNT);
```

### Covered functions

All five contracts extend instance storage during `initialize`. The four operational contracts (`identity-oracle`, `credit-oracle`, `revocation-registry`, and `governance`) also refresh the instance TTL on their mutating entrypoints and expose an admin-gated `maintain_storage` entrypoint:

- **identity-oracle**: issuer and delegate management, DID/VC mutations, deactivation/reactivation, pause control, admin transfer, `upgrade`, and `maintain_storage`
- **credit-oracle**: feeder/lender registration, tx/repayment updates, weight proposal/application, disputes, cooldown/configuration changes, pause control, admin transfer, `upgrade`, and `maintain_storage`
- **revocation-registry**: revocation entrypoints, batch-limit/oracle configuration, pause control, admin transfer, `upgrade`, and `maintain_storage`
- **governance**: voter management, proposal creation/voting/execution, weight application, configuration changes, pause control, admin transfer, `upgrade`, and `maintain_storage`
- **score-range-verifier**: `initialize` bumps the instance TTL; `verify_and_consume` and `verify_tier_and_consume` extend the persistent replay-protection entry

Non-admin functions such as `anchor_did`, `anchor_vc`, `compute_score`, and `revoke` primarily touch persistent storage and extend those persistent entries on write. If a contract is idle, its admin can call `maintain_storage` (where available) to refresh the instance TTL.

> **Full treatment:** The [Epoch Model](epoch-model.md) document covers TTL management in depth — what each function bumps, what gets invalidated on expiry, and how to maintain liveness. It also explains related ledger-based mechanisms (compute cooldown, weight timelock, score staleness) that are not covered here.

---

## Cross-contract interaction

The `credit-oracle` supports a dual-path mechanism for resolving a subject's verifiable credentials and weighting during score computation. The active path depends on whether an `IdentityOracleId` is configured in the contract's instance storage.

### Cross-Contract Call Flow

The sequence diagram below illustrates the end-to-end `compute_score` flow across both the live cross-contract weighted VC scoring chain and the legacy fallback path:

```mermaid
sequenceDiagram
    participant Caller
    participant CreditOracle as credit-oracle
    participant IdentityOracle as identity-oracle

    Caller->>CreditOracle: compute_score(subject)
    alt IdentityOracle configured (Live Weighted Scoring Path)
        CreditOracle->>IdentityOracle: is_deactivated(subject)
        IdentityOracle-->>CreditOracle: is_deactivated: bool
        CreditOracle->>IdentityOracle: get_vc_details(subject)
        IdentityOracle-->>CreditOracle: Vec<IdentityVCRecord> (active only)
        loop each active VC
            CreditOracle->>IdentityOracle: verify_vc(subject, record.vc_hash)
            IdentityOracle-->>CreditOracle: is_verified: bool
            CreditOracle->>IdentityOracle: get_issuer_tier(record.issuer)
            IdentityOracle-->>CreditOracle: issuer_tier_bps (default 100)
            CreditOracle->>IdentityOracle: get_vc_credential_type(subject, record.vc_hash)
            IdentityOracle-->>CreditOracle: credential_type: Symbol
            CreditOracle->>CreditOracle: lookup get_vc_type_weight(credential_type)
            opt Recency decay enabled
                CreditOracle->>CreditOracle: apply decay multiplier (record.anchored_at)
            end
        end
        CreditOracle->>CreditOracle: vc_score = min(Σ weighted points, 100)
    else IdentityOracle NOT configured (Legacy Fallback Path)
        alt Stored VC List exists
            CreditOracle->>CreditOracle: read VcList(subject) (persistent storage)
            CreditOracle->>CreditOracle: calculate weighted points locally
        else Fallback to cached count
            CreditOracle->>CreditOracle: read cached VcCount (persistent storage)
            CreditOracle->>CreditOracle: vc_score = min(vc_count × 20, 100)
        end
    end
    CreditOracle->>CreditOracle: compute composite score (VC + Tx History + Repayment)
    CreditOracle-->>Caller: score: u32 (300-850)
```

### Cross-Contract Path (Live Weighted VC Scoring)

If `IdentityOracleId` is configured, `compute_score` dynamically queries the target contract via `env.invoke_contract`:

1. **Deactivation Check**: `is_deactivated(subject)` is called first. If the subject's identity has been deactivated, score computation immediately terminates and returns `MIN_SCORE` (300).
2. **VC Details Retrieval**: `get_vc_details(subject)` retrieves all active `IdentityVCRecord` items for the subject.
3. **Verification & Weight Resolution**:
   - `verify_vc(subject, vc_hash)` verifies non-revocation against the active registry.
   - `get_issuer_tier(record.issuer)` fetches the issuer tier basis points (`issuer_tier_bps`).
   - `get_vc_credential_type(subject, vc_hash)` resolves the credential type symbol (e.g., `kyc`, `generic`).
   - `credit-oracle` looks up `get_vc_type_weight(credential_type)` from its local storage.
   - If recency decay is enabled, age decay is applied based on `record.anchored_at`.
4. **Point Aggregation**: Weighted VC points are summed and clamped to the 100-point VC ceiling before combining with transaction and repayment history.

This ensures real-time accuracy and fine-grained credential weighting while leveraging cached active counters and efficient batch reads.

### Fallback Path (Cached / Legacy)

If `IdentityOracleId` is **not** set, `compute_score` falls back to reading either a locally stored `VcList` or a cached `VcCount` from persistent storage:

- If `VcList` exists for the subject, type weights are resolved from local storage.
- Otherwise, the contract reads the cached `VcCount` (updated asynchronously by an off-chain trusted feeder calling `set_vc_count`) and applies `min(vc_count × 20, 100)`.

While this avoids cross-contract call overhead, the cached `VcCount` can become stale if the off-chain feeder halts or falls behind.

### Migration to Cross-Contract VC Scoring

To migrate a deployment from the cached fallback path to the live cross-contract path:

1. **Configure the Oracle ID**: The admin calls `set_identity_oracle(identity_oracle_id)` on `credit-oracle`.
2. **Path Switch**: Once the ID is set, all subsequent `compute_score` calls automatically execute the live cross-contract verification and weighting call chain.
3. **Deprecate Feeder Input**: The trusted feeder should stop calling `set_vc_count`. Any further updates via `set_vc_count` will be successfully written to persistent storage but entirely ignored by `compute_score`.
4. **Failure Caveat**: There is no automatic fallback if the cross-contract call fails. If the configured `IdentityOracleId` points to an invalid contract or one that doesn't implement the required interface, the `compute_score` transaction will unconditionally fail.

### Other cross-contract links

- **Revocation**: `revocation-registry` forwards each revocation to `identity-oracle.mark_vc_revoked` when an identity oracle is linked via `set_identity_oracle`. Linking through `identity-oracle.set_revocation_registry` performs that registry-side wiring as part of the call.
- **Governance**: `governance.execute` calls `credit-oracle.propose_weights`; `governance.apply_weights` calls `credit-oracle.apply_weights` after the timelock. `governance.accept_oracle_admin` accepts the pending credit-oracle admin role.
- **ZK verification**: `score-range-verifier` does not call `credit-oracle`; it verifies the proof against its embedded VK and the supplied public inputs, including `credit_oracle_id` and `score_commitment`.

---

## TTL management

Soroban persistent and instance storage entries have a time-to-live (TTL) measured in ledgers. If an entry's TTL expires, the entry is **archived** (removed from storage). To prevent data loss, the contracts proactively extend TTLs on writes, and `identity-oracle`, `credit-oracle`, `revocation-registry`, and `governance` provide an admin-only `maintain_storage` function for passive maintenance.

### Strategy: hybrid (automatic + maintenance)

1. **Automatic extension on every write** — whenever a contract writes to persistent storage (`set`), it immediately calls `extend_ttl` on that entry. This ensures actively-used data stays alive without any external coordination.

2. **`maintain_storage` admin function** — extends the contract's instance storage TTL. It can be called periodically by a cron job or manually to protect a contract whose configuration rarely changes.

### TTL constants

| Constant                    | Value       | Approximate real time | Scope          |
| --------------------------- | ----------- | --------------------- | -------------- |
| `INSTANCE_BUMP_THRESHOLD`   | 5 000       | ~7 hours              | Instance       |
| `INSTANCE_BUMP_AMOUNT`      | 500 000     | ~29 days              | Instance       |
| `PERS_TTL_THRESHOLD`        | 120 960     | ~7 days               | Persistent     |
| `PERS_TTL_EXTEND`           | 518 400     | ~30 days              | Persistent     |

> Ledger time is calculated at ≈5 s/ledger (Stellar network average).

### Where TTL is extended

**identity-oracle**

| Operation          | Entry extended                    |
| ------------------ | --------------------------------- |
| `initialize`       | Instance storage (Admin)          |
| `register_issuer`  | `TrustedIssuer(issuer)`           |
| `anchor_did`       | `DIDDocument(subject)`            |
| `anchor_vc`        | `VCAnchors(subject)`              |
| `mark_vc_revoked`  | `VCAnchors(subject)`              |
| `deactivate_did` / `deactivate_identity` | `VCAnchors(subject)`, `ActiveVCCount(subject)` |
| `reactivate_identity` | `Deactivated(subject)` removed; `LastStateChange(subject)` updated |
| `maintain_storage` | Instance storage                  |

**credit-oracle**

| Operation            | Entry extended                              |
| -------------------- | ------------------------------------------- |
| `initialize`         | Instance storage (Admin, Config)            |
| `register_feeder`    | `TrustedFeeder(feeder)`                     |
| `register_lender`    | `TrustedLender(lender)`                     |
| `update_tx_stats`    | `TxStats(subject)`                          |
| `record_repayment`   | `RepaymentRecord(subject)`                  |
| `set_vc_count`       | `VcCount(subject)` (deprecated fallback)    |
| `propose_weights` / `apply_weights` | Instance storage (`PendingWeights`, `Config`) |
| `compute_score`      | `Score(subject)`, `TxStats(subject)`, `RepaymentRecord(subject)`, `VcCount(subject)` |
| `maintain_storage`   | Instance storage                            |

**revocation-registry**

| Operation        | Entry extended                             |
| ---------------- | ------------------------------------------ |
| `initialize`     | Instance storage (Admin)                   |
| `revoke`         | `Status(vc_hash)`, `IssuerOfVC(vc_hash)`   |
| `revoke_with_reason` | `Status(vc_hash)`, `IssuerOfVC(vc_hash)`, `RevocationReason(vc_hash)` |
| `batch_revoke`   | `Status(vc_hash)`, `IssuerOfVC(vc_hash)`   |
| `batch_revoke_with_subjects` | Per-entry status, issuer, and reason entries |
| `maintain_storage` | Instance storage                         |

**governance**

| Operation | Entry extended |
| --------- | -------------- |
| `initialize` | Instance storage |
| `create_proposal` / `vote` / `execute` / `apply_weights` | Proposal and vote-weight entries; instance storage |
| `register_voter` / `update_voter_weight` | `VoterWeight(voter)` |
| `maintain_storage` | Instance storage |

**score-range-verifier**

| Operation | Entry extended |
| --------- | -------------- |
| `initialize` | Instance storage |
| `verify_and_consume` / `verify_tier_and_consume` | `ConsumedProof(proof_hash)` |

### Maintenance recommendations

- Deploy an off-chain cron job (or serverless function) that calls `maintain_storage` on `identity-oracle`, `credit-oracle`, `revocation-registry`, and `governance` at least monthly (well within the ~29-day instance TTL extension window).
- No additional action is needed for persistent entries — their TTLs are extended automatically whenever they are written.
- If an entry has not been touched for more than ~30 days, it may be archived. This is by design: orphaned data can be garbage-collected by the network.

---

## Dispute Mechanism

Subjects can flag a specific score input as incorrect using `flag_score_input` on the `credit-oracle` contract. The admin reviews and resolves the dispute; a resolution event signals the off-chain feeder to re-fetch and correct the data.

### Who can dispute

Only the subject themselves (`subject.require_auth()`) may file a dispute. Admins resolve disputes; feeders re-sync data in response.

### What can be disputed

The `input_key` parameter must be one of three recognised values:

| `input_key`  | What it covers                                      |
| ------------ | --------------------------------------------------- |
| `tx_stats`   | 30-day transaction volume, count, counterparties    |
| `repayment`  | On-time / total repayment counts                    |
| `vc_count`   | Cached verifiable credential count                  |

### Anti-griefing, review timeout, and bond

Only **one pending dispute per `(subject, input_key)` pair** is allowed at a time. Attempting to re-file while an existing dispute is `Pending` returns `DisputeAlreadyPending`. After the admin resolves a dispute (`Resolved` or `Rejected`), or the review window expires (`Expired`), the subject may file a new one for the same key.

A `Pending` dispute records `created_at_ledger`. If it is still pending after `dispute_timeout_ledgers` (default **172,800 ledgers**, ≈ 10 days), **anyone** may call `expire_dispute(subject, input_key)` to move it to `Expired`. This guarantees an abandoned admin review cannot lock a subject's input forever. Expiration is a liveness fallback, not a ruling: the flagged input is left unchanged and no feeder re-sync is requested. Any escrowed bond is refunded to the depositor. Calling `expire_dispute` before the timeout elapses returns `DisputeNotExpired`; once a dispute is resolved or expired, `expire_dispute` and `resolve_dispute` return `DisputeNotFound`.

The admin can change the window with `set_dispute_timeout_ledgers(admin, ledgers)` (`ledgers > 0`), and read it with `get_dispute_timeout_ledgers()`.

The admin may also configure an optional **dispute bond** to make spam flagging expensive:

- `set_dispute_bond_token(admin, token)` records the SEP-41 token used for bonds. For XLM, pass the native Stellar Asset Contract (SAC) address.
- `set_dispute_bond(admin, amount)` sets the bond amount. `0` (the default) disables bonds; a positive amount requires the token to be configured first, otherwise the setter returns `DisputeBondTokenNotConfigured`.
- When a bond is active, `flag_score_input` transfers `amount` from the subject to the contract and records the escrow under `DisputeBond(subject, input_key)`.
- `resolve_dispute(..., accepted=true)` refunds the bond to the subject. `resolve_dispute(..., accepted=false)` forfeits the bond, leaving the tokens in the contract. `expire_dispute` refunds the bond. The escrow record is cleared either way, and the refund always uses the token/amount originally paid even if the admin changes the configuration afterwards.

### Dispute lifecycle

```
[filed]    subject calls flag_score_input  ->  Pending   (+ bond escrowed if configured)
[accepted] admin calls resolve_dispute(accepted=true)  ->  Resolved  (+ bond refunded)
[rejected] admin calls resolve_dispute(accepted=false) ->  Rejected  (bond forfeited)
[expired]  anyone calls expire_dispute after timeout  ->  Expired   (+ bond refunded)
[re-filed] after Resolved, Rejected, or Expired, subject may file again ->  Pending
```

### Resolution and feeder re-sync

When the admin accepts a dispute, the contract emits a `DsptRslv` event containing `(subject, input_key)`. The off-chain feeder indexes this event, re-fetches the flagged data, and submits the correction via `update_tx_stats`, `record_repayment`, or — only on legacy deployments without an identity oracle — the deprecated `set_vc_count`. Anyone can then call `compute_score` to recompute with corrected inputs.

When the admin rejects a dispute, a `DsptRjct` event is emitted. The subject may re-file if they believe the data is still incorrect.

### Key functions (credit-oracle)

| Function | Caller | Description |
| -------- | ------ | ----------- |
| `flag_score_input(subject, input_key, reason)` | subject | Files a dispute against a score input (escrows bond if configured) |
| `resolve_dispute(subject, input_key, accepted)` | admin   | Accepts or rejects a pending dispute (refunds or forfeits bond) |
| `expire_dispute(subject, input_key)`            | anyone  | Expires a pending dispute after the review timeout (refunds bond) |
| `get_dispute(subject, input_key)`               | anyone  | Returns the dispute record, or `None` |
| `list_disputes(subject)`                        | anyone  | Returns all dispute records for a subject |
| `get_dispute_timeout_ledgers()`                 | anyone  | Returns the review timeout in ledgers |
| `set_dispute_timeout_ledgers(admin, ledgers)`   | admin   | Updates the review timeout (`ledgers > 0`) |
| `set_dispute_bond_token(admin, token)`          | admin   | Configures the SEP-41 token used for dispute bonds |
| `set_dispute_bond(admin, amount)`               | admin   | Sets the bond amount; `0` disables bonds |
| `get_dispute_bond()`                            | anyone  | Returns the configured bond amount |
| `get_dispute_bond_token()`                      | anyone  | Returns the configured bond token, or `None` |
| `get_dispute_bond_record(subject, input_key)`   | anyone  | Returns the escrowed bond for a pending dispute, or `None` |

### Storage (credit-oracle)

| Key                        | Type            | Description |
| -------------------------- | --------------- | ----------- |
| `Dispute(Address, Symbol)` | `DisputeRecord` | Persistent - one record per (subject, input_key) pair |
| `DisputeIndex(Address)`    | `Vec<Symbol>`   | Persistent - index of all disputed input keys for a subject |
| `DisputeTimeoutLedgers`    | `u32`           | Instance - pending review window; default 172,800 ledgers |
| `DisputeBond(Address, Symbol)` | `DisputeBondRecord` | Persistent - escrowed bond for a pending dispute |
| `DisputeBondAmount`        | `i128`          | Instance - bond amount; `0` disables bonds |
| `DisputeBondToken`         | `Address`       | Instance - SEP-41 token used for dispute bonds |

### Out of scope

- Off-chain dispute resolution processes
- Legal / compliance dispute handling
- Bond/stake economics (no bond required in this implementation)

---

## Future work

## Data flow narrative

### 1. Subject establishes identity

The subject calls `anchor_did` on identity-oracle with an IPFS CID pointing to their DID document (a JSON-LD file stored off-chain). This anchors their decentralised identifier on-chain and emits a `DIDAnch` event.

### 2. Issuer anchors a verifiable credential

A trusted issuer (registered by the admin) calls `anchor_vc` with the subject's address and the SHA-256 hash of an off-chain VC JSON. The VC itself stays off-chain; only its hash is stored. After this call, `is_verified(subject)` returns `true`.

### 3. Feeder updates credit inputs

An off-chain indexer (the feeder) monitors the subject's on-chain activity and periodically calls `update_tx_stats` on credit-oracle to keep transaction inputs fresh. The live VC count comes from the cached `ActiveVCCount(Address)` inside identity-oracle via the cross-contract score path, so the feeder does not need to call the deprecated `set_vc_count` once an identity oracle is configured.

### 4. Lender records repayments

When a lender disburses a loan and the subject repays, the lender calls `record_repayment` on credit-oracle, flagging each repayment as on-time or late.

This is a deliberate v1 limitation: the contract currently accepts repayment data from any registered lender without verifying that the lender actually disbursed a loan to that subject. In other words, `record_repayment` is an attestation from a trusted lender, not proof of an existing loan relationship. A future version should add explicit loan-tracking state or signed disbursement/repayment attestations to close this gap.

### 5. Score is computed

Anyone (the subject, a lender, or an application) calls `compute_score(subject)`. The contract reads the three input components, runs the weighted formula, clamps the result to 300–850, persists a `ScoreRecord`, and appends a timestamped entry to the six-entry score history.

### 6. Consumer reads the score

A lender UI or the TypeScript SDK calls `get_score(subject)` to read the last computed `ScoreRecord` or `get_score_history(subject)` to read the recent progression. Both queries are read-only.

---

## Architecture Decision Records

### ADR-001 — `compute_score` requires no authorisation

**Status:** Accepted

**Context**

`compute_score(subject)` in `credit-oracle` writes a `ScoreRecord` to persistent
storage but requires no `require_auth()` call. During the initial security review
the absence of an auth check was flagged as potentially unintentional.

**Decision**

The open-call design is intentional. The function reads only data that has
already been submitted by trusted parties (feeders and lenders) and writes only
the subject's own score record. There is no way for an adversarial caller to
inflate, deflate, or corrupt a score beyond what the on-chain inputs support.
Keeping the function permissionless:

- allows lenders and applications to refresh a score without holding a subject
  signature,
- lets the off-chain feeder refresh scores in the same transaction as a data
  update, and
- treats score computation as a public utility rather than a privileged action.

**Consequences**

Successful recomputations are rate-limited per subject by the configured
`ComputeCooldownLedgers` value. The default interval is one ledger, which
prevents same-ledger timestamp grinding while preserving the open-call design.
The last successful computation ledger is stored as `LastComputed(Address)`, and
the contract admin can update the interval with
`set_compute_cooldown_ledgers` (between 1 and 86,400 ledgers).

---

### ADR-002 — Uniform `require_admin` helper across the original three contracts

**Status:** Accepted

**Context**

Prior to this change `identity-oracle`, `credit-oracle`, and `revocation-registry` used two different admin-auth styles:

- `propose_weights` called `stored_admin.require_auth()`
  directly after loading the admin from storage (implicit lookup).
- `register_feeder`, `register_lender`, `register_issuer` etc. required the
  caller to pass `admin` as an explicit parameter, then compared it against
  storage before calling `require_auth()` on the passed-in value.

The mixed styles made the auth model hard to reason about and audit.

**Decision**

Extract a private `fn require_admin(env: &Env) -> Address` in each contract.
The helper loads the stored admin, immediately calls `require_auth()` on it, and
returns the address. Every admin-gated function now calls `require_admin` first,
then (for the explicit-parameter variants) compares the returned address to the
caller-supplied `admin` to preserve the existing API surface.

**Consequences**

- A single read path for the admin address — easier to audit.
- `require_auth()` is always called on the *stored* admin, not on an
  unvalidated caller-supplied value.
- The public function signatures are unchanged; no SDK or script updates needed.

---

### ADR-003 — Governance weight changes respect credit-oracle timelock

**Status:** Accepted

**Context**

The governance contract can update credit-oracle scoring weights through a community vote. Initially, `Governance::execute` called `CreditOracleClient::update_weights()` directly, which immediately applied the new weights without any waiting period. This bypassed the credit-oracle's built-in timelock mechanism (`propose_weights` + `apply_weights`) designed to give the community time to react to weight changes.

**Decision**

Governance `execute` now calls `propose_weights` instead of `update_weights`. This queues the weight change in the credit-oracle's pending state with a 24-hour timelock (17,280 ledgers). A separate `apply_weights` function must be called after the timelock expires to finalize the change.

**Flow:**

1. **Proposal creation**: A proposer creates a governance proposal with new weights and a voting period.
2. **Voting**: Voters cast votes for or against during the voting period.
3. **Execution**: After the voting period ends and if quorum is met and votes_for > votes_against, `execute` calls `propose_weights` on credit-oracle, starting the timelock.
4. **Timelock period**: ~24 hours (17,280 ledgers) during which the community can review the pending weights.
5. **Application**: Anyone calls `apply_weights` to finalize the change after the timelock expires.

**Consequences**

- Weight changes require both voting period + timelock, providing ample time for community reaction.
- The `get_scoring_weights` function returns active weights; pending weights are available via `get_pending_weights`.
- Anyone can call `apply_weights` after the timelock expires, making the finalization permissionless.

---

## Event Indexing

For a detailed catalog of events emitted by the smart contracts and instructions on subscribing to them for off-chain sync, see the [Event Indexing Guide](event-indexing.md).
