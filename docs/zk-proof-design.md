# ZK Proof Layer Design (Phase 4)

This document defines the zero-knowledge proof layer for **selective score disclosure** in stellar-did-credit. Phase 4 lets a subject prove statements such as "my credit score is above 650" to a lender without revealing the exact score, underlying VC count, transaction volume, or repayment rate.

**Status:** Implemented circuit and Soroban verifier (circuit version 3). The threshold and tier verification keys currently embedded in `score-range-verifier` are development fixed-seed keys; a trusted setup ceremony and production key replacement are still required before mainnet.

**Related specs:** [ZK Circuit Specification](zk-spec.md) · [Scoring Specification](scoring-spec.md) · [Trusted Setup](zk-trusted-setup.md) · [Architecture Overview](architecture.md)

---

## Goals and non-goals

### Goals

- Prove **range statements** on the credit score (e.g. `score > threshold`, `score ∈ [600, 700]`).
- Bind proofs to a **specific subject address** and to a **specific credit-oracle state** so they cannot be replayed across users or stale ledger snapshots.
- Verify proofs **on-chain** via a dedicated Soroban verifier contract that returns `bool`.
- Keep the prover **WASM-friendly** so proof generation can run in browsers, mobile wallets, or server-side workers.

### Non-goals (Phase 4 v1)

- Hiding the subject's Stellar address from the verifier (the lender knows who is applying).
- Proving properties of individual VCs or off-chain credential contents (only the aggregated score path).
- Replacing `get_score` — the ZK layer is additive; permissionless score reads remain available unless the subject opts into a privacy-preserving flow.

---

## Proof statement

The primary statement Phase 4 targets:

> **Statement S(threshold, subject, snapshot):**
> I know a witness `w` such that:
>
> 1. `score = f(w)` where `f` is the deterministic scoring function defined in [scoring-spec.md](scoring-spec.md) and specified for the circuit in [zk-spec.md](zk-spec.md).
> 2. `score > threshold` (generalized to range proofs below).
> 3. `score` was computed from inputs whose committed record matches the public `(credit_oracle_id, subject, score_commitment, snapshot_ledger)` binding.
> 4. The witness `w` includes the private fields of a valid `ScoreRecord`, the raw scoring inputs, the active scoring weights, the recency-decay configuration, and the commitment blinding factor.
>
> The tier-band variant, `ScoreTierCircuit`, replaces `score > threshold` with membership in the requested Bronze, Silver, or Gold band and uses the same committed score record and eight-element public-input layout.

### Formal witness and public inputs

**Private witness (prover-only):**

| Group | Fields | Role |
| ----- | ------ | ---- |
| `ScoreRecord` fields | `score`, `vc_count`, `tx_volume_30d`, `avg_counterparties`, `repayment_rate`, `last_updated`, `computed_at_ledger`, `stale` | Private record opened by `score_commitment` |
| Freshness fields | `score_timestamp` | Constrained equal to `last_updated` and checked against verifier time |
| Raw scoring inputs | `vc_points`, `on_time_count`, `total_count`, `total_repaid`, `decay_floor_score` | Inputs required to re-derive the score in-circuit |
| Scoring weights | `vc_weight`, `tx_weight`, `repayment_weight` | Active weights, constrained to sum to 100 and committed in `score_commitment` |
| Derived values | `base_score`, `vc_score`, `volume_score`, `counterparty_bonus`, `tx_score`, `repayment_rate_score`, `repayment_volume_score`, `repay_score`, `repay_rem`, `composite`, division quotients, `total_count_is_zero`, `total_count_inv` | Constrained intermediate values used by the scoring gadget |
| Commitment randomness | `blinding` | BLS12-381 scalar field element `Fr` |

**Public inputs (verifier-visible):**

| Position | Threshold circuit | Tier circuit | Type | Role |
| -------- | ----------------- | ------------ | ---- | ---- |
| 0 | `threshold` | `tier_level` | `u32` | Minimum score to exceed, or tier level `1..=3` |
| 1 | `subject` | `subject` | `Address` | Stellar account whose score is attested |
| 2 | `credit_oracle_id` | `credit_oracle_id` | `Address` | Source contract whose state is referenced |
| 3 | `score_commitment` | `score_commitment` | `BytesN<32>` | Poseidon commitment to the private score fields |
| 4 | `snapshot_ledger` | `snapshot_ledger` | `u32` | Ledger sequence when the score was computed |
| 5 | `domain_separator` | `domain_separator` | `BytesN<32>` | Protocol and circuit-version binding |
| 6 | `current_timestamp` | `current_timestamp` | `u64` | Verifier timestamp in seconds |
| 7 | `max_validity_window` | `max_validity_window` | `u64` | Maximum permitted score age in seconds |

The exact scoring formula, integer-division semantics, clamping, no-history handling, and decay-floor rules are specified in [zk-spec.md §4](zk-spec.md#4-constraints) and implemented from [scoring-spec.md](scoring-spec.md). The circuit enforces that formula together with:

- `vc_weight + tx_weight + repayment_weight == 100`.
- `score > threshold` for the threshold circuit, or the selected tier band for `ScoreTierCircuit`.
- `score_timestamp == last_updated`, `stale == false`, `score_timestamp <= current_timestamp`, and `current_timestamp - score_timestamp <= max_validity_window`.
- `score_commitment == Poseidon(domain_tag, score, vc_count, tx_volume_30d, avg_counterparties, repayment_rate, last_updated, computed_at_ledger, stale, vc_weight, tx_weight, repayment_weight, blinding)`.

The on-chain verifier checks the SNARK **and** that public inputs match the invocation arguments. Binding `subject`, `credit_oracle_id`, `snapshot_ledger`, `domain_separator`, and freshness inputs into the proof prevents reuse across accounts, deployments, or stale snapshots.

> **Soundness note:** `avg_counterparties` is part of the commitment preimage, not an unconstrained witness input, so a prover cannot inflate `counterparty_bonus` without breaking the commitment opening. Circuit v3 also commits the three scoring weights and enforces that they sum to 100, closing the earlier gap where uncommitted weights could inflate the proven score. `vc_score`, `tx_score`, and `repay_score` are pinned to committed fields and scoring inputs by the circuit formula.

### Extended statements (future)

| Statement | Example use case |
| --------- | ---------------- |
| Range | `600 ≤ score ≤ 700` for tiered loan products |
| Equality | `score == 712` for audit disputes (subject opts in) |
| Component bound | `repayment_rate ≥ 8000` without revealing score |
| Freshness | `last_updated ≥ T` or `computed_at_ledger ≥ L` combined with score range |

---

## Threat model

### Assets

- **Score privacy:** exact score and decomposed inputs (`vc_count`, `tx_volume_30d`, `repayment_rate`).
- **Proof integrity:** lenders must not accept forged or replayed proofs.
- **Protocol reputation:** bogus proofs must not bypass lending policy.

### Actors

| Actor | Capability |
| ----- | ---------- |
| Subject (prover) | Knows full witness; wants to prove only a predicate |
| Lender (verifier) | Sees public inputs + proof; must accept valid statements only |
| Adversary | May replay proofs, tamper with public inputs, or submit proofs for others' scores |
| Feeder / lender (protocol) | Controls on-chain inputs; assumed honest for scoring inputs already stored |

### Threats and mitigations

| Threat | Impact | Mitigation |
| ------ | ------ | ---------- |
| **Proof replay** | Adversary re-submits a valid proof in a different context | Bind `domain_separator`, `subject`, `credit_oracle_id`, and optional nonce/challenge in public inputs; lender stores consumed proof hashes |
| **Stale snapshot** | Subject proves an old high score after score drops | The circuit binds `current_timestamp` and `max_validity_window` to `score_timestamp`/`last_updated`; lenders also enforce their own freshness policy and may reject old `snapshot_ledger` values |
| **Wrong subject** | Proof for Alice used by Bob | `subject` is a public input hashed into the circuit |
| **Score inflation in circuit** | Prover fakes `score` without valid inputs | Circuit re-implements `f` from [scoring-spec.md](scoring-spec.md); commitment opens to consistent witness |
| **On-chain / off-chain drift** | Circuit formula differs from deployed `compute_score` | Version `domain_separator` per scoring-spec revision; integration tests against contract snapshots |
| **Trusted setup compromise** (Groth16) | Forged proofs for that circuit | Replace the development keys with an audited multi-party ceremony; publish the transcript and `vk_hash`; consider PLONK for an updatable SRS |
| **Verifier DoS** | Large proofs exhaust Soroban budget | Fixed 384-byte uncompressed proof encoding; gas benchmarks before mainnet; reject malformed lengths early |

### Trust assumptions

1. The **credit-oracle contract** correctly stores inputs used by feeders and lenders (existing protocol assumption).
2. The **verifier contract** embeds the correct threshold and tier verification keys for the deployed circuit version. The current development keys must be replaced through the documented trusted setup before mainnet.
3. The **prover** obtains witness data honestly (typically by reading their own on-chain `ScoreRecord` and inputs after calling `compute_score`).
4. Phase 4 v1 does **not** prove that `compute_score` was called on-chain — only that the witness is consistent with the public scoring formula and freshness window. Optional Phase 4b can add a Merkle inclusion proof against on-chain storage.

---

## Commitment scheme for `ScoreRecord`

A hiding commitment lets the prover demonstrate range relations on `score` without revealing other fields.

### Implemented: Poseidon hash commitment (BLS12-381 `Fr`)

`score_commitment` is a fixed-length Poseidon hash over the BLS12-381 scalar field `Fr` (circuit version 3):

```text
state0 = [ DOMAIN_TAG, score, vc_count, tx_volume_30d, avg_counterparties,
           repayment_rate, last_updated, computed_at_ledger, stale,
           vc_weight, tx_weight, repayment_weight, blinding ]
C      = Poseidon-permutation(state0)[1]
```

The preimage contains 11 committed score fields plus the blinding factor (12 rate inputs). The domain tag occupies the capacity element, so the state width is 13 and one permutation is sufficient.

| Parameter | Value |
| --------- | ----- |
| Field | BLS12-381 scalar field `Fr` (255-bit) |
| State width `t` | 13 (rate 12, capacity 1) |
| S-box | `x^5` |
| Full rounds `R_F` | 8 (4 + 4) |
| Partial rounds `R_P` | 60 |
| Domain tag | ASCII `sdc::score-commit::v3` in the capacity element |
| Output | State element 1, encoded as 32-byte big-endian |

`avg_counterparties` is included so `counterparty_bonus` is bound to on-chain `TxStats` data rather than left as a free witness value. Circuit v3 also commits `vc_weight`, `tx_weight`, and `repayment_weight`; the circuit enforces that the weights sum to 100. The same permutation is used by the native prover, the R1CS gadget, the WASM helper, and the SDK, and the in-circuit cost is about 492 constraints. Full parameter and cross-check details live in [zk-spec.md §4a](zk-spec.md#4a-commitment-poseidon).

### Alternative: Merkle leaf commitment

For Phase 4b **on-chain state binding**, store `H(ScoreRecord)` as a leaf in a sparse Merkle tree keyed by `subject`. The circuit proves:

1. Merkle inclusion of leaf under `score_commitment_root` published by credit-oracle or a registry contract.
2. Range relation on the opened `score`.

This adds a contract change but removes the need to trust off-chain witness sourcing.

#### Merkle membership gadget (depth 20) — implemented

Research Q1 is addressed by the depth-20 membership gadget in
`zk/circuit/src/merkle.rs`. It wires the anchored Merkle `root` in as the only
**public input**, while the `leaf` and the 20-level authentication path
(`siblings` hashes + `is_right` direction bits) stay **private witness** inputs.
Each level orders its children with a constant-time `conditionally_select` on
the private direction bit and applies one Poseidon two-to-one compression
(rate 2, capacity 1, Cauchy MDS, 8 full + 56 partial rounds), so a depth-20
proof costs 20 Poseidon permutations.

| Component | Constraint count |
| --------- | ---------------- |
| 20 × Poseidon two-to-one compression (incl. child ordering) | 4,800 |
| Leaf + path witness allocation and root equality | 1 |
| **Total (depth 20, measured)** | **4,801** |
| **Budget asserted in tests (`MERKLE_CONSTRAINT_BUDGET`)** | **8,000** |

The count is pinned by `merkle::tests::constraint_budget`, which asserts the
synthesized constraint system stays within `MERKLE_CONSTRAINT_BUDGET`. The
budget carries ~66% headroom so the assertion remains stable across
`ark-r1cs-std` patch releases while still catching accidental circuit
duplication. Depth scales linearly: each extra level adds one Poseidon
permutation (~240 constraints). As with the score circuit, the gadget runs
off-chain in WASM, so the constraint count affects proof-generation time, not
on-chain verification cost (a single BLS12-381 pairing check via CAP-0059).

### Field encoding notes

| Rust / Soroban type | Circuit encoding |
| ------------------- | ---------------- |
| `u32` | 32-bit integer in the BLS12-381 scalar field `Fr`; range-checked where required |
| `i128` (`tx_volume_30d`, `total_repaid`) | Clamped to a non-negative `u64` in-circuit before field encoding |
| `u32` (`avg_counterparties`) | 32-bit integer in `Fr`; used by the in-circuit bonus division |
| `Address` | SHA-256 hash of the address XDR encoding, mapped into `Fr` |
| `u64` (`last_updated`, `score_timestamp`, `current_timestamp`, `max_validity_window`) | 64-bit integer in `Fr` |
| `u32` (`computed_at_ledger`, `snapshot_ledger`) | 32-bit integer in `Fr` |
| `bool` (`stale`) | `0` or `1` |
| `Fr` (`blinding`) | Canonical BLS12-381 scalar field element |

Public inputs are passed to the verifier as 32-byte big-endian field elements: integers are left-padded, and each `Address` is hashed with SHA-256 over its XDR encoding. All arithmetic in the circuit uses **integer division semantics** matching the contract (see [scoring-spec.md](scoring-spec.md)).

---

## Proving systems compatible with WASM

Phase 4 provers run off-chain in browsers or Node.js. On-chain verification runs in Soroban. The table below compares candidate stacks.

| System | Prover (WASM) | Verifier on Soroban | Proof size | Setup | Maturity on Stellar |
| ------ | ------------- | ------------------- | ---------- | ----- | ------------------- |
| **Groth16** (arkworks) | ✅ `zk/circuit` + `packages/zk-wasm` | ✅ [CAP-0059 BLS12-381 host fn](https://github.com/stellar/stellar-protocol/blob/master/core/cap-0059.md); implemented in `score-range-verifier` | **384 bytes** uncompressed (`A \|\| B \|\| C`) | Per-circuit trusted setup | **Implemented; production ceremony pending** |
| **PLONK** (halo2) | ✅ halo2 WASM builds | ⚠️ No native PLONK host fn; verify in contract bytecode or wrap Groth16 wrapper | ~1–2 KB | Universal SRS (updatable) | Research path — prover OK, verifier costly |
| **SP1 zkVM** (RISC Zero) | ✅ x86/RISC-V → STARK → Groth16 wrap | ✅ If wrapped to Groth16/BLS12-381 | Variable | Shared STARK setup + Groth16 layer | Good for **rapid prototyping** — prove Rust scoring code verbatim, wrap for chain |
| **Noir** | ✅ `@noir-lang/noir_js` | ⚠️ Export to Groth16 backend for Soroban | Depends on backend | Backend-dependent | Ergonomic DSL; still needs Groth16 export for Stellar |
| **Bulletproofs** | ✅ dalek-cryptography | ❌ Too expensive to verify on-chain for full range proofs | ~600+ bytes | Transparent | Better for single-value range proofs off-chain; not recommended as primary on-chain verifier |

### Recommendation

**Implemented path:** The circuits are written in **arkworks-rs** (Rust), compiled to WASM in `packages/zk-wasm`, and verified by `contracts/score-range-verifier` through Stellar's BLS12-381 pairing host functions (CAP-0059). Threshold and tier proofs use separate verification keys and both produce 384-byte uncompressed proofs.

**Prototyping path:** Re-implement `compute_score` in SP1 or RISC Zero guest, prove execution correctness, compress to Groth16 for deployment. Useful to validate the scoring logic before optimizing constraint count.

**Defer:** Pure halo2/PLONK on-chain verification until the relevant verifier primitives are standardized on Soroban or until budget benchmarks show inline verification is affordable.

---

## Architecture

```mermaid
sequenceDiagram
    participant Subject
    participant Prover as Prover (WASM)
    participant CreditOracle as credit-oracle
    participant Verifier as score-range-verifier
    participant Lender

    Subject->>CreditOracle: compute_score(subject)
    CreditOracle-->>Subject: ScoreRecord (via get_score)
    Subject->>Prover: witness + threshold/tier + freshness inputs
    Prover-->>Subject: 384-byte Groth16 proof + 8 public inputs
    Subject->>Lender: proof bundle (off-chain)
    Lender->>Verifier: verify_score_range or verify_score_tier
    Verifier-->>Lender: bool or verified tier
    Lender->>Lender: lending decision
```

### Component split (policy-and-proof pattern)

| Component | Responsibility |
| --------- | -------------- |
| `score-range-verifier` (implemented Soroban contract) | Threshold and tier Groth16 verification, replay protection via `verify_and_consume`, and tier-threshold reads |
| `credit-oracle` (existing contract) | Source of truth for scores, transaction stats, repayments, weights, and recency-decay configuration |
| `zk/circuit` | arkworks threshold and tier circuits, Poseidon commitment, and separate depth-20 Merkle gadget |
| `packages/zk-wasm` | WASM prover and Web Worker wrappers for proof generation and commitment computation |
| `packages/sdk` | Witness collection, proof generation, verification helpers, and event subscriptions |
| `packages/cli` | `stellar-did prove-score` command for generating and submitting threshold proofs |
| Lender policy layer | Calls or simulates the verifier and enforces its own freshness and replay policy |

---

## Soroban verifier contract API

The verifier is implemented in `contracts/score-range-verifier` using Stellar CAP-0059 BLS12-381 host functions. Its public ABI is:

```rust
pub const PROOF_SIZE: u32 = 384;       // A (G1, 96) || B (G2, 192) || C (G1, 96)
pub const NUM_PUBLIC_INPUTS: u32 = 8;
pub const CIRCUIT_VERSION: u32 = 3;
pub const TIER_THRESHOLDS: [u32; 3] = [600, 700, 800];
pub const NO_TIER: u32 = 0;

#[contracttype]
pub struct ScoreRangePublicInputs {
    pub threshold: u32,
    pub subject: Address,
    pub credit_oracle_id: Address,
    pub score_commitment: BytesN<32>,
    pub snapshot_ledger: u32,
    pub domain_separator: BytesN<32>,
    pub current_timestamp: u64,
    pub max_validity_window: u64,
}

// ScoreTierPublicInputs has the same eight-field shape with tier_level in place of threshold.

impl ScoreRangeVerifier {
    pub fn initialize(
        env: Env,
        admin: Address,
        vk_hash: BytesN<32>,
        circuit_version: u32,
    ) -> Result<(), VerifierError>;

    pub fn verify_score_range(
        env: Env,
        proof: Bytes,
        public_inputs: ScoreRangePublicInputs,
    ) -> bool;

    pub fn verify_and_consume(
        env: Env,
        consumer: Address,
        proof: Bytes,
        public_inputs: ScoreRangePublicInputs,
        nonce: BytesN<32>,
    ) -> Result<bool, VerifierError>;

    pub fn verify_score_tier(
        env: Env,
        proof: Bytes,
        public_inputs: ScoreTierPublicInputs,
    ) -> u32;

    pub fn verify_tier_and_consume(
        env: Env,
        consumer: Address,
        proof: Bytes,
        public_inputs: ScoreTierPublicInputs,
        nonce: BytesN<32>,
    ) -> Result<u32, VerifierError>;

    pub fn get_tier_thresholds(env: Env) -> Vec<u32>;
    pub fn get_vk_hash(env: Env) -> Option<BytesN<32>>;
    pub fn get_circuit_version(env: Env) -> Option<u32>;
    pub fn get_admin(env: Env) -> Option<Address>;
}
```

`initialize` stores the admin, verification-key hash, and circuit version, and emits an `Init` event with `(admin, vk_hash, circuit_version)`. `verify_score_range` returns `true` only for a valid threshold proof whose public inputs match the invocation and whose stored circuit version equals `CIRCUIT_VERSION`; it does not mutate state. `verify_and_consume` adds `consumer.require_auth()`, hashes the proof, public inputs, and nonce, rejects already-consumed proofs, and records successful proofs for replay protection. The tier methods use the same pattern and return the verified tier (`1..=3`) or `NO_TIER` (`0`) when verification fails.

### Integration notes

- The contract embeds separate threshold and tier verification keys. The currently embedded keys are fixed-seed development keys from `generate_vk`; they must be replaced with ceremony output from [zk-trusted-setup.md](zk-trusted-setup.md) before mainnet.
- `vk_hash` is stored for auditability and `CIRCUIT_VERSION` must match the circuit domain separators (`stellar-did-credit::score-gt-threshold::v3` and `stellar-did-credit::score-tier-band::v3`).
- Proofs must be exactly 384 bytes. Malformed lengths are rejected before pairing verification.
- Lenders may simulate `verify_score_range` or `verify_score_tier` for read-only checks, or call the corresponding `*_and_consume` method when they need on-chain replay protection.
- Benchmark verification against Soroban resource limits on testnet before mainnet deployment.

---

## Off-chain prover workflow

1. Subject (or wallet) calls `compute_score` on credit-oracle.
2. Prover reads `get_score(subject)`, raw `TxStats`, `RepaymentRecord`, active scoring weights, recency-decay configuration, and the resolved `vc_points` needed by the circuit.
3. Prover constructs the witness and the eight public inputs for the chosen threshold or tier, including the verifier's `current_timestamp` and `max_validity_window`.
4. The WASM prover in `packages/zk-wasm` generates the 384-byte Groth16 proof and Poseidon `score_commitment`.
5. Subject sends `{ proof, public_inputs, circuit_version }` to the lender via API or QR.
6. The lender simulates `verify_score_range` or `verify_score_tier` on Stellar RPC, or submits a stateful `*_and_consume` call when replay protection is required.

### Proof bundle serialization (JSON)

```json
{
  "circuit_version": 3,
  "proof": "<base64 384 bytes>",
  "public_inputs": {
    "threshold": 650,
    "subject": "G...",
    "credit_oracle_id": "C...",
    "score_commitment": "<hex 32 bytes>",
    "snapshot_ledger": 1234567,
    "domain_separator": "<hex 32 bytes>",
    "current_timestamp": 1700000000,
    "max_validity_window": 3600
  }
}
```

For a tier proof, replace `threshold` with `tier_level` (`1` Bronze, `2` Silver, or `3` Gold) and use the tier circuit's domain separator.

---

## Open research questions

1. **On-chain vs off-chain witness:** Is proving formula consistency sufficient for lenders, or is a Merkle proof against `Score(Address)` storage required?
2. **Proof delegation:** Can a subject delegate proof generation to a mobile wallet without exporting raw score data to a third-party server?
3. **Selective component disclosure:** Do lenders need component-level predicates (`repay_score > 80`) in addition to full-score thresholds and tiers?
4. **Ceremony operations:** Who runs the Groth16 trusted setup, and how is the resulting `vk_hash` approved and published?
5. **Revocation interaction:** If a VC is revoked after proof generation, should lender policy re-check `is_verified` separately?
6. **End-to-end coverage:** Which testnet flows should gate mainnet beyond the current unit and contract tests, including proof replay rejection and SDK freshness inputs?

---

## Library and tooling options

| Library / tool | Language | Use in Phase 4 | Notes |
| -------------- | -------- | -------------- | ----- |
| [ark-groth16](https://github.com/arkworks-rs/groth16) | Rust | Circuit + prover + vk generation | Implemented in `zk/circuit`; WASM via `wasm-pack` |
| [circom + snarkjs](https://github.com/iden3/snarkjs) | Circom / JS | Circuit authoring; browser prover | Mature ecosystem; export vk for Soroban |
| [halo2](https://github.com/privacy-scaling-explorations/halo2) | Rust | PLONK prover (WASM) | Defer on-chain PLONK verify |
| [SP1 / RISC Zero](https://github.com/succinctlabs/sp1) | Rust | zkVM prototype of scoring | Wrap STARK proof to Groth16 for chain |
| [Noir](https://noir-lang.org/) | Noir | DSL for predicates | Compile to Groth16 backend for Stellar |
| [soroban-sdk BLS12-381](https://developers.stellar.org/docs/build/guides/conversions/address-auth) | Rust | Verifier contract | Implemented in `score-range-verifier` with CAP-0059 host functions |
| [stellar/soroban-examples/groth16_verifier](https://github.com/stellar/soroban-examples/tree/main/groth16_verifier) | Rust | Reference verifier | Reference pattern for the implemented verifier |

---

## Implementation roadmap

| Deliverable | Status |
| ----------- | ------ |
| Threshold scoring circuit in `zk/circuit` (arkworks, BLS12-381) | Complete |
| Poseidon score commitment and tier-band circuit | Complete (v2) |
| Scoring-weight, repayment, freshness, and decay-floor bindings | Complete (v3) |
| `score-range-verifier` Soroban contract and tests | Complete |
| WASM prover build pipeline and Web Worker wrappers | Complete |
| SDK methods and `stellar-did prove-score` CLI command | Complete |
| Production Groth16 trusted setup and embedded verification keys | Remaining; ceremony tooling exists in [`zk-trusted-setup.md`](zk-trusted-setup.md), Phase 1 import still open |
| End-to-end testnet integration and replay-rejection coverage | Remaining |
| Optional Merkle binding to on-chain `ScoreRecord` | Future research |

---

## Phase 4 implementation checklist

Single tracking view for Phase 4 completion. Each deliverable links to the GitHub issue that owns it; maintainers tick boxes as work lands.

> **Numbering note:** earlier Phase 4 issue bodies (#741, #748, #780) refer to deliverables by an internal numbering that predates this repository's issue numbering, and a code comment in `contracts/score-range-verifier/src/lib.rs` still says "Issue 59". The checklist below cites the current issue numbers first, with the legacy number in parentheses.

| Legacy # | Deliverable | Current issue(s) |
| -------- | ----------- | ---------------- |
| 69 | Trusted setup ceremony + real verification key | #744, #732 |
| 77 | WASM prover build pipeline | #740 |
| 78 | SDK methods | #741 |
| 79 | CLI command | #742 |
| 85 | End-to-end integration test | #748 |

- [x] **Threshold and tier circuits, Poseidon commitment, and v3 bindings** — implemented in `zk/circuit` and measured at 4,762 constraints for the score circuit.
- [x] **`score-range-verifier` Soroban contract** — implemented with CAP-0059 verification, 384-byte proof encoding, eight public inputs, tier verification, and replay protection.
- [ ] **Trusted setup ceremony + production verification keys** — `docs/zk-trusted-setup.md` and the ceremony tooling exist, but the embedded threshold and tier VKs are still fixed-seed development keys from `zk/circuit/src/bin/generate_vk.rs` and must be replaced after a production ceremony. (#744, #732 — legacy #69)
- [x] **WASM prover build pipeline** — `packages/zk-wasm` compiles `zk/circuit` with `wasm-pack`; the build runs in CI (`.github/workflows/ci.yml`). (#740 — legacy #77)
- [x] **SDK methods** — `generateScoreProof()` and `verifyScoreProof()` in `packages/sdk/src/index.ts`. (#741 — legacy #78)
- [x] **CLI command** — `stellar-did prove-score` in `packages/cli/src/index.ts`. (#742 — legacy #79)
- [ ] **End-to-end integration test** — on-chain proof flow covering `compute_score` → generate proof → submit to `score-range-verifier` → replay rejection. `packages/sdk/src/__tests__/e2e-phase4.test.ts` exists but mocks RPC calls; no ZK coverage in `contracts/tests`. (#748 — legacy #85)

Checkboxes reflect implementation state at time of writing; open issues remain the source of truth for what is still outstanding.

---

## User Journey: CLI and SDK

Users and applications interact with the ZK proof layer using either the `stellar-did` CLI or the `@stellar-did-credit/sdk`.

### CLI: Proving a Score

A user wants to prove their credit score exceeds a given threshold (e.g., 600) to a verifier contract, without revealing the score itself.

```bash
stellar-did prove-score --subject <YOUR_ADDRESS> --threshold 600 --verifier <VERIFIER_CONTRACT_ID>
```

Under the hood, this command:
1. Queries the credit-oracle for the subject's private scoring inputs.
2. Generates a Groth16 proof locally using the WASM prover.
3. Submits a transaction to the `score-range-verifier` contract to verify the proof.
4. Outputs `Proof successfully verified by the contract!` on success.

### SDK: Programmatic Integration

Lenders and dApps can generate and verify proofs programmatically:

```typescript
import { StellarDIDCreditSDK } from "@stellar-did-credit/sdk";

// Initialize SDK
const sdk = new StellarDIDCreditSDK({ ...config });

// 1. Generate the proof locally in WASM
const threshold = 650;
const blinding = 12345; // Private blinding factor
const proofBytes = await sdk.generateScoreProof(subjectAddress, threshold, blinding);

// 2. Submit the proof to the on-chain verifier
const isValid = await sdk.verifyScoreProof(
  payerKeypair,
  subjectAddress,
  threshold,
  proofBytes,
  verifierContractId
);

if (isValid) {
  console.log("Subject's score is verified to be >", threshold);
}
```

Callers integrating directly with `score-range-verifier` must also supply `current_timestamp` and `max_validity_window` alongside the other public inputs described above.

### Constraint counts

The score circuits are implemented in `zk/circuit/` with arkworks-rs on BLS12-381. The measured R1CS counts are:

| Circuit | Measured constraints | Budget |
| ------- | -------------------- | ------ |
| Threshold/tier shared score core (`ScoreCircuit` / `ScoreTierCircuit`) | **4,762** | **9,000** (`MAX_CONSTRAINTS`) |
| Depth-20 Merkle membership gadget (separate, not part of the score circuit) | **4,801** | **8,000** (`MERKLE_CONSTRAINT_BUDGET`) |

For history, the pre-Poseidon baseline was 8,235 constraints. The Poseidon commitment added 417 constraints and raised the count to 8,652; later exact min/remainder/bound gadgets reduced the score circuit to 4,762. The separate depth-20 Merkle gadget remains measured on its own and is not included in the score-circuit total.

Groth16 verification on BLS12-381 through CAP-0059 is a single pairing check and is independent of circuit size. The prover runs off-chain in WASM, so the constraint count affects proof generation time rather than on-chain verification cost.

`avg_counterparties` is one of the 11 score fields committed in the Poseidon preimage, so `counterparty_bonus` cannot be inflated without breaking the commitment. Circuit v3 also commits the three scoring weights and enforces that they sum to 100.

---

## References

- [ZK Circuit Specification](zk-spec.md) — circuit v3, public inputs, Poseidon parameters, and verifier ABI
- [Scoring Specification](scoring-spec.md) — canonical formula
- [Groth16 Trusted Setup](zk-trusted-setup.md) — ceremony tooling and production key checklist
- [Architecture Overview](architecture.md) — contract roles
- [CAP-0059 — BLS12-381 on Soroban](https://github.com/stellar/stellar-protocol/blob/master/core/cap-0059.md)
- [CAP-0075 — Poseidon hash](https://github.com/stellar/stellar-protocol/blob/master/core/cap-0075.md)
- [Stellar Soroban Groth16 verifier example](https://github.com/stellar/soroban-examples/tree/main/groth16_verifier)
- [Stellar software versions](https://developers.stellar.org/docs/networks/software-versions)
