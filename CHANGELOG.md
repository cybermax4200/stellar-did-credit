# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `governance`: admin-configurable anti-spam minimums for new proposals — `set_min_voting_period`/`get_min_voting_period`, `set_min_execution_delay`/`get_min_execution_delay`, and `set_min_proposer_weight`/`get_min_proposer_weight` (all default `0`/disabled, emitting `MinVotingPeriodUpdated`/`MinExecutionDelayUpdated`/`MinProposerWeightUpdated`); `create_proposal` rejects violations with `InvalidVotingPeriod`, the new `InvalidExecutionDelay` (23), or the new `InsufficientProposerWeight` (24) (#1348)
- `credit-oracle-types`: new `CreditOracleError::InvocationFailed` (26) for cross-contract invocation failures that are not typed credit-oracle errors; governance surfaces it as the new `GovernanceError::CreditOracleInvocationFailed` (25) (#1350)

- `identity-oracle`: `has_credential_type(subject, cred_type) -> bool`, `true` iff the subject has at least one active (non-revoked, including via the linked revocation registry) credential of that type; `false` for none, all revoked, or a deactivated identity (#1170)
- `revocation-registry`: `unpause(admin)` now takes the admin address (matching credit-oracle), requires that address to be the stored admin and to authorize (a multi-signature admin account is enforced by Soroban), and returns the new `NotPaused` error (code 11) instead of silently succeeding when the contract is not paused. **Breaking:** callers must pass the admin address; the SDK's `unpauseRevocationRegistry` does so, and its error map gains codes 9-11 (#1172)
- `credit-oracle`: `is_score_expired(subject, max_age_seconds) -> bool`, `true` if the subject has no score or the score is strictly older than `max_age_seconds` (a score exactly that old is still fresh) (#1175)
- `zk-circuit`: Groth16 Phase 2 ceremony tooling: `ceremony` binary (`init`, `contribute`, `beacon`, `verify`, `export`), publicly verifiable multi-party `delta` contributions with proofs of knowledge and a random beacon, transcript format, verification-key export as Rust arrays and JSON, and `docs/zk-trusted-setup.md`. Phase 1 is not implemented (`init` is a single-party stand-in), so the committed `vk_ceremony.*` and transcript are a single-operator rehearsal, not a production key. `generate_vk` now warns that its key is development-only (#1176)
- `revocation-registry`: added standard revocation reason codes for RFC 5280 / W3C revocations, including `revoke_with_reason`, `get_revocation_reason`, reason storage, and reason data in `Revoked` events (#1154)
- CI: run the ClamAV scan with the official image and its preloaded signatures, avoiding `freshclam` CDN failures on GitHub runners.
- `credit-oracle`: disputes now expire after a configurable review window. `DisputeRecord` stores `created_at_ledger`; `set_dispute_timeout_ledgers`/`get_dispute_timeout_ledgers` manage the window (default 172,800 ledgers, ≈ 10 days); anyone can call `expire_dispute` after the timeout to move a stale `Pending` dispute to `Expired`, clearing the pending lock so the subject can re-file. Emits `DsptExpr`. New errors `InvalidDisputeTimeout = 22` and `DisputeNotExpired = 23` (#1160)
- `credit-oracle`: added `batch_record_repayments(lender, entries)` for recording up to 50 positive repayment entries in one authorized call, with per-entry `Repay` events and validation before any storage updates (#1149)
- `identity-oracle`: implemented `get_issuers_paginated(env, start_index, limit)` returning bounded sub-slices of trusted issuers (enforcing `limit <= 50`), added `get_issuer_count(env)` total count helper, and retained `list_issuers(env)` bounded to the first 50 issuers as a deprecated compatibility entrypoint (#1164)
- `credit-oracle`: introduced `ProtocolMetrics` struct and `DataKey::ProtocolMetrics` storage key tracking cumulative volume scored, unique borrowers scored, and recorded repayments count; updated `compute_score` to accumulate volume and borrowers idempotently; added live view function `get_protocol_metrics(env)` (#1168)
- `zk-circuit`: score commitment is now a Poseidon hash over the BLS12-381 scalar field (width 10, 8 full + 60 partial rounds, one permutation) instead of a Pedersen-style linear combination; the in-circuit gadget uses 417 constraints (the score-circuit benchmark budget is raised from 8,500 to 9,000: 8,235 → 8,652 constraints). `zk-wasm` exposes `compute_score_commitment` and the SDK now uses it instead of an off-chain SHA-256, so the off-chain and in-circuit commitments match bit-for-bit. **Breaking:** circuit domain/`CIRCUIT_VERSION` bumped to 2, so proofs, verification keys and commitments must be regenerated (#1185)
- `zk-circuit` / `score-range-verifier`: multi-threshold tier proofs. New `ScoreTierCircuit` proves a committed score is in Bronze `[600,700)`, Silver `[700,800)` or Gold `[800,850]` without revealing it; the verifier gains `verify_score_tier`, `verify_tier_and_consume` (return the verified tier, `0` if none), `get_tier_thresholds`, `InvalidTierLevel = 7`, and a separate embedded VK. `generate_vk` takes `threshold|tier` (#1184)
- `zk-circuit`: adversarial test suite for the score circuit (score 599 vs threshold 600, out-of-range and wrapped scores, falsified commitments, per-field binding, corrupted/bit-flipped proofs, per-public-input binding, extreme witness values) plus `ScoreWitness::from_inputs`, a panic-free witness derivation (#1182)
- `zk-wasm`: Web Worker proof generation (`@stellar-did-credit/zk-wasm/worker`: `generateScoreProofAsync`, `generateTierProofAsync`, `computeScoreCommitmentAsync`, `terminateProofWorker`) with TypeScript declarations emitted on build, a web build in `pkg-web/`, and `examples/zk-worker-demo`. Invalid byte-length inputs now return errors instead of trapping (#1183)
- `identity-oracle`: added the read-only `is_paused()` function to query the contract pause state, returning `false` before `pause` has ever been called (#970)
- `identity-oracle`: added the read-only `get_admin()` function, returning the current administrator address or `None` before initialization (#972)
- `packages/cli` (`@stellar-did-credit/cli`): added an `upgrade` command group with `identity`, `credit`, and `revocation` subcommands to upgrade contract WASM bytecode in-place (admin only). Each takes `<admin-secret> <wasm-hash>`, validates that the hash is 64 hex characters (32 bytes), and supports `--dry-run` to simulate the upgrade without broadcasting. Contract upgrades are irreversible once confirmed on-chain (#963)
- Feeder: `/health` now includes `deadLetterCount` and `deadLetterSubjects`, refreshed after each polling cycle to reflect failures and recovery (#953).
- `packages/cli` (`@stellar-did-credit/cli`): added `cooldown` command to view compute score cooldown in ledgers and approximate wall-clock time from the credit-oracle with formatted table output and `--json` support (#949)
- `packages/cli` (`@stellar-did-credit/cli`): added `recency-decay` command to view recency decay configuration (`enabled`, `decay_bps_per_day`, `min_recency_bps`) from the credit-oracle with formatted table output and `--json` support (#948)
- `packages/cli` (`@stellar-did-credit/cli`): added `vc-type-weight` command group with `get`, `list`, and `set` subcommands to view and configure credential type scoring weights from the credit-oracle with formatted table output and `--json` support (#950)
- TypeScript SDK: pause, unpause, and upgrade helpers for contracts (#701)
- TypeScript SDK (`@stellar-did-credit/sdk`): added polling subscriptions for `VCAnch`, `Score`, and `Revoked` events with typed callbacks and unsubscribe support (#502)
- TypeScript SDK (`@stellar-did-credit/sdk`): `revokeVC(issuerKeypair, vcHash)` now submits issuer-signed revocations through the revocation registry, validates 32-byte hashes and registry configuration with typed `SDKError` codes, and polls pending transactions with configurable confirmation timeouts. The issuer example can demonstrate the flow with `--revoke` (#499)
- `governance`: `cancel_proposal(canceller, proposal_id)` — replaces the previous no-op `cancel()` stub with a real on-chain cancellation function. Only the original proposer or the contract admin may cancel; any other caller receives `NotAuthorized`. Cancelled proposals cannot be executed (`ProposalAlreadyCancelled` is returned on any `execute` attempt). Emits a `PropCanc` event with `(proposal_id)` as topics and the canceller address as data. Votes already cast are preserved in storage but have no effect — registered voter weight is not consumed globally and remains available for other proposals. `GovernanceProposal` struct gains a `cancelled: bool` field and a `proposer: Address` field. New `ProposalAlreadyCancelled = 14` error variant added. New `DataKey::Proposer(u64)` persistent storage key stores the proposer address at creation time. Integration tests: `test_cancel_proposal_create_cancel_execute_fails`, `test_admin_can_cancel_proposal`, `test_unauthorized_cancel_is_rejected`, `test_double_cancel_is_rejected` (#issue)

- `credit-oracle`: on-chain dispute mechanism for score inputs. Subjects can call `flag_score_input(subject, input_key, reason)` to flag a `tx_stats`, `repayment`, or `vc_count` input as incorrect; admins resolve disputes via `resolve_dispute(subject, input_key, accepted)`. Anti-griefing enforced: only one `Pending` dispute per `(subject, input_key)` pair at a time. Emits `DsptFild`, `DsptRslv`, and `DsptRjct` events for off-chain feeder indexing. Read helpers: `get_dispute` and `list_disputes`. Dispute records stored with 30-day TTL (#244)
- `packages/cli` (`@stellar-did-credit/cli`): new command-line interface with four commands — `anchor-did` (stores a DID document CID on-chain), `get-score` (reads a credit score with formatted table or JSON output), `verify-vc` (checks whether a VC hash is valid and non-revoked), and `compute-score` (submits a score computation transaction and returns the result). Reads contract IDs from environment variables, a `stellar-did-config.json` file, or `deployments.testnet.json`-style config. Built on `commander` with `--help` for every command (#161)

### Fixed

- `governance`: checked/saturating arithmetic in `execute`, `create_proposal`, and voter weight updates (`VoteTallyOverflow`/`InvalidVotingPeriod` instead of panics) (#1346); `get_available_vote_weight` clamps at zero and relative quorum uses ceiling division, rejecting zero registered weight with `InvalidQuorum` (#1347)
- `credit-oracle-types`: `ScoringWeights::is_valid` uses checked addition so overflow inputs return `false` instead of panicking, and `CreditOracleClient::apply_weights` preserves typed errors instead of masking unknown failures as `NoPendingWeights` (#1350)

- `identity-oracle`: reject issuer registration, deregistration, migration, and identity reactivation while paused, and require issuers to be registered before adding delegates (#1336)

- `governance`: prevent proposal execution while credit-oracle weights are under an active timelock; allow execution after the timelock expires (#1169)
- SDK: restore the missing `IssuerTier` result type used by `listIssuerTiers` (#1071).
- CLI: restore missing issuer-tier formatting helpers for `get`, `list`, and `set` commands (#1071).
- `packages/cli` (`@stellar-did-credit/cli`): handle unscored subjects in `get-score` command by printing a helpful message and outputting `{ "score": null }` in JSON mode (#700)
- TypeScript SDK (`@stellar-did-credit/sdk`): `anchorDID`, `issueVC`,
  `revokeVC`, and `computeScore` now retry transient transaction submissions
  with exponential backoff and wait for final transaction status. Confirmation
  respects `ProtocolConfig.timeoutSeconds` and reports timeouts as `SDKError`
  with code `TRANSACTION_TIMEOUT` (#501)
- SDK (`@stellar-did-credit/sdk`): removed duplicate `revokeVC` method that referenced undefined helpers; added missing `SorobanRpc.Server` instance property to the class constructor; fixed `computeScore` to use the class-level server and inline helpers; resolved type error in `waitForTransactionConfirmation` where `GetTransactionStatus` union was compared against string literals (#161)
- `credit-oracle`: `record_repayment` now records the public `amount` parameter in `RepaymentRecord.total_repaid` and includes capped repayment volume in the repayment score component (#221)
- `credit-oracle`: `set_identity_oracle` now emits `IdOSet` with the new identity-oracle address (replaces `IdOracle`); documented in `docs/event-indexing.md` (#670)

### Added

- `identity-oracle` and `credit-oracle`: aggregate protocol-level counters stored in instance storage for on-chain operational metrics. Each contract exposes a `get_protocol_stats()` getter that returns a struct with counters updated on every write operation. Identity-oracle tracks `total_dids_anchored`, `total_vcs_anchored`, and `total_vcs_revoked`. Credit-oracle tracks `total_subjects_scored` and `total_repayments_recorded`. Unit tests verify counters increment correctly and do not double-count deduplicated operations (#256)
- `identity-oracle`: `get_did_document(subject)` — read-only function that returns the anchored DID document CID for a subject, or `None` if no DID is anchored (#229)
- TypeScript SDK (`@stellar-did-credit/sdk`): `getDIDDocument(subjectAddress)` — fetches the anchored DID document CID from identity-oracle, returning `null` if not set (#229)
- `credit-oracle`: `ScoreRecord` now includes `stale: bool` — `get_score` computes staleness at read time by comparing `computed_at_ledger` against the current ledger sequence; a score is stale when the ledger delta exceeds `STALE_LEDGER_AGE` (~30 days at 5-second ledgers). `compute_score` always writes `stale = false` for freshly computed scores (#241)
- SDK: `ScoreRecord.stale` field added to the TypeScript type and parser (#241)
- `docs/scoring-spec.md`: updated stale-score section to explain the `stale` flag and how consumers should interpret freshness (#241)
- `docs/zk-proof-design.md`: updated commitment preimage and witness tables to include `stale` (#241)

### Added

- `cargo doc --workspace` now generates complete Rust API docs with no warnings; all public items across `credit-oracle`, `identity-oracle`, `revocation-registry`, and `governance` have `///` doc comments (#266)
- `typedoc` generates TypeScript API docs from JSDoc comments in `packages/sdk/src/index.ts`; added `typedoc` as a dev dependency and a `docs` script to the SDK package (#266)
- Root `package.json` exposes a `docs` script that regenerates both Rust and TypeScript API docs in one command (#266)
- `typedoc.json` workspace-level TypeDoc configuration file (#266)
- CI `docs` job: runs `cargo doc --workspace --no-deps` with `RUSTDOCFLAGS="-D warnings"` and `typedoc` to catch doc regressions on every PR (#266)
- `identity-oracle`: `migrate()` — admin-gated function to upgrade the contract storage layout version (#255)
- `credit-oracle`: `migrate(subjects)` — admin-gated function to migrate historical user repayment records to version 2 storage layout (#255)
- `credit-oracle`: `StorageVersion` instance storage key to version-gate storage layout decoding and compatibility (#255)
- `credit-oracle`: `RepaymentRecordV1` struct to decode legacy repayment records during migration (#255)
- `credit-oracle`: `test_storage_migration_flow` integration test to verify the upgrade and migration process (#255)

### Changed

- `identity-oracle`: `deregister_issuer` no longer rebuilds the full `IssuersIndex` vector on every call. `TrustedIssuer(Address)` is now a tombstone flag (`true` while trusted, `false` once deregistered, absent if never registered) instead of being removed on deregistration; `IssuersIndex` becomes an append-only record of every address ever registered. Deregistration is now a single storage write instead of an O(n) scan + rewrite. `list_issuers()` keeps its public signature and still returns only currently-registered issuers, now by filtering `IssuersIndex` against each entry's `TrustedIssuer` flag. No storage migration is required — both storage keys keep their original value types (#224)
- TypeScript SDK (`@stellar-did-credit/sdk`): reuse a single `SorobanRpc.Server` instance created in the constructor instead of creating a new server on every method call (#231)
- `credit-oracle`: `RepaymentRecord` struct layout modified to add `total_repaid` field (#255)
- `credit-oracle`: `deregister_feeder` and `deregister_lender` no longer rebuild `FeedersIndex`/`LendersIndex` on every call (issue #668). `TrustedFeeder(Address)`/`TrustedLender(Address)` are now tombstone flags (`true` while trusted, `false` once deregistered, absent if never registered) instead of being removed on deregistration; `FeedersIndex`/`LendersIndex` become append-only records of every address ever registered, so deregistration is a single storage write instead of an O(n) scan + rewrite. `list_feeders()` and `list_lenders()` keep their signatures and still return only currently-registered addresses, now by filtering each index against its flag. Feeder/lender authorization checks (`update_tx_stats`, `set_vc_count`, `anchor_vc`, `record_repayment`) read the flag value rather than key presence so a deregistered address can no longer write. Registration only appends an address that is not already in the index, so deregister → re-register never duplicates entries. Documented `list_feeders`/`list_lenders` in the README function table. No storage migration is required (#668)

### Added

- `credit-oracle`: `compute_score` now emits a `Score` event with topic `Symbol("Score")` and data `(subject, score)` on every successful score computation (#223)
- `credit-oracle`: `set_identity_oracle(admin, identity_oracle_id)` — admin-gated function that stores the identity-oracle contract ID for live VC count lookups (#176)
- `credit-oracle`: cross-contract `compute_score` now calls `get_active_vc_count` on identity-oracle (excluding revoked VCs) when `IdentityOracleId` is configured, falling back to the cached `VcCount` otherwise (#176)
- Integration test `test_cross_contract_score_not_inflated_after_revocation` verifies that revoking VCs via identity-oracle immediately lowers the credit score when the cross-contract path is active (#176)
- TypeScript SDK (`@stellar-did-credit/sdk`): exported contract struct types `TxStats`, `ScoringWeights`, `RepaymentRecord`, and `VCRecord` (previously only `ScoreRecord` and `ProtocolConfig` were exported), with JSDoc Soroban-type annotations, export/structural tests, and a new "Types" section in the SDK README (#20)

### Deprecated

- `credit-oracle`: `set_vc_count(feeder, subject, count)` is deprecated; use `set_identity_oracle` + `compute_score` for live cross-contract VC count resolution instead (#176)

## [0.1.0] - 2026-06-24

### Added

- `identity-oracle` contract: DID anchoring (`anchor_did`), VC hash registry (`anchor_vc`, `verify_vc`, `get_vc_count`, `is_verified`), VC revocation (`mark_vc_revoked`), issuer management (`register_issuer`)
- `credit-oracle` contract: credit score computation (`compute_score`, `get_score`), transaction stats ingestion (`update_tx_stats`), repayment recording (`record_repayment`), configurable scoring weights (`update_weights`), feeder/lender registration
- `revocation-registry` contract: single and batch VC revocation (`revoke`, `batch_revoke`, `is_revoked`)
- Composite scoring formula (300–850) with default weights: VC 40%, transaction volume 30%, repayment history 30%
- Cross-contract integration test suite (21 tests)
- TypeScript SDK (`@stellar-did-credit/sdk`): `getScore` method
- Testnet deployment of all three contracts
- Deployment script (`scripts/deploy.sh`)
- Docs: architecture, DID method spec, scoring spec

[Unreleased]: https://github.com/cybermax4200/stellar-did-credit/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/cybermax4200/stellar-did-credit/releases/tag/v0.1.0
