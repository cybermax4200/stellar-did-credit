import {
  scValToNative,
  nativeToScVal,
  xdr
} from "@stellar/stellar-sdk";
import type { ScoreRecord, ScoringWeights, RecencyDecayConfig, VCRecord, DisputeRecord, GovernanceProposal, IdentityProtocolStats, CreditProtocolStats, DisputeStatus } from "./types";

export function scoringWeightsToScVal(weights: ScoringWeights): xdr.ScVal {
  return nativeToScVal(
    {
      vc_weight: weights.vcWeight,
      tx_weight: weights.txWeight,
      repayment_weight: weights.repaymentWeight,
    },
    {
      type: {
        vc_weight: ["symbol", "u32"],
        tx_weight: ["symbol", "u32"],
        repayment_weight: ["symbol", "u32"],
      },
    },
  );
}

/**
 * Parse a Soroban ScVal representing an Option<ScoreRecord>.
 * Returns the ScoreRecord if Some, returns null if None.
 */
export function parseScoreRecord(scVal: xdr.ScVal): ScoreRecord | null {
  const native = scValToNative(scVal);
  // Option::None is represented as null/undefined by scValToNative
  if (native === null || native === undefined) {
    return null;
  }
  const raw = native as Record<string, unknown>;
  const requiredFields = [
    "score",
    "last_updated",
    "vc_count",
    "repayment_rate",
    "tx_volume_30d",
    "computed_at_ledger",
    "stale",
  ];
  for (const field of requiredFields) {
    if (!(field in raw)) {
      throw new Error(
        `parseScoreRecord: missing field '${field}' in ScoreRecord`,
      );
    }
  }
  return {
    score: Number(raw["score"]),
    lastUpdated: Number(raw["last_updated"]),
    vcCount: Number(raw["vc_count"]),
    repaymentRate: Number(raw["repayment_rate"]),
    txVolume30d: BigInt(raw["tx_volume_30d"] as bigint),
    previousScore:
      raw["previous_score"] != null ? Number(raw["previous_score"]) : null,
    computedAtLedger: Number(raw["computed_at_ledger"]),
    stale: Boolean(raw["stale"]),
  };
}


export function parseScoringWeights(scVal: xdr.ScVal): ScoringWeights {
  const native = scValToNative(scVal);
  if (native === null || native === undefined || typeof native !== "object") {
    throw new Error("get_scoring_weights returned an invalid result");
  }

  const raw = native as Record<string, unknown>;
  return {
    vcWeight: Number(raw["vc_weight"]),
    txWeight: Number(raw["tx_weight"]),
    repaymentWeight: Number(raw["repayment_weight"]),
  };
}


export function parseRecencyDecayConfig(scVal: xdr.ScVal): RecencyDecayConfig {
  const native = scValToNative(scVal);
  if (native === null || native === undefined || typeof native !== "object") {
    throw new Error("get_recency_decay returned an invalid result");
  }

  const raw = native as Record<string, unknown>;
  return {
    enabled: Boolean(raw["enabled"]),
    decayBpsPerDay: Number(raw["decay_bps_per_day"]),
    minRecencyBps: Number(raw["min_recency_bps"]),
  };
}


export function parseIdentityProtocolStats(scVal: xdr.ScVal): IdentityProtocolStats {
  const native = scValToNative(scVal);
  if (native === null || native === undefined || typeof native !== "object") {
    throw new Error("get_protocol_stats returned an invalid result");
  }

  const raw = native as Record<string, unknown>;
  return {
    totalDIDsAnchored: Number(raw["total_dids_anchored"] as bigint),
    totalVCsAnchored: Number(raw["total_vcs_anchored"] as bigint),
    totalVCsRevoked: Number(raw["total_vcs_revoked"] as bigint),
  };
}


export function parseCreditProtocolStats(scVal: xdr.ScVal): CreditProtocolStats {
  const native = scValToNative(scVal);
  if (native === null || native === undefined || typeof native !== "object") {
    throw new Error("get_protocol_stats returned an invalid result");
  }

  const raw = native as Record<string, unknown>;
  return {
    totalSubjectsScored: Number(raw["total_subjects_scored"] as bigint),
    totalRepaymentsRecorded: Number(
      raw["total_repayments_recorded"] as bigint,
    ),
  };
}


export function parseGovernanceProposal(native: unknown): GovernanceProposal {
  if (typeof native !== "object" || native === null) {
    throw new Error("get_proposal returned an invalid result");
  }

  const raw = native as Record<string, unknown>;
  const weights = raw["proposed_weights"];
  if (typeof weights !== "object" || weights === null) {
    throw new Error("get_proposal returned invalid proposed weights");
  }

  const rawWeights = weights as Record<string, unknown>;
  return {
    id: BigInt(raw["id"] as bigint | number | string),
    proposer: String(raw["proposer"]),
    proposedWeights: {
      vcWeight: Number(rawWeights["vc_weight"]),
      txWeight: Number(rawWeights["tx_weight"]),
      repaymentWeight: Number(rawWeights["repayment_weight"]),
    },
    votesFor: BigInt(raw["votes_for"] as bigint | number | string),
    votesAgainst: BigInt(raw["votes_against"] as bigint | number | string),
    expiryLedger: Number(raw["expiry_ledger"]),
    executionDelayLedgers: Number(raw["execution_delay_ledgers"]),
    executed: Boolean(raw["executed"]),
    cancelled: Boolean(raw["cancelled"]),
    quorumRequired: BigInt(raw["quorum_required"] as bigint | number | string),
    metadataCid: String(raw["metadata_cid"] ?? ""),
  };
}

/**
 * Parse a Soroban ScVal representing a `Vec<VCRecord>`.
 * The identity-oracle serializes `vc_hash` (BytesN<32>) as raw bytes, so
 * the value is normalized to a Buffer for the exported VCRecord type.
 */

export function parseVCRecordList(scVal: xdr.ScVal): VCRecord[] {
  const native = scValToNative(scVal);
  if (native === null || native === undefined) {
    return [];
  }
  return (native as unknown[]).map((entry) => {
    const raw = entry as Record<string, unknown>;
    const vcHash = raw["vc_hash"] as Buffer | Uint8Array | undefined;
    return {
      vcHash: Buffer.isBuffer(vcHash)
        ? vcHash
        : Buffer.from(vcHash ?? new Uint8Array()),
      issuer: String(raw["issuer"]),
      anchoredAt: Number(raw["anchored_at"]),
      revoked: Boolean(raw["revoked"]),
    };
  });
}


export function parseDisputeRecord(native: unknown): DisputeRecord {
  if (typeof native !== "object" || native === null) {
    throw new Error("Dispute query returned an invalid record");
  }
  const raw = native as Record<string, unknown>;
  let status: DisputeStatus;
  const rawStatus = raw["status"];
  if (typeof rawStatus === "string") {
    status = rawStatus as DisputeStatus;
  } else if (typeof rawStatus === "object" && rawStatus !== null) {
    const keys = Object.keys(rawStatus as Record<string, unknown>);
    status = (keys[0] || String(rawStatus)) as DisputeStatus;
  } else {
    status = String(rawStatus) as DisputeStatus;
  }
  return {
    subject: String(raw["subject"]),
    inputKey: String(raw["input_key"]),
    reason: String(raw["reason"]),
    createdAtLedger: Number(
      raw["created_at_ledger"] ?? raw["filed_at_ledger"],
    ),
    status,
  };
}

/**
 * Parse a Soroban ScVal representing a `Vec<GovernanceProposal>`.
 */

export function parseGovernanceProposalList(scVal: xdr.ScVal): GovernanceProposal[] {
  const native = scValToNative(scVal);
  if (native === null || native === undefined) {
    return [];
  }
  return (native as unknown[]).map((entry) => {
    const raw = entry as Record<string, unknown>;
    const weights = raw["proposed_weights"] as Record<string, unknown>;
    return {
      id: BigInt(raw["id"] as bigint | number | string),
      proposer: String(raw["proposer"]),
      proposedWeights: {
        vcWeight: Number(weights["vc_weight"]),
        txWeight: Number(weights["tx_weight"]),
        repaymentWeight: Number(weights["repayment_weight"]),
      },
      votesFor: BigInt(raw["votes_for"] as bigint | number | string),
      votesAgainst: BigInt(raw["votes_against"] as bigint | number | string),
      expiryLedger: Number(raw["expiry_ledger"]),
      executionDelayLedgers: Number(raw["execution_delay_ledgers"]),
      executed: Boolean(raw["executed"]),
      cancelled: Boolean(raw["cancelled"]),
      quorumRequired: BigInt(
        raw["quorum_required"] as bigint | number | string,
      ),
      metadataCid: String(raw["metadata_cid"] ?? ""),
    };
  });
}
