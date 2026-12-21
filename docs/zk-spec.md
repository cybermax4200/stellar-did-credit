# ZK Circuit Specification

**Related:** [ZK Proof Layer Design](zk-proof-design.md) · [Scoring Specification](scoring-spec.md) · [Trusted Setup](zk-trusted-setup.md)

## 1. Overview

The ZK layer lets a subject prove that their credit score exceeds a threshold, or falls within a score tier, without revealing the exact score. The circuits are implemented in `zk/circuit` with arkworks Groth16 on BLS12-381, and verified on-chain by `contracts/score-range-verifier` through Stellar CAP-0059 pairing host functions. The current circuit version is **v3** (`CIRCUIT_VERSION = 3`).

The circuit and verifier contracts are implemented. The verification keys currently embedded in `score-range-verifier` are development fixed-seed keys; they must be replaced with trusted-setup output before mainnet (see [Trusted Setup](zk-trusted-setup.md)).

## 2. Public Inputs

The threshold and tier circuits share the same eight-element public-input layout, in this exact order:

| Position | Threshold circuit | Tier circuit | Type | Description |
| -------- | ----------------- | ------------ | ---- | ----------- |
| 0 | `threshold` | `tier_level` | `u32` | Minimum score to exceed, or tier level `1..=3` |
| 1 | `subject` | `subject` | `Address` | Stellar account bound to the proof |
| 2 | `credit_oracle_id` | `credit_oracle_id` | `Address` | Source contract bound to the proof |
| 3 | `score_commitment` | `score_commitment` | `BytesN<32>` | Poseidon commitment to the score fields (see §4a) |
| 4 | `snapshot_ledger` | `snapshot_ledger` | `u32` | Ledger sequence at computation |
| 5 | `domain_separator` | `domain_separator` | `BytesN<32>` | Protocol version binding |
| 6 | `current_timestamp` | `current_timestamp` | `u64` | Verifier current timestamp in seconds |
| 7 | `max_validity_window` | `max_validity_window` | `u64` | Maximum allowed score age in seconds |

**Scope note — reconciling with issue #177's literal wording:** the issue text lists "subject DID" and "VC hashes" as example inputs. This spec diverges from both, deliberately:

- **`subject: Address`, not a DID.** Per `did-spec.md`, `did:stellar:<network>:<account_address>` is derived directly and deterministically from the Stellar Address — the DID *is* the Address plus a network prefix, nothing else. Using the native `Address` type avoids encoding a DID string inside the circuit for no added binding strength; the two are 1:1 equivalent identifiers.
- **`vc_count` and `vc_points`, not individual VC hashes, in the private witness.** `identity-oracle` anchors individual VC hashes, but `credit-oracle` resolves the aggregated VC strength before score computation. A future Merkle-inclusion design (the depth-20 gadget exists in `zk/circuit/src/merkle.rs`) could bind individual VC hashes; it is not part of the current score circuit.

## 3. Private Witness

The witness mirrors `ScoreWitness` in `zk/circuit/src/score_circuit.rs`:

| Name | Type | Description |
| ---- | ---- | ----------- |
| `score` | `u32` | Final credit score (300–850) |
| `vc_count` | `u32` | Active VC count |
| `tx_volume_30d` | `i128` | 30-day transaction volume in stroops; clamped to non-negative `u64` in-circuit |
| `avg_counterparties` | `u32` | Average distinct counterparties over 30 days |
| `repayment_rate` | `u32` | Repayment rate in basis points (0–10000) |
| `last_updated` | `u64` | Ledger timestamp stored on the score record |
| `computed_at_ledger` | `u32` | Ledger sequence at score computation |
| `stale` | `bool` | Staleness flag; constrained to `false` |
| `score_timestamp` | `u64` | Timestamp used for freshness checks; constrained equal to `last_updated` |
| `vc_points` | `u32` | VC points resolved upstream before the 100-point cap |
| `on_time_count` / `total_count` | `u32` | On-time and total repayment counts |
| `total_repaid` | `i128` | Total repaid volume in stroops; clamped to non-negative `u64` in-circuit |
| `vc_weight` / `tx_weight` / `repayment_weight` | `u32` | Active scoring weights; must sum to 100 |
| `decay_floor_score` | `u32` | Recency-decay score floor; capped at 850 |
| `base_score` | `u32` | Score before the decay floor is applied |
| `vc_score`, `volume_score`, `counterparty_bonus`, `tx_score`, `repayment_rate_score`, `repayment_volume_score`, `repay_score`, `repay_rem`, `composite` | `u32` | Derived intermediate values constrained by the circuit |
| `q_volume`, `q_cp`, `q_rv` | `u32` | Integer-division quotients constrained by the circuit |
| `total_count_is_zero`, `total_count_inv` | `bool`, `Fr` | IsZero gadget witnesses for the no-history case |
| `blinding` | `Fr` | Poseidon commitment blinding factor |

## 4. Constraints

The circuit enforces the deterministic scoring formula from [scoring-spec.md](scoring-spec.md), using integer division with truncation and saturating arithmetic:

```
vc_score                = min(vc_points, 100)
volume_score            = clamp(floor(tx_volume_30d / 100_000_000), 0, 80)
counterparty_bonus      = min(floor(avg_counterparties / 5), 20)
tx_score                = min(volume_score + counterparty_bonus, 100)

repayment_rate          = 0 if total_count == 0
                          else floor(on_time_count * 10000 / total_count)
repayment_rate_score    = floor(repayment_rate / 100)
repayment_volume_score  = clamp(floor(total_repaid / 100_000_000), 0, 100)
repay_score             = floor((repayment_rate_score + repayment_volume_score) / 2)

composite               = floor((vc_score * vc_weight
                               + tx_score * tx_weight
                               + repay_score * repayment_weight) / 100)
base_score              = clamp(300 + floor(composite * 550 / 100), 300, 850)
score                   = base_score                                if total_count == 0
                          max(base_score, min(decay_floor_score, 850)) otherwise

vc_weight + tx_weight + repayment_weight == 100
score > threshold                       -- threshold circuit
score in [lower(tier_level), upper(tier_level)) -- tier circuit (see §4b)

score_commitment == Poseidon(domain_tag, score, vc_count, tx_volume_30d,
                             avg_counterparties, repayment_rate, last_updated,
                             computed_at_ledger, stale, vc_weight, tx_weight,
                             repayment_weight, blinding)[1]

score_timestamp == last_updated
stale == false
score_timestamp <= current_timestamp
current_timestamp - score_timestamp <= max_validity_window
```

Additional notes:

- **`vc_points` vs. `vc_count`.** In the simplified formula in [scoring-spec.md](scoring-spec.md), `vc_points = vc_count * 20`. In the live weighted path, `credit-oracle` resolves `vc_points` from issuer tiers, credential types, and optional recency decay before calling the circuit. The circuit accepts the resolved `vc_points`, constrains `vc_score = min(vc_points, 100)`, and commits `vc_count` separately.
- **No repayment history.** When `total_count == 0`, the circuit forces `on_time_count`, `repayment_rate`, and `repayment_rate_score` to zero and applies no decay floor.
- **Bounds.** The circuit range-checks `composite <= 100` and `base_score`/`score` in `[300, 850]`; the division quotients and remainders are constrained to exact integer-division values.
- **Commitment binding.** `score_commitment` binds the 11 fields listed in §4a (including the three scoring weights added in v3) plus blinding. The remaining witness values are constrained by the scoring formula rather than being separate commitment preimage elements.

**Audit note — counterparty bonus and weights:** an earlier draft left `counterparty_bonus` as a free witness value with nothing tying it to on-chain data. `avg_counterparties` is now part of the witness and the commitment preimage, so a prover cannot inflate the bonus without breaking the commitment opening. Circuit v3 also commits `vc_weight`, `tx_weight`, and `repayment_weight` and enforces that they sum to 100, closing the earlier gap where uncommitted weights could inflate the proven score.

## 4a. Commitment (Poseidon)

`score_commitment` is a Poseidon hash over the BLS12-381 scalar field `Fr` (issue #1185). It replaces the earlier Pedersen-style linear combination and the SDK's off-chain SHA-256, so there is now **one** commitment function used by the circuit, the WASM helper (`compute_score_commitment`), and the SDK.

```
state0 = [ DOMAIN_TAG, score, vc_count, tx_volume_30d, avg_counterparties,
           repayment_rate, last_updated, computed_at_ledger, stale,
           vc_weight, tx_weight, repayment_weight, blinding ]
C      = Poseidon-permutation(state0)[1]
```

The preimage has 11 score fields plus the blinding factor (12 rate inputs). The domain tag occupies the capacity element, so the full state width is 13 and exactly one permutation is required.

| Parameter | Value |
|-----------|-------|
| Field | BLS12-381 scalar field `Fr` (255-bit) |
| State width `t` | 13 (rate 12, capacity 1) |
| S-box | `x^5` (`gcd(5, r-1) = 1`) |
| Full rounds `R_F` | 8 (4 + 4) |
| Partial rounds `R_P` | 60 |
| Round constants / MDS | Grain LFSR generation (Poseidon reference procedure) via `ark_crypto_primitives::sponge::poseidon::find_poseidon_ark_and_mds(255, 12, 8, 60, 0)` |
| Domain tag (capacity element) | ASCII `sdc::score-commit::v3` read as a big-endian integer |
| Output | state element 1, encoded as 32-byte big-endian |
| Mode | fixed length: all 12 inputs fit the rate, exactly one permutation |

All twelve inputs are single field elements (every field is `<= 2^64` or a boolean), so no packing is needed. The scoring weights joined the preimage in circuit v3 (issue #1355) so a prover cannot inflate the proven score with uncommitted weights; the circuit also enforces `vc_weight + tx_weight + repayment_weight == 100`. `R_P = 60` is kept from the `t = 10` parameter set (rounded up from the paper's round-number inequalities for `alpha = 5`, 128-bit security, with the usual +2 `R_F` / +7.5% `R_P` margin); before mainnet, re-check these numbers against the reference `calc_round_numbers.py`.

**Cost.** Each S-box costs 3 R1CS constraints; the MDS layer and round constants are linear and free: `3 * (8 * 13 + 60) = 492` at most. A SHA-256 commitment is on the order of 25,000. The in-circuit gadget is `commitment::poseidon_commit_gadget`.

**Cross-checks (all in `zk/circuit/src/commitment.rs` tests).** The native permutation equals arkworks' own `PoseidonSponge` output for the same parameters; the gadget equals the native hash bit-for-bit on random inputs; known-answer vectors pin the round constants, the MDS matrix, the permutation and three commitments; the gadget stays under 600 constraints.

## 4b. Tier-band statement

A second circuit, `ScoreTierCircuit`, proves membership in a score tier rather than a single threshold (issue #1184). It reuses the same committed score record and score-formula constraints, so one `score_commitment` serves both statements, and its public inputs have the same eight-element layout (including `current_timestamp` and `max_validity_window`) with `tier_level` in place of `threshold`.

| `tier_level` | Name | Band (inclusive lower, exclusive upper) |
|--------------|------|-----------------------------------------|
| 1 | Bronze | `600 <= score < 700` |
| 2 | Silver | `700 <= score < 800` |
| 3 | Gold | `800 <= score <= 850` (upper bound 851) |

In-circuit: `(t-1)(t-2)(t-3) = 0`; one-hot selectors (Lagrange basis on `{1,2,3}`) pick the band bounds; then `score >= lower` and `score < upper` are range-checked. A score in the Gold band can therefore only be proven as `tier_level = 3`. The verifier learns the tier and nothing finer.

The two circuits have different verification keys, and `score-range-verifier` exposes `verify_score_tier` / `verify_tier_and_consume`, which return the verified tier (`1..=3`, or `0` when not verified). Scores below 600 have no tier.

## 5. Constraint Count

The score circuit's `benchmark_score_circuit` test reports the current R1CS count: **4,762 constraints**, against a budget of **9,000** (`MAX_CONSTRAINTS`).

For history, the Poseidon migration (#1185) raised the count from an 8,235-constraint baseline to **8,652** constraints because the Poseidon gadget added 417 constraints. The exact min/remainder/bound gadgets from #1351 and #1352 then replaced full-field bit decompositions with `UInt32` slack witnesses and brought the count down to 4,762. The budget was left unchanged. The older ~2,400-gate estimate in previous revisions of this document was only a pre-implementation estimate and did not match the synthesized circuit.

The separate depth-20 Merkle membership gadget in `zk/circuit/src/merkle.rs` is not part of the score circuit and is measured separately (4,801 constraints, budget 8,000).

## 6. Soroban Verifier

`contracts/score-range-verifier` implements CAP-0059 BLS12-381 verification with:

- `PROOF_SIZE = 384`: uncompressed proof encoding `A` (G1, 96 bytes) || `B` (G2, 192 bytes) || `C` (G1, 96 bytes).
- `NUM_PUBLIC_INPUTS = 8` and `CIRCUIT_VERSION = 3`.
- `initialize(admin, vk_hash, circuit_version)` to store configuration and emit `Init`.
- `verify_score_range(proof, public_inputs) -> bool` and `verify_and_consume(consumer, proof, public_inputs, nonce) -> Result<bool, _>` for threshold proofs.
- `verify_score_tier(proof, public_inputs) -> u32` and `verify_tier_and_consume(consumer, proof, public_inputs, nonce) -> Result<u32, _>` for tier proofs.
- `get_tier_thresholds()` (`[600, 700, 800]`), `get_vk_hash()`, `get_circuit_version()`, and `get_admin()` read helpers.

Public inputs are encoded as 32-byte big-endian field elements: integers are left-padded, and each `Address` is hashed with SHA-256 over its XDR encoding. The verifier rejects proof lengths other than 384 bytes, rejects a stored circuit version that does not equal `CIRCUIT_VERSION`, and checks the pairing equation against the embedded verification key.

The embedded threshold and tier VKs are development keys generated with a fixed-seed RNG by `cargo run -p zk-circuit --bin generate_vk -- threshold` and `... -- tier`. They must be replaced by trusted-setup output before mainnet. The ceremony tooling and verification steps are documented in [zk-trusted-setup.md](zk-trusted-setup.md).

## 7. Proof System

Groth16 on BLS12-381 via CAP-0059. The prover is implemented with arkworks-rs and compiled to WASM in `packages/zk-wasm`. Proofs are **384 bytes** uncompressed (`A || B || C`), matching `PROOF_SIZE` in the verifier contract.

## 8. Prover Flow

The prover reads the subject's `ScoreRecord`, `TxStats`, `RepaymentRecord`, active `ScoringWeights`, and recency-decay configuration from chain, resolves `vc_points`, generates a random blinding factor, and runs the Groth16 prover in browser/Node WASM. The resulting proof bundle contains the 384-byte proof and the eight public inputs (including `current_timestamp` and `max_validity_window`), and is submitted to `score-range-verifier` for verification.

In browsers the prover (1–2 s) must not run on the UI thread. `@stellar-did-credit/zk-wasm/worker` wraps it in a Web Worker: `generateScoreProofAsync`, `generateTierProofAsync`, and `computeScoreCommitmentAsync` return Promises, with typed requests, input validation, timeout, and abort support. See `packages/zk-wasm/examples/zk-worker-demo`.

## 9. Versioning

Circuit version 3 (contract `CIRCUIT_VERSION = 3`): scoring weights bound into the Poseidon commitment preimage (issue #1355), plus the repayment-rate/zero-history binding (#1354), `score_timestamp == last_updated` and `stale == false` (#1356), and the credit-oracle `decay_floor_score` floor (#1357). Domain strings: `stellar-did-credit::score-gt-threshold::v3` (threshold) and `stellar-did-credit::score-tier-band::v3` (tier). Earlier versions are not compatible: proofs, VKs, and commitments must all be regenerated. (Version 2: Poseidon commitment (§4a) and the tier circuit (§4b); version 1 used a Pedersen-style commitment.)

## 10. References

- [CAP-0059: BLS12-381 host functions](https://github.com/stellar/stellar-protocol/blob/master/core/cap-0059.md)
- [Scoring Specification](scoring-spec.md)
- [ZK Proof Layer Design](zk-proof-design.md)
- [Groth16 trusted setup tooling](zk-trusted-setup.md)
