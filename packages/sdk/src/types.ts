import type { Keypair } from "@stellar/stellar-sdk";
import type { SDKError } from "./errors";

export const MIN_SCORE = 300;
export const MAX_SCORE = 850;

export type NetworkType = "testnet" | "mainnet" | "futurenet" | "custom";

export interface ScoreRecord {
  score: number;
  lastUpdated: number;
  vcCount: number;
  repaymentRate: number;
  txVolume30d: bigint;
  previousScore: number | null;
  /** Ledger sequence number when this score was last computed.
   *  Compare against the current ledger to assess freshness. */
  computedAtLedger: number;
  /** Whether the score is considered stale. Computed at read time
   *  by comparing computedAtLedger against the current ledger sequence.
   *  Always false for a freshly computed score. */
  stale: boolean;
}

export interface TxStats {
  volume30d: bigint;
  txCount30d: number;
  avgCounterparties: number;
}
export interface ScoringWeights {
  vcWeight: number;
  txWeight: number;
  repaymentWeight: number;
}
export interface PendingWeights {
  weights: ScoringWeights;
  effectiveLedger: number;
}
export interface RecencyDecayConfig {
  enabled: boolean;
  decayBpsPerDay: number;
  minRecencyBps: number;
}
export interface CredentialTypeWeight {
  type: string;
  weight: number;
}
export interface RepaymentRecord {
  onTimeCount: number;
  totalCount: number;
  totalRepaid: bigint;
}
export interface VCRecord {
  vcHash: Buffer;
  issuer: string;
  anchoredAt: number;
  revoked: boolean;
}

export interface DisputeRecord {
  subject: string;
  inputKey: string;
  reason: string;
  createdAtLedger: number;
  status: DisputeStatus;
}

export interface GovernanceProposal {
  id: bigint;
  proposer: string;
  proposedWeights: ScoringWeights;
  votesFor: bigint;
  votesAgainst: bigint;
  expiryLedger: number;
  executionDelayLedgers: number;
  executed: boolean;
  cancelled: boolean;
  quorumRequired: bigint;
  metadataCid: string;
}

/** An issuer and its configured trust multiplier, returned by listIssuerTiers. */
export interface IssuerTier {
  issuer: string;
  bps: number;
  multiplier: string;
}

export interface IdentityProtocolStats {
  totalDIDsAnchored: number;
  totalVCsAnchored: number;
  totalVCsRevoked: number;
}

export interface CreditProtocolStats {
  totalSubjectsScored: number;
  totalRepaymentsRecorded: number;
}

export interface ProtocolConfig {
  identityOracleId: string;
  creditOracleId: string;
  revocationRegistryId: string;
  governanceId?: string;
  networkPassphrase: string;
  rpcUrl: string;
  simAccount: string;
  timeoutSeconds?: number;
  maxRetries?: number;
  baseFee?: string;
  confirmationTimeoutMs?: number;
  pollIntervalMs?: number;
  network?: NetworkType;
}

export type Unsubscribe = () => void;

/** Credit-oracle event topics of the dispute lifecycle. */
export type DisputeEventType = "DsptFild" | "DsptRslv" | "DsptRjct" | "DsptExpr";

/** `DisputeStatus` stored by the credit-oracle once a dispute event fires. */
export type DisputeStatus = "Pending" | "Resolved" | "Rejected" | "Expired";

/**
 * A score event emitted by the credit-oracle on every successful
 * `compute_score` call, as delivered by
 * {@link StellarDIDCreditSDK.subscribeToScoreEvents}.
 */
export interface ScoreEvent {
  /** Subject address whose credit score was computed. */
  subject: string;
  /** Computed credit score (300–850). */
  score: number;
  /** Ledger sequence number at which the score was computed. */
  ledger: number;
  /** Unix timestamp (seconds) of the ledger close. */
  timestamp: number;
}

/**
 * A dispute-lifecycle event read from the credit-oracle, as delivered by
 * {@link StellarDIDCreditSDK.subscribeToDisputeEvents}.
 */
export interface DisputeEvent {
  /** Lifecycle transition: DsptFild, DsptRslv, DsptRjct or DsptExpr. */
  eventType: DisputeEventType;
  /** Subject address the dispute was filed against. */
  subject: string;
  /** Score input the dispute names: tx_stats, repayment or vc_count. */
  inputKey: string;
  /** Status implied by {@link eventType}. */
  status: DisputeStatus;
}

export interface BatchChunkResult {
  chunkIndex: number;
  vcHashes: Buffer[];
  status: "success" | "failed";
  transactionHash?: string;
  error?: SDKError;
}

export interface BatchResult {
  success: boolean;
  failedChunks: number;
  transactionHashes: string[];
  results: BatchChunkResult[];
}

export type KeypairLike = Keypair | { publicKey: string };

export type GovernanceInteger = number | bigint;
