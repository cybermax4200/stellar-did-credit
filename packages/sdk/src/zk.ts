import {
  nativeToScVal,
  hash
} from "@stellar/stellar-sdk";
import type { ScoreRecord, TxStats, ScoringWeights, RepaymentRecord } from "./types";
import * as ZkWasm from "@stellar-did-credit/zk-wasm";

export interface ScoreProofDataSource {
  getScore(subjectAddress: string): Promise<ScoreRecord | null>;
  getTxStats(subjectAddress: string): Promise<TxStats | null>;
  getRepaymentRecord(subjectAddress: string): Promise<RepaymentRecord | null>;
  getWeights(): Promise<ScoringWeights>;
}

/**
 * Generates a zk-SNARK proof that the subject's score is > threshold.
 * Uses the WASM prover module.
 */
export async function generateScoreProof(
  scoreSource: ScoreProofDataSource,
  creditOracleId: string,
  subjectAddress: string,
  threshold: number,
  blinding = 12345,
): Promise<Uint8Array> {
  const scoreRecord = await scoreSource.getScore(subjectAddress);
  if (!scoreRecord) {
    throw new Error("Score not computed");
  }

  const txStats = await scoreSource.getTxStats(subjectAddress) || { volume30d: 0n, txCount30d: 0, avgCounterparties: 0 };
  const repaymentRecord = await scoreSource.getRepaymentRecord(subjectAddress) || { onTimeCount: 0, totalCount: 0, totalRepaid: 0n };
  const weights = await scoreSource.getWeights();

  // Default simplified vcPoints logic (same as credit-oracle when decay is disabled)
  const vcPoints = Math.min(100, scoreRecord.vcCount * 20);

  const subjectHash = hash(nativeToScVal(subjectAddress, { type: "address" }).address().toXDR());
  const oracleHash = hash(nativeToScVal(creditOracleId, { type: "address" }).address().toXDR());
  const domainHash = hash(Buffer.from("stellar-did-credit::score-gt-threshold::v2"));

  // The scoring inputs shared by the prover and the commitment helper.
  const scoringArgs = [
    vcPoints,
    Number(txStats.volume30d),
    txStats.avgCounterparties,
    repaymentRecord.onTimeCount,
    repaymentRecord.totalCount,
    Number(repaymentRecord.totalRepaid),
    weights.vcWeight,
    weights.txWeight,
    weights.repaymentWeight,
    scoreRecord.vcCount,
    BigInt(scoreRecord.lastUpdated),
    scoreRecord.computedAtLedger,
    scoreRecord.stale,
    blinding,
  ] as const;

  const proofBytes: Uint8Array = ZkWasm.generate_score_proof(
    ...scoringArgs,
    threshold,
    subjectHash,
    oracleHash,
    scoreRecord.computedAtLedger,
    domainHash
  );

  // Append public inputs as a 68-byte trailer so verifyScoreProof can
  // reconstruct the ScoreRangePublicInputs without extra round-trips:
  //   [0..32)  score_commitment (Poseidon over BLS12-381 Fr, 32 bytes big-endian)
  //   [32..36) snapshot_ledger  (u32 big-endian)
  //   [36..68) domain_separator (32 bytes)
  // The commitment comes from the same Rust code the circuit uses, so the
  // off-chain value matches the in-circuit one bit-for-bit.
  const scoreCommitment = Buffer.from(ZkWasm.compute_score_commitment(...scoringArgs));
  const snapshotLedgerBuf = Buffer.alloc(4);
  snapshotLedgerBuf.writeUInt32BE(scoreRecord.computedAtLedger, 0);

  const trailer = Buffer.concat([scoreCommitment, snapshotLedgerBuf, domainHash]);
  const result = new Uint8Array(proofBytes.length + trailer.length);
  result.set(proofBytes, 0);
  result.set(trailer, proofBytes.length);
  return result;
}
