import {
  Contract,
  SorobanRpc,
  TransactionBuilder,
  BASE_FEE,
  Account,
  scValToNative,
  nativeToScVal,
  Address,
  xdr,
  Keypair,
  hash,
} from "@stellar/stellar-sdk";

export const MIN_SCORE = 300;
export const MAX_SCORE = 850;
const BATCH_ANCHOR_MAX_SIZE = 10;

// Need to import WASM prover
// In a real env, we'd import this properly, assuming it's available as @stellar-did-credit/zk-wasm
import * as ZkWasm from "@stellar-did-credit/zk-wasm";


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
 * Contract targets accepted by the generic admin/pause/storage helpers
 * (`proposeNewAdmin`, `acceptAdmin`, `isPaused`, `maintainStorage`).
 * Each name resolves to the contract ID configured on {@link ProtocolConfig}.
 */
export type ContractTarget =
  | "identity-oracle"
  | "credit-oracle"
  | "revocation-registry"
  | "governance";

/** Contracts that implement `propose_new_admin` / `accept_admin` / `is_paused`. */
export type AdminContractTarget = Exclude<ContractTarget, "governance">;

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

const DISPUTE_EVENT_STATUS: Record<DisputeEventType, DisputeStatus> = {
  DsptFild: "Pending",
  DsptRslv: "Resolved",
  DsptRjct: "Rejected",
  DsptExpr: "Expired",
};

const DISPUTE_EVENT_TOPICS: DisputeEventType[] = [
  "DsptFild",
  "DsptRslv",
  "DsptRjct",
  "DsptExpr",
];

export type SDKErrorCode =
  | "INVALID_VC_HASH"
  | "MISSING_REVOCATION_REGISTRY"
  | "NOT_REGISTERED_ISSUER"
  | "TRANSACTION_FAILED"
  | "TRANSACTION_TIMEOUT"
  | "COOLDOWN_ACTIVE";

// ---------------------------------------------------------------------------
// Contract error hierarchy
// ---------------------------------------------------------------------------

/** Base class for typed errors returned by Soroban smart contracts. */
export class ContractError extends Error {
  constructor(
    public readonly code: number,
    public readonly contractName: string,
    message: string,
  ) {
    super(message);
    this.name = "ContractError";
  }
}

export class IdentityOracleError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "identity-oracle", message);
    this.name = "IdentityOracleError";
  }
}

export class CreditOracleError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "credit-oracle", message);
    this.name = "CreditOracleError";
  }
}

export class RevocationRegistryError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "revocation-registry", message);
    this.name = "RevocationRegistryError";
  }
}

export class GovernanceError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "governance", message);
    this.name = "GovernanceError";
  }
}

// ---------------------------------------------------------------------------
// Error code maps (numeric code → human-readable variant name)
// ---------------------------------------------------------------------------

const IDENTITY_ORACLE_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "IssuerNotRegistered",
  4: "InvalidCID",
  5: "NoPendingAdmin",
  6: "DuplicateVC",
  7: "VCNotFound",
  8: "ContractPaused",
  9: "InvalidRevocationRegistry",
  10: "VCLimitReached",
  11: "InvalidIssuerTier",
};

const CREDIT_ORACLE_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "FeederNotRegistered",
  4: "LenderNotRegistered",
  5: "InvalidWeights",
  6: "NoPendingAdmin",
  7: "ComputeCooldownActive",
  8: "DisputeAlreadyPending",
  9: "DisputeNotFound",
  10: "InvalidInputKey",
  11: "InvalidIdentityOracle",
  12: "ContractPaused",
  13: "InvalidRecencyConfig",
  14: "TimelockNotExpired",
  15: "NoPendingWeights",
  16: "NotInitialized",
  17: "InvalidAmount",
  18: "InvalidComputeCooldown",
};

const REVOCATION_REGISTRY_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "IssuerMismatch",
  4: "NoPendingAdmin",
  5: "BatchTooLarge",
  6: "ContractPaused",
  7: "ReentrancyDetected",
  8: "InvalidBatchLimit",
  9: "EmptyBatch",
  10: "InvalidRevocationReason",
  11: "NotPaused",
};

const GOVERNANCE_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "ProposalNotFound",
  4: "ProposalExpired",
  5: "ProposalNotExpired",
  6: "ProposalAlreadyExecuted",
  7: "InvalidWeights",
  8: "InvalidQuorum",
  9: "InvalidVoteWeight",
  10: "QuorumNotMet",
  11: "TimelockNotExpired",
  12: "VoterNotRegistered",
  13: "InsufficientVoteWeight",
  14: "ProposalAlreadyCancelled",
  15: "NoPendingWeights",
  16: "ContractPaused",
  17: "VoteTallyOverflow",
  18: "ProposalRejected",
  19: "InvalidVotingPeriod",
};

const ERROR_CODE_MAPS: Record<string, Record<number, string>> = {
  "identity-oracle": IDENTITY_ORACLE_ERROR_CODES,
  "credit-oracle": CREDIT_ORACLE_ERROR_CODES,
  "revocation-registry": REVOCATION_REGISTRY_ERROR_CODES,
  governance: GOVERNANCE_ERROR_CODES,
};

// ---------------------------------------------------------------------------
// Contract error parsing
// ---------------------------------------------------------------------------

const CONTRACT_ERROR_RE = /Error\(Contract,\s*#(\d+)\)/i;

/**
 * Parse a Soroban simulation or transaction error string and return the
 * numeric contract error code, or `null` if the string does not match the
 * `Error(Contract, #N)` pattern.
 */
export function parseContractErrorCode(errorString: string): number | null {
  const match = CONTRACT_ERROR_RE.exec(errorString);
  return match ? Number(match[1]) : null;
}

/**
 * Parse a Soroban error string and throw the appropriate typed contract error
 * for the given contract name.
 *
 * @param errorString - The raw error string from Soroban RPC
 * @param contractName - One of "identity-oracle", "credit-oracle",
 *   "revocation-registry", "governance"
 * @throws {IdentityOracleError | CreditOracleError | RevocationRegistryError |
 *   GovernanceError} when a recognized contract error code is found
 * @throws {Error} when the error string does not match a known contract error
 *   pattern (re-thrown as-is)
 */
export function throwContractError(
  errorString: string,
  contractName:
    | "identity-oracle"
    | "credit-oracle"
    | "revocation-registry"
    | "governance",
): never {
  const code = parseContractErrorCode(errorString);
  const codeMap = ERROR_CODE_MAPS[contractName];
  const variantName = code !== null && codeMap ? codeMap[code] : undefined;
  const message =
    code !== null && variantName
      ? `${variantName} (code ${code})`
      : errorString;

  switch (contractName) {
    case "identity-oracle":
      throw new IdentityOracleError(code ?? 0, message);
    case "credit-oracle":
      throw new CreditOracleError(code ?? 0, message);
    case "revocation-registry":
      throw new RevocationRegistryError(code ?? 0, message);
    case "governance":
      throw new GovernanceError(code ?? 0, message);
  }
}

export class SDKError extends Error {
  constructor(
    public readonly code: SDKErrorCode,
    message: string,
    options?: {
      cause?: unknown;
      transactionHash?: string;
      resultXdr?: string;
    },
  ) {
    super(message);
    if (options?.cause !== undefined) {
      this.cause = options.cause;
    }
    this.transactionHash = options?.transactionHash;
    this.resultXdr = options?.resultXdr;
    this.name = "SDKError";
  }

  declare readonly cause?: unknown;
  declare readonly transactionHash?: string;
  declare readonly resultXdr?: string;
}

function isComputeCooldownActiveError(error: unknown): boolean {
  if (error === null || error === undefined) {
    return false;
  }

  if (typeof error === "number") {
    return error === 7;
  }

  const candidates: string[] = [];

  if (typeof error === "string") {
    candidates.push(error);
  } else if (typeof error === "object") {
    if ("code" in error) {
      const code = (error as { code?: unknown }).code;
      if (typeof code === "number" && code === 7) {
        return true;
      }
      if (typeof code === "string" && code.toLowerCase().includes("cooldown")) {
        return true;
      }
    }

    if ("message" in error) {
      const message = (error as { message?: unknown }).message;
      if (typeof message === "string") {
        candidates.push(message);
      }
    }
    if ("error" in error) {
      const nestedError = (error as { error?: unknown }).error;
      if (typeof nestedError === "string") {
        candidates.push(nestedError);
      } else if (nestedError && typeof nestedError === "object") {
        const nestedMessage = "message" in nestedError ? nestedError.message : undefined;
        if (typeof nestedMessage === "string") {
          candidates.push(nestedMessage);
        }
      }
    }
  }

  return candidates.some((candidate) => {
    const normalized = candidate.toLowerCase();
    return normalized.includes("cooldown") || parseContractErrorCode(candidate) === 7;
  });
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

/**
 * Network configurations for Stellar networks.
 */
const NETWORK_CONFIGS: Record<
  Exclude<NetworkType, "custom">,
  Partial<ProtocolConfig>
> = {
  testnet: {
    networkPassphrase: "Test SDF Network ; September 2015",
    rpcUrl: "https://soroban-testnet.stellar.org",
    simAccount: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  },
  mainnet: {
    networkPassphrase: "Public Global Stellar Network ; September 2015",
    rpcUrl: "https://soroban-rpc.mainnet.stellarchain.io",
    // Note: SIM_ACCOUNT for mainnet must be set explicitly to a funded account
    simAccount: "",
  },
  futurenet: {
    networkPassphrase: "Test SDF Future Network ; October 2022",
    rpcUrl: "https://rpc-futurenet.stellar.org",
    simAccount: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  },
};

/** A Stellar keypair, or a minimal object exposing a public key. */
export type KeypairLike = Keypair | { publicKey: string };

/**
 * Create a ProtocolConfig with network-specific defaults.
 *
 * @param network - Network type (testnet, mainnet, futurenet, custom)
 * @param overrides - Configuration overrides
 * @returns Complete ProtocolConfig with network defaults applied
 */
export function createNetworkConfig(
  network: NetworkType,
  overrides: Partial<ProtocolConfig> = {},
): Partial<ProtocolConfig> {
  if (network === "custom") {
    return overrides;
  }

  const networkDefaults = NETWORK_CONFIGS[network];
  return {
    ...networkDefaults,
    ...overrides,
  };
}

export type GovernanceInteger = number | bigint;

/**
 * Client for the governance contract's proposal and weight-management flow.
 *
 * A successful proposal passes through two independent timelocks: the
 * governance execution delay, followed by the credit-oracle's fixed
 * approximately 24-hour timelock. Callers must wait for the first delay before
 * `execute`, then wait for the credit-oracle pending record's effective ledger
 * before calling `applyWeights`.
 */
export class GovernanceClient {
  private readonly server: SorobanRpc.Server;

  constructor(
    private readonly config: ProtocolConfig,
    server?: SorobanRpc.Server,
  ) {
    this.server = server ?? new SorobanRpc.Server(config.rpcUrl);
  }

  /**
   * Create a scoring-weight proposal and return its on-chain ID.
   * Proposal IDs are 1-based: the first proposal has ID 1 and ID 0 is unused.
   *
   * This starts the governance voting window. If the proposal passes, callers
   * must still wait for its governance execution delay, call `execute`, wait
   * approximately 24 hours for the credit-oracle timelock, and then call
   * `applyWeights` before the new weights become active.
   */
  /**
   * Register a new voter with the specified weight.
   *
   * @param adminKeypair - Stellar keypair of the governance admin
   * @param voter - Stellar G... address of the voter
   * @param weight - Voting weight to assign
   * @returns Transaction hash after successful ledger confirmation
   */
  async registerVoter(
    adminKeypair: KeypairLike,
    voter: string,
    weight: bigint,
  ): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);
    const contract = this.governanceContract();
    const accountData = await this.server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "register_voter",
          new Address(publicKey).toScVal(),
          new Address(voter).toScVal(),
          nativeToScVal(weight, { type: "i128" }),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "governance");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(adminKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      this.server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      this.server,
      txHash,
      "registerVoter",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * Update the voting weight for a registered voter.
   *
   * @param adminKeypair - Stellar keypair of the governance admin
   * @param voter - Stellar G... address of the voter
   * @param weight - New voting weight (0 to deregister)
   * @returns Transaction hash after successful ledger confirmation
   */
  async updateVoterWeight(
    adminKeypair: KeypairLike,
    voter: string,
    weight: bigint,
  ): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);
    const contract = this.governanceContract();
    const accountData = await this.server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "update_voter_weight",
          new Address(publicKey).toScVal(),
          new Address(voter).toScVal(),
          nativeToScVal(weight, { type: "i128" }),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "governance");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(adminKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      this.server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      this.server,
      txHash,
      "updateVoterWeight",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * Set the contract-wide default quorum required for new proposals.
   *
   * @param adminKeypair - Stellar keypair of the governance admin
   * @param quorum - New default quorum requirement
   * @returns Transaction hash after successful ledger confirmation
   */
  async setQuorum(
    adminKeypair: KeypairLike,
    quorum: bigint,
  ): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);
    const contract = this.governanceContract();
    const accountData = await this.server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "set_quorum",
          new Address(publicKey).toScVal(),
          nativeToScVal(quorum, { type: "i128" }),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "governance");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(adminKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      this.server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      this.server,
      txHash,
      "setQuorum",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  async createProposal(
    proposerKeypair: KeypairLike,
    weights: ScoringWeights,
    votingPeriodLedgers: number,
    executionDelayLedgers: number,
    metadataCid: string,
  ): Promise<bigint> {
    const proposer = getPublicKey(proposerKeypair);
    const contract = this.governanceContract();
    const result = await this.submitSignedTransaction(
      proposerKeypair,
      contract.call(
        "create_proposal",
        new Address(proposer).toScVal(),
        scoringWeightsToScVal(weights),
        nativeToScVal(votingPeriodLedgers, { type: "u32" }),
        nativeToScVal(executionDelayLedgers, { type: "u32" }),
        nativeToScVal(metadataCid, { type: "string" }),
      ),
      "createProposal",
    );

    if (!result.retval) {
      throw new Error("createProposal returned no proposal ID");
    }
    return BigInt(scValToNative(result.retval) as bigint | number | string);
  }

  /**
   * Cast a weighted vote on an open proposal.
   *
   * Voting only affects the proposal's governance phase. A successful vote
   * does not start the credit-oracle timelock; that happens only after the
   * voting period and governance execution delay have elapsed and `execute`
   * succeeds.
   */
  async vote(
    voterKeypair: Keypair,
    proposalId: GovernanceInteger,
    voteFor: boolean,
    voteWeight: GovernanceInteger,
  ): Promise<string> {
    const voter = getPublicKey(voterKeypair);
    const contract = this.governanceContract();
    return (
      await this.submitSignedTransaction(
        voterKeypair,
        contract.call(
          "vote",
          new Address(voter).toScVal(),
          nativeToScVal(toUnsignedBigInt(proposalId), { type: "u64" }),
          nativeToScVal(voteFor),
          nativeToScVal(toPositiveBigInt(voteWeight), { type: "i128" }),
        ),
        "vote",
      )
    ).hash;
  }

  /**
   * Execute a proposal after voting and the governance execution delay finish.
   *
   * For a passing proposal, this queues the new weights in the credit-oracle;
   * it does not activate them. Callers must wait approximately 24 hours, or
   * until the credit-oracle pending record's `effective_ledger`, before calling
   * `applyWeights` to complete the second timelock.
   */
  async execute(
    payerKeypair: Keypair,
    proposalId: GovernanceInteger,
  ): Promise<string> {
    const contract = this.governanceContract();
    return (
      await this.submitSignedTransaction(
        payerKeypair,
        contract.call(
          "execute",
          nativeToScVal(toUnsignedBigInt(proposalId), { type: "u64" }),
        ),
        "execute",
      )
    ).hash;
  }

  /**
   * Apply weights queued by a previously executed passing proposal.
   *
   * This call must be made only after the credit-oracle's fixed timelock has
   * expired, approximately 24 hours after `execute` at the normal five-second
   * ledger cadence. Calling earlier is rejected by the credit-oracle.
   */
  async applyWeights(payerKeypair: Keypair): Promise<string> {
    const contract = this.governanceContract();
    return (
      await this.submitSignedTransaction(
        payerKeypair,
        contract.call("apply_weights"),
        "applyWeights",
      )
    ).hash;
  }

  /**
   * Fetch one governance proposal, or `null` when the ID is not present.
   *
   * An `executed` proposal may still have weights pending in the
   * credit-oracle. The new weights become active only after the second,
   * approximately 24-hour timelock and a successful `applyWeights` call.
   */
  async getProposal(
    proposalId: GovernanceInteger,
  ): Promise<GovernanceProposal | null> {
    const contract = this.governanceContract();
    const retval = await this.simulateRead(
      contract.call(
        "get_proposal",
        nativeToScVal(toUnsignedBigInt(proposalId), { type: "u64" }),
      ),
    );
    const native = scValToNative(retval);
    return native === null || native === undefined
      ? null
      : parseGovernanceProposal(native);
  }

  /**
   * Read `NextProposalId` counter from the governance contract's instance storage.
   *
   * @returns The next proposal ID as a `bigint`, or `1n` if uninitialized / not found.
   */
  async getNextProposalId(): Promise<bigint> {
    if (!this.config.governanceId?.trim()) {
      throw new Error("governanceId is required to use the governance client");
    }

    try {
      const contract = this.governanceContract();
      const address =
        typeof contract.address === "function"
          ? contract.address()
          : new Address(this.config.governanceId);
      const scAddress =
        typeof address.toScAddress === "function"
          ? address.toScAddress()
          : address.toScVal();

      if (
        typeof this.server.getLedgerEntries === "function" &&
        xdr?.LedgerKey?.contractData &&
        xdr?.LedgerKeyContractData &&
        xdr?.ScVal?.scvLedgerKeyContractInstance &&
        xdr?.ContractDataDurability?.persistent
      ) {
        const ledgerKey = xdr.LedgerKey.contractData(
          new xdr.LedgerKeyContractData({
            contract: scAddress as unknown as xdr.ScAddress,
            key: xdr.ScVal.scvLedgerKeyContractInstance(),
            durability: xdr.ContractDataDurability.persistent(),
          }),
        );
        const response = await this.server.getLedgerEntries(ledgerKey);
        if (response && response.entries && response.entries.length > 0) {
          const entry = response.entries[0] as unknown as { val: unknown };
          const entryVal = entry.val as Record<string, unknown>;
          const contractData =
            typeof entryVal.contractData === "function"
              ? (entryVal.contractData as () => unknown)()
              : entryVal.contractData;
          const contractDataRecord = contractData as Record<string, unknown>;
          const instanceVal =
            typeof contractDataRecord?.val === "function"
              ? (contractDataRecord.val as () => unknown)()
              : contractDataRecord?.val;
          const instanceRecord = instanceVal as Record<string, unknown>;
          const instance =
            typeof instanceRecord?.instance === "function"
              ? (instanceRecord.instance as () => unknown)()
              : instanceVal;
          const instRec = instance as Record<string, unknown>;
          const storage =
            typeof instRec?.storage === "function"
              ? (instRec.storage as () => unknown)()
              : instRec?.storage;
          if (Array.isArray(storage)) {
            for (const mapEntry of storage) {
              const mapEntryRecord = mapEntry as Record<string, unknown>;
              const keyScVal =
                typeof mapEntryRecord.key === "function"
                  ? (mapEntryRecord.key as () => unknown)()
                  : mapEntryRecord.key;
              const valScVal =
                typeof mapEntryRecord.val === "function"
                  ? (mapEntryRecord.val as () => unknown)()
                  : mapEntryRecord.val;
              const nativeKey = scValToNative(keyScVal as xdr.ScVal);
              if (
                nativeKey === "NextProposalId" ||
                (Array.isArray(nativeKey) && nativeKey[0] === "NextProposalId") ||
                (typeof nativeKey === "object" &&
                  nativeKey !== null &&
                  "NextProposalId" in nativeKey)
              ) {
                return BigInt(
                  scValToNative(valScVal as xdr.ScVal) as bigint | number | string,
                );
              }
            }
          }
        }
      }
    } catch {
      // Fallback if ledger entry query is unsupported or fails
    }

    return 1n;
  }

  /**
   * Fetch proposals by scanning the contract's monotonically increasing IDs.
   *
   * Reads `NextProposalId` from contract instance storage and iterates proposals
   * starting from `from` (default: 1n) up to `min(NextProposalId, from + limit)`.
   * When called without arguments, enumerates all proposals on-chain.
   *
   * Note: Gas and compute cost scales linearly with proposal count as each proposal
   * is retrieved via read-only simulation.
   *
   * @param from - Optional starting proposal ID (inclusive, default: 1n)
   * @param limit - Optional maximum number of proposals to fetch
   * @returns Array of fetched `GovernanceProposal` records
   */
  async listProposals(
    from?: GovernanceInteger,
    limit?: number,
  ): Promise<GovernanceProposal[]> {
    if (limit !== undefined && (!Number.isInteger(limit) || limit < 0)) {
      throw new Error("limit must be a non-negative integer");
    }

    if (limit === 0) {
      return [];
    }

    const startId = from !== undefined ? toUnsignedBigInt(from) : 1n;
    const nextProposalId = await this.getNextProposalId();

    let endId: bigint;
    if (limit !== undefined) {
      const targetEnd = startId + BigInt(limit);
      endId =
        nextProposalId > startId
          ? targetEnd < nextProposalId
            ? targetEnd
            : nextProposalId
          : targetEnd;
    } else {
      endId = nextProposalId > startId ? nextProposalId : startId;
    }

    const proposals: GovernanceProposal[] = [];
    for (let id = startId; id < endId; id += 1n) {
      const proposal = await this.getProposal(id);
      if (proposal) {
        proposals.push(proposal);
      }
    }
    return proposals;
  }

  private governanceContract(): Contract {
    if (!this.config.governanceId?.trim()) {
      throw new Error("governanceId is required to use the governance client");
    }
    return new Contract(this.config.governanceId);
  }

  private async simulateRead(operation: xdr.Operation): Promise<xdr.ScVal> {
    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(operation)
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "governance");
    }
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }
    const retval = sim.result?.retval;
    if (!retval) {
      throw new Error("No return value in simulation result");
    }
    return retval;
  }

  private async submitSignedTransaction(
    keypair: KeypairLike,
    operation: xdr.Operation,
    operationName: string,
  ): Promise<{ hash: string; retval?: xdr.ScVal }> {
    const publicKey = getPublicKey(keypair);
    const accountData = await this.server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(operation)
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "governance");
    }
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error(
        `${operationName} simulation returned unexpected response`,
      );
    }

    const retval = sim.result?.retval;
    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(keypair as Keypair);
    const response = await this.server.sendTransaction(preparedTx);
    if (response.status !== "PENDING") {
      throw new Error(
        `${operationName} transaction submission failed: ${response.errorResult}`,
      );
    }

    await waitForTransactionConfirmation(
      this.server,
      response.hash,
      operationName,
    );
    return { hash: response.hash, retval };
  }
}

export class StellarDIDCreditSDK {
  private server: SorobanRpc.Server;
  public readonly governance: GovernanceClient;

  constructor(config: ProtocolConfig) {
    // Apply network defaults if network is specified but URL fields are missing
    if (config.network && config.network !== "custom") {
      const networkDefaults = NETWORK_CONFIGS[config.network];
      this.config = {
        ...networkDefaults,
        ...config,
      } as ProtocolConfig;
    } else {
      this.config = config;
    }

    this.server = new SorobanRpc.Server(this.config.rpcUrl, {
      allowHttp: this.config.rpcUrl.startsWith("http://") || this.config.rpcUrl.startsWith("http://localhost"),
    });
    this.governance = new GovernanceClient(this.config, this.server);
  }

  private config: ProtocolConfig;

  /**
   * Anchor a DID document on-chain by storing its IPFS CID.
   *
   * Submits a signed transaction to the identity-oracle contract. Requires the subject
   * keypair to authorize the operation.
   *
   * @param subjectKeypair - Stellar keypair of the subject (private + public key)
   * @param didDocCid - IPFS CID of the DID document (e.g. "Qm...")
   * @param subjectAddress - Optional Stellar G... address of the subject for validation
   * @returns Transaction hash after successful ledger confirmation
   * @throws Error if subjectAddress is provided and does not match subjectKeypair's public key
   */
  async anchorDID(
    subjectKeypair: KeypairLike,
    didDocCid: string,
    subjectAddress?: string,
  ): Promise<string> {
    const publicKey =
      typeof subjectKeypair.publicKey === "function"
        ? subjectKeypair.publicKey()
        : subjectKeypair.publicKey;

    if (subjectAddress && publicKey !== subjectAddress) {
      throw new Error("subjectKeypair public key does not match subject");
    }

    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);

    // Get the current account sequence number
    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "anchor_did",
          new Address(publicKey).toScVal(),
          nativeToScVal(didDocCid),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    // Simulate to ensure the call succeeds
    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    // Apply simulation result and prepare the transaction
    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(subjectKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      "anchorDID",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * Issue a verifiable credential by anchoring its hash on-chain.
   *
   * Submits a signed transaction to the identity-oracle contract. Requires the issuer
   * keypair to authorize the operation. The issuer must be registered with the contract.
   *
   * @param issuerKeypair - Stellar keypair of the credential issuer
   * @param subjectAddress - Stellar G... address of the credential subject
   * @param vcHash - SHA-256 hash of the verifiable credential (must be exactly 32 bytes)
   * @returns Transaction hash after successful ledger confirmation
   */
  async issueVC(
    issuerKeypair: KeypairLike,
    subjectAddress: string,
    vcHash: Buffer,
    type?: string,
  ): Promise<string> {
    if (vcHash.length !== 32) {
      throw new Error("vcHash must be exactly 32 bytes");
    }

    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);

    const publicKey =
      typeof issuerKeypair.publicKey === "function"
        ? issuerKeypair.publicKey()
        : issuerKeypair.publicKey;

    // Get the current account sequence number
    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    // Convert vcHash Buffer to ScVal
    const hashScVal = nativeToScVal(new Uint8Array(vcHash), { type: "bytes" });

    const operation = type
      ? contract.call(
          "anchor_vc_typed",
          new Address(publicKey).toScVal(),
          new Address(subjectAddress).toScVal(),
          hashScVal,
          nativeToScVal(type),
        )
      : contract.call(
          "anchor_vc",
          new Address(publicKey).toScVal(),
          new Address(subjectAddress).toScVal(),
          hashScVal,
        );

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(operation)
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    // Simulate to ensure the call succeeds
    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    // Apply simulation result and prepare the transaction
    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(issuerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      "issueVC",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * Anchor multiple verifiable credentials in sequential transactions.
   *
   * Entries are submitted in chunks of at most 10 contract operations. A failed
   * chunk is recorded in the returned BatchResult and does not stop later chunks.
   *
   * @param issuerKeypair - Stellar keypair of the credential issuer
   * @param entries - Subjects, VC hashes, and optional credential type labels
   * @returns BatchResult with per-chunk status and transaction hashes
   */
  async batchAnchorVCs(
    issuerKeypair: KeypairLike,
    entries: { subject: string; vcHash: Buffer; type?: string }[],
  ): Promise<BatchResult> {
    for (const entry of entries) {
      if (entry.vcHash.length !== 32) {
        throw new SDKError(
          "INVALID_VC_HASH",
          "Each vcHash must be exactly 32 bytes",
        );
      }
    }

    const result: BatchResult = {
      success: true,
      failedChunks: 0,
      transactionHashes: [],
      results: [],
    };

    let chunkIndex = 0;
    for (let i = 0; i < entries.length; i += BATCH_ANCHOR_MAX_SIZE) {
      const chunk = entries.slice(i, i + BATCH_ANCHOR_MAX_SIZE);
      try {
        const transactionHash = await this.submitBatchAnchorChunk(
          issuerKeypair,
          chunk,
        );
        result.transactionHashes.push(transactionHash);
        result.results.push({
          chunkIndex,
          vcHashes: chunk.map((entry) => entry.vcHash),
          status: "success",
          transactionHash,
        });
      } catch (error) {
        result.success = false;
        result.failedChunks += 1;
        result.results.push({
          chunkIndex,
          vcHashes: chunk.map((entry) => entry.vcHash),
          status: "failed",
          error:
            error instanceof SDKError
              ? error
              : new SDKError(
                  "TRANSACTION_FAILED",
                  `batchAnchorVCs chunk failed: ${getErrorMessage(error)}`,
                  { cause: error },
                ),
        });
      }
      chunkIndex += 1;
    }

    return result;
  }

  /**
   * Compute and persist a subject's credit score, then return the computed score.
   *
   * Submits a signed transaction to the credit-oracle contract, waits for ledger
   * confirmation, then fetches the persisted score via `getScore` and returns
   * the numeric score value.
   *
   * **Note on Cooldowns:** The `compute_score` contract method is protected by a
   * cooldown period (`ComputeCooldownLedgers`). If this method is called while the
   * cooldown is active (or immediately after a fresh deployment before the initial
   * cooldown has passed), the transaction will fail and throw an `SDKError` with
   * code `COOLDOWN_ACTIVE`.
   *
   * @param payerKeypair - Stellar keypair (or object with publicKey) paying the transaction fee
   * @param subjectAddress - Stellar G... address of the subject
   * @returns The computed score number (300–850)
   * @throws SDKError with code `COOLDOWN_ACTIVE` if the cooldown period is active
   * @throws SDKError with code `TRANSACTION_FAILED` if the transaction fails
   * @throws SDKError with code `TRANSACTION_TIMEOUT` if confirmation times out
   */
  async computeScore(
    payerKeypair: KeypairLike,
    subjectAddress: string,
  ): Promise<number> {
    const contract = new Contract(this.config.creditOracleId);

    const publicKey = getPublicKey(payerKeypair);

    const accountData = await this.server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call("compute_score", new Address(subjectAddress).toScVal()),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      if (isComputeCooldownActiveError(sim.error)) {
        throw new SDKError(
          "COOLDOWN_ACTIVE",
          "Cooldown period is active. Please wait for the cooldown ledgers to pass before recomputing the score.",
        );
      }
      throwContractError(sim.error ?? "Simulation failed", "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new SDKError(
        "TRANSACTION_FAILED",
        "Simulation returned unexpected response",
      );
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(payerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      this.server,
      preparedTx,
      this.config.maxRetries,
      (submissionResponse) => {
        if (
          submissionResponse.errorResult &&
          isComputeCooldownActiveError(submissionResponse.errorResult)
        ) {
          return new SDKError(
            "COOLDOWN_ACTIVE",
            "Cooldown period is active. Please wait for the cooldown ledgers to pass before recomputing the score.",
          );
        }
        return new SDKError(
          "TRANSACTION_FAILED",
          `Transaction submission failed: ${String(submissionResponse.errorResult)}`,
        );
      },
    );

    try {
      await waitForTransactionConfirmation(
        this.server,
        txHash,
        "computeScore",
        getConfirmationTimeoutMs(this.config),
        getTransactionPollIntervalMs(this.config),
      );
    } catch (error) {
      if (isComputeCooldownActiveError(error)) {
        throw new SDKError(
          "COOLDOWN_ACTIVE",
          "Cooldown period is active. Please wait for the cooldown ledgers to pass before recomputing the score.",
        );
      }
      throw error;
    }

    try {
      const score = await this.getScore(subjectAddress);
      if (!score) {
        throw new ScoreNotComputedError(subjectAddress);
      }
      return score.score;
    } catch (error) {
      if (error instanceof SDKError) {
        throw error;
      }
      const message = error instanceof Error ? error.message : String(error);
      throw new SDKError(
        "TRANSACTION_FAILED",
        `computeScore transaction succeeded and was confirmed, but fetching the stored score for ${subjectAddress} failed: ${message}`,
      );
    }
  }

  /**
   * Fetch the on-chain ScoreRecord for a subject address from the credit-oracle.
   *
   * Uses a read-only simulation (no signing required) against the configured RPC endpoint.
   *
   * @param subjectAddress - Stellar G... address of the subject
   * @returns Parsed ScoreRecord, or null if the score has not been computed
   */
  async getScore(subjectAddress: string): Promise<ScoreRecord | null> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    let attempts = 0;
    const maxAttempts = (this.config.maxRetries ?? 0) + 1;

    while (attempts < maxAttempts) {
      const tx = new TransactionBuilder(sourceAccount, {
        fee: this.config.baseFee || BASE_FEE,
        networkPassphrase: this.config.networkPassphrase,
      })
        .addOperation(
          contract.call("get_score", new Address(subjectAddress).toScVal()),
        )
        .setTimeout(this.config.timeoutSeconds ?? 30)
        .build();

      const sim = await server.simulateTransaction(tx);

      if (SorobanRpc.Api.isSimulationError(sim)) {
        if (sim.error && sim.error.includes("score not computed")) {
          return null;
        }
        throwContractError(sim.error, "credit-oracle");
      }

      if (SorobanRpc.Api.isSimulationSuccess(sim)) {
        const resultScVal = sim.result?.retval;
        if (!resultScVal) {
          throw new Error("No return value in simulation result");
        }
        return parseScoreRecord(resultScVal);
      }

      attempts++;
      if (attempts < maxAttempts) {
        await new Promise((resolve) => setTimeout(resolve, 500 * attempts));
      }
    }

    throw new Error("Simulation returned unexpected response");
  }

  /** Fetch a subject's dispute record for one score input, or null if absent. */
  async getDispute(
    subjectAddress: string,
    inputKey: string,
  ): Promise<DisputeRecord | null> {
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "get_dispute",
          new Address(subjectAddress).toScVal(),
          nativeToScVal(inputKey, { type: "symbol" }),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const retval = sim.result?.retval;
    if (!retval) {
      throw new Error("No return value in simulation result");
    }
    const native = scValToNative(retval);
    return native === null || native === undefined
      ? null
      : parseDisputeRecord(native);
  }

  /** List the latest dispute record for each disputed score input of a subject. */
  async listDisputes(subjectAddress: string): Promise<DisputeRecord[]> {
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "list_disputes",
          new Address(subjectAddress).toScVal(),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const retval = sim.result?.retval;
    if (!retval) {
      throw new Error("No return value in simulation result");
    }
    const native = scValToNative(retval);
    if (native === null || native === undefined) {
      return [];
    }
    if (!Array.isArray(native)) {
      throw new Error("list_disputes returned an invalid result");
    }
    return native.map(parseDisputeRecord);
  }

  /**
   * Fetch the DID document CID anchored for a subject address from the identity-oracle.
   *
   * Uses a read-only simulation (no signing required) against the configured RPC endpoint.
   *
   * @param subjectAddress - Stellar G... address of the subject
   * @returns The IPFS CID of the anchored DID document, or null if no DID is anchored
   */
  async getDIDDocument(subjectAddress: string): Promise<string | null> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "get_did_document",
          new Address(subjectAddress).toScVal(),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const native = scValToNative(resultScVal);
    // Option<String> — null/undefined means no DID anchored
    if (native === null || native === undefined) {
      return null;
    }
    return native as string;
  }

  /**
   * Revoke a verifiable credential by its hash.
   *
   * The issuer signs one transaction calling `revocation_registry.revoke`.
   * The registry is responsible for synchronizing the identity-oracle state.
   * A submitted transaction is polled until it succeeds, fails, or reaches
   * the configured confirmation deadline.
   *
   * @param issuerKeypair - Stellar keypair of the credential issuer
   * @param vcHash - SHA-256 hash of the verifiable credential (must be exactly 32 bytes)
   * @returns Transaction hash after successful ledger confirmation
   * @throws SDKError with code `INVALID_VC_HASH` for a non-32-byte hash
   * @throws SDKError with code `NOT_REGISTERED_ISSUER` for `IssuerMismatch`
   */
  async revokeVC(issuerKeypair: KeypairLike, vcHash: Buffer): Promise<string> {
    if (vcHash.length !== 32) {
      throw new SDKError("INVALID_VC_HASH", "vcHash must be exactly 32 bytes");
    }

    if (!this.config.revocationRegistryId.trim()) {
      throw new SDKError(
        "MISSING_REVOCATION_REGISTRY",
        "revocationRegistryId is required to revoke a VC",
      );
    }

    const server = this.server;
    const registryContract = new Contract(this.config.revocationRegistryId);

    const publicKey =
      typeof issuerKeypair.publicKey === "function"
        ? issuerKeypair.publicKey()
        : issuerKeypair.publicKey;

    // Get the current account sequence number
    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    // Convert vcHash Buffer to ScVal
    const hashScVal = nativeToScVal(new Uint8Array(vcHash), { type: "bytes" });

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        registryContract.call(
          "revoke",
          new Address(publicKey).toScVal(),
          hashScVal,
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    // Simulate to ensure the call succeeds
    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "revocation-registry");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new SDKError(
        "TRANSACTION_FAILED",
        "revokeVC simulation returned an unexpected response; no revocation state was changed",
      );
    }

    // Apply simulation result and prepare the transaction
    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(issuerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        createRevokeError(
          `revokeVC submission failed; no revocation was applied: ${response.errorResult}`,
          response.errorResult,
        ),
    );

    try {
      await waitForTransactionConfirmation(
        server,
        txHash,
        "revokeVC",
        getConfirmationTimeoutMs(this.config),
        getTransactionPollIntervalMs(this.config),
      );
    } catch (error) {
      throw createRevokeError(
        `revokeVC failed; the atomic transaction rolled back both registry and identity-oracle changes: ${getErrorMessage(error)}`,
        error,
      );
    }

    return txHash;
  }

  /**
   * Revoke multiple verifiable credentials in one or more batched transactions.
   *
   * The registry batch limit is read from get_batch_limit when available and
   * falls back to 50 if that read fails or the method is not implemented.
   * Chunks are submitted sequentially and confirmed before the next chunk
   * starts. Partial failures are reported in the returned BatchResult.
   *
   * @param issuerKeypair - Stellar keypair of the credential issuer
   * @param vcHashes - SHA-256 hashes of verifiable credentials (each exactly 32 bytes)
   * @returns BatchResult with per-chunk status and transaction hashes
   */
  async batchRevokeVC(
    issuerKeypair: KeypairLike,
    vcHashes: Buffer[],
  ): Promise<BatchResult> {
    if (!this.config.revocationRegistryId.trim()) {
      throw new SDKError(
        "MISSING_REVOCATION_REGISTRY",
        "revocationRegistryId is required to revoke VCs",
      );
    }

    for (const vcHash of vcHashes) {
      if (vcHash.length !== 32) {
        throw new SDKError(
          "INVALID_VC_HASH",
          "Each vcHash must be exactly 32 bytes",
        );
      }
    }

    if (vcHashes.length === 0) {
      return {
        success: true,
        failedChunks: 0,
        transactionHashes: [],
        results: [],
      };
    }

    let maxBatchSize = 50;
    try {
      const limitContract = new Contract(this.config.revocationRegistryId);
      const limitSource = new Account(this.config.simAccount, "0");
      const limitTx = new TransactionBuilder(limitSource, {
        fee: this.config.baseFee ?? BASE_FEE,
        networkPassphrase: this.config.networkPassphrase,
      })
        .addOperation(limitContract.call("get_batch_limit"))
        .setTimeout(this.config.timeoutSeconds ?? 30)
        .build();
      const limitSim = await this.server.simulateTransaction(limitTx);
      if (
        SorobanRpc.Api.isSimulationSuccess(limitSim) &&
        limitSim.result?.retval
      ) {
        const parsedLimit = Number(scValToNative(limitSim.result.retval));
        if (Number.isInteger(parsedLimit) && parsedLimit > 0) {
          maxBatchSize = parsedLimit;
        }
      }
    } catch {
      // get_batch_limit is optional; fall back to 50.
    }

    const result: BatchResult = {
      success: true,
      failedChunks: 0,
      transactionHashes: [],
      results: [],
    };

    let chunkIndex = 0;
    for (let i = 0; i < vcHashes.length; i += maxBatchSize) {
      const chunk = vcHashes.slice(i, i + maxBatchSize);
      try {
        const transactionHash = await this.submitBatchRevokeChunk(
          issuerKeypair,
          chunk,
        );
        result.transactionHashes.push(transactionHash);
        result.results.push({
          chunkIndex,
          vcHashes: chunk,
          status: "success",
          transactionHash,
        });
      } catch (error) {
        result.success = false;
        result.failedChunks += 1;
        result.results.push({
          chunkIndex,
          vcHashes: chunk,
          status: "failed",
          error:
            error instanceof SDKError
              ? error
              : createRevokeError(
                  `batchRevokeVC chunk failed: ${getErrorMessage(error)}`,
                  error,
                ),
        });
      }
      chunkIndex += 1;
    }

    return result;
  }

  /**
   * Check if a subject has voluntarily deactivated their identity.
   *
   * Uses a read-only simulation against the identity-oracle contract.
   *
   * @param subjectAddress - Stellar G... address of the subject
   * @returns true if subject has deactivated their identity
   */
  async isDeactivated(subjectAddress: string): Promise<boolean> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);

    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call("is_deactivated", new Address(subjectAddress).toScVal()),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return scValToNative(resultScVal) as boolean;
  }

  /**
   * Re-activate a previously deactivated identity.
   *
   * Submits a signed transaction to the identity-oracle contract. Requires the subject
   * keypair to authorize the operation.
   *
   * @param subjectKeypair - Stellar keypair of the subject
   * @returns Transaction hash after successful ledger confirmation
   */
  async reactivateIdentity(subjectKeypair: KeypairLike): Promise<string> {
    const publicKey = getPublicKey(subjectKeypair);

    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);

    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "reactivate_identity",
          new Address(publicKey).toScVal(),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(subjectKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      "reactivateIdentity",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * Check if a subject address has at least one non-revoked verifiable credential.
   *
   * Uses a read-only simulation against the identity-oracle contract.
   *
   * @param subjectAddress - Stellar G... address of the subject
   * @returns true if subject has ≥ 1 non-revoked credential
   */
  async isVerified(subjectAddress: string): Promise<boolean> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);

    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call("is_verified", new Address(subjectAddress).toScVal()),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return scValToNative(resultScVal) as boolean;
  }

  /**
   * Verify whether a subject has a matching active verifiable credential anchor.
   *
   * Uses a read-only simulation against the identity-oracle contract.
   *
   * @param subjectAddress - Stellar G... address of the credential subject
   * @param vcHash - SHA-256 hash of the verifiable credential (must be exactly 32 bytes)
   * @returns true if the subject has an active, non-revoked VC with the given hash
   */
  async verifyVC(subjectAddress: string, vcHash: Buffer): Promise<boolean> {
    if (vcHash.length !== 32) {
      throw new Error("vcHash must be exactly 32 bytes");
    }

    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const hashScVal = nativeToScVal(new Uint8Array(vcHash), { type: "bytes" });

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "verify_vc",
          new Address(subjectAddress).toScVal(),
          hashScVal,
        ),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      if (isVerifyVCNegativeSimulationError(sim.error)) {
        return false;
      }
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const native = scValToNative(resultScVal);
    if (typeof native !== "boolean") {
      throw new Error("verify_vc returned a non-boolean result");
    }

    return native;
  }

  /**
   * Returns the number of active (non-revoked) verifiable credentials for a subject.
   *
   * Uses a read-only simulation against the identity-oracle contract.
   *
   * @param subjectAddress - Stellar G... address of the subject
   * @returns The count of active non-revoked VCs
   */
  async getVCCount(subjectAddress: string): Promise<number> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "get_active_vc_count",
          new Address(subjectAddress).toScVal(),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const count = scValToNative(resultScVal);
    if (typeof count !== "number" || !Number.isInteger(count) || count < 0) {
      throw new Error("get_active_vc_count returned an invalid count");
    }

    return count;
  }

  /** Check whether a credential hash has been revoked. */
  async isRevoked(vcHash: Buffer): Promise<boolean> {
    if (vcHash.length !== 32) throw new Error("vcHash must be exactly 32 bytes");
    const contract = new Contract(this.config.revocationRegistryId);
    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    }).addOperation(contract.call("is_revoked", nativeToScVal(new Uint8Array(vcHash), { type: "bytes" })))
      .setTimeout(this.config.timeoutSeconds ?? 30).build();
    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) throwContractError(sim.error, "revocation-registry");
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) throw new Error("Simulation returned unexpected response");
    const result = sim.result?.retval;
    if (!result) throw new Error("No return value in simulation result");
    const value = scValToNative(result);
    if (typeof value !== "boolean") throw new Error("is_revoked returned a non-boolean result");
    return value;
  }

  /** Return the issuer that revoked a credential, or null when it is not revoked. */
  async getRevocationRecord(vcHash: Buffer): Promise<string | null> {
    if (vcHash.length !== 32) throw new Error("vcHash must be exactly 32 bytes");
    const contract = new Contract(this.config.revocationRegistryId);
    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    }).addOperation(contract.call("get_revocation_record", nativeToScVal(new Uint8Array(vcHash), { type: "bytes" })))
      .setTimeout(this.config.timeoutSeconds ?? 30).build();
    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) throwContractError(sim.error, "revocation-registry");
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) throw new Error("Simulation returned unexpected response");
    const result = sim.result?.retval;
    if (!result) throw new Error("No return value in simulation result");
    const value = scValToNative(result);
    if (value === null || value === undefined) return null;
    if (typeof value !== "string") throw new Error("get_revocation_record returned an invalid issuer");
    return value;
  }

  /** Return the number of credentials revoked by an issuer. */
  async getRevocationCount(issuer: string): Promise<number> {
    const contract = new Contract(this.config.revocationRegistryId);
    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    }).addOperation(contract.call("get_revocation_count", new Address(issuer).toScVal()))
      .setTimeout(this.config.timeoutSeconds ?? 30).build();
    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) throwContractError(sim.error, "revocation-registry");
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) throw new Error("Simulation returned unexpected response");
    const result = sim.result?.retval;
    if (!result) throw new Error("No return value in simulation result");
    const count = scValToNative(result);
    if (typeof count !== "number" || !Number.isInteger(count) || count < 0) throw new Error("get_revocation_count returned an invalid count");
    return count;
  }

  /**
   * Fetch the list of verifiable credential anchors for a subject from the
   * identity-oracle, including revoked entries.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @param subjectAddress - Stellar G... address of the subject
   * @returns Array of VCRecord entries, or an empty array if the subject has
   *          no anchored credentials
   */
  async getVCs(subjectAddress: string): Promise<VCRecord[]> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call("get_vc_details", new Address(subjectAddress).toScVal()),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return parseVCRecordList(resultScVal);
  }

  /**
   * List all verifiable credential records for a subject, including revoked ones.
   *
   * Alias for `getVCs` for CLI/SDK consumers expecting `listVCs`.
   *
   * @param subjectAddress - Stellar G... address of the subject
   * @returns Array of VCRecord entries, or an empty array if none exist
   */
  async listVCs(subjectAddress: string): Promise<VCRecord[]> {
    return this.getVCs(subjectAddress);
  }

  /**
   * List a page of credential hashes revoked by an issuer.
   *
   * Uses a read-only simulation against the revocation-registry contract.
   *
   * @param issuer - Stellar G... address of the issuer
   * @param page - Zero-based page number
   * @param limit - Maximum number of hashes to return (capped at 100)
   * @returns A page of revoked credential hashes as Buffers
   */
  async listRevokedByIssuer(
    issuer: string,
    page = 0,
    limit = 100,
  ): Promise<Buffer[]> {
    const server = this.server;
    const contract = new Contract(this.config.revocationRegistryId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "list_revoked_for_issuer",
          new Address(issuer).toScVal(),
          nativeToScVal(page, { type: "u32" }),
          nativeToScVal(limit, { type: "u32" }),
        ),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "revocation-registry");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const native = scValToNative(resultScVal);
    if (!Array.isArray(native)) {
      throw new Error("list_revoked_for_issuer returned an invalid result");
    }
    return native.map((hash) => Buffer.from(hash as Uint8Array));
  }

  /**
   * Fetch the credential type label anchored for a subject's VC hash from the
   * identity-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @param subjectAddress - Stellar G... address of the credential subject
   * @param vcHash - SHA-256 hash of the verifiable credential (must be exactly 32 bytes)
   * @returns The credential type label (e.g. "generic", "kyc", "employment")
   */
  async getCredentialType(
    subjectAddress: string,
    vcHash: Buffer,
  ): Promise<string> {
    if (vcHash.length !== 32) {
      throw new Error("vcHash must be exactly 32 bytes");
    }

    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const hashScVal = nativeToScVal(new Uint8Array(vcHash), { type: "bytes" });

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "get_vc_credential_type",
          new Address(subjectAddress).toScVal(),
          hashScVal,
        ),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return String(scValToNative(resultScVal));
  }

  /**
   * Fetch a subject's 30-day transaction statistics from the credit-oracle.
   *
   * @param subjectAddress - Stellar public-key address of the subject
   * @returns Transaction volume (in stroops), transaction count, and average
   * counterparties, or null if no statistics are recorded for the subject
   */
  async getTxStats(subjectAddress: string): Promise<TxStats | null> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call("get_tx_stats", new Address(subjectAddress).toScVal()),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const native = scValToNative(resultScVal);
    if (native === null || native === undefined) {
      return null;
    }
    const raw = native as Record<string, unknown>;
    return {
      volume30d: BigInt(raw["volume_30d"] as bigint),
      txCount30d: Number(raw["tx_count_30d"]),
      avgCounterparties: Number(raw["avg_counterparties"]),
    };
  }

  /**
   * Fetch a subject's repayment record from the credit-oracle.
   *
   * Legacy V1 records contain only the on-time and total counts, so their
   * cumulative repaid amount is returned as `0n`.
   *
   * @param subjectAddress - Stellar address of the subject
   * @returns The repayment record, or `null` if no record exists
   */
  async getRepaymentRecord(subjectAddress: string): Promise<RepaymentRecord | null> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call("get_repayment_record", new Address(subjectAddress).toScVal()),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const native = scValToNative(resultScVal);
    if (native === null || native === undefined) {
      return null;
    }
    const raw = native as Record<string, unknown>;
    return {
      onTimeCount: Number(raw["on_time_count"]),
      totalCount: Number(raw["total_count"]),
      totalRepaid:
        raw["total_repaid"] === undefined || raw["total_repaid"] === null
          ? 0n
          : BigInt(raw["total_repaid"] as bigint),
    };
  }

  /**
   * Fetch the recency decay configuration currently active on the credit-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns The current RecencyDecayConfig
   */
  async getRecencyDecayConfig(): Promise<RecencyDecayConfig> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("get_recency_decay"))
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return parseRecencyDecayConfig(resultScVal);
  }

  /** Get the current compute-score cooldown in ledgers. */
  async getComputeCooldownLedgers(): Promise<number> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const tx = new TransactionBuilder(new Account(this.config.simAccount, "0"), {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("get_compute_cooldown_ledgers"))
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();
    const sim = await server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) throwContractError(sim.error, "credit-oracle");
    if (!SorobanRpc.Api.isSimulationSuccess(sim) || !sim.result?.retval) {
      throw new Error("Simulation returned unexpected response");
    }
    return Number(scValToNative(sim.result.retval));
  }

  /** Set the compute-score cooldown in ledgers. Requires the admin keypair. */
  async setComputeCooldownLedgers(adminKeypair: KeypairLike, ledgers: number): Promise<string> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const publicKey = getPublicKey(adminKeypair);
    const accountData = await server.getAccount(publicKey);
    const tx = new TransactionBuilder(new Account(publicKey, accountData.sequenceNumber()), {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("set_compute_cooldown_ledgers", new Address(publicKey).toScVal(), nativeToScVal(ledgers, { type: "u32" })))
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();
    const sim = await server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) throwContractError(sim.error, "credit-oracle");
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) throw new Error("Simulation returned unexpected response");
    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(adminKeypair as Keypair);
    const txHash = await sendTransactionWithRetry(server, preparedTx, this.config.maxRetries, (response) => new Error(`Transaction submission failed: ${response.errorResult}`));
    await waitForTransactionConfirmation(server, txHash, "setComputeCooldownLedgers", getConfirmationTimeoutMs(this.config), getTransactionPollIntervalMs(this.config));
    return txHash;
  }

  /**
   * Update the recency decay configuration on the credit-oracle.
   *
   * Submits a signed transaction. Requires the admin keypair.
   *
   * @param adminKeypair - Stellar keypair of the contract admin
   * @param config - The new RecencyDecayConfig to apply
   * @returns Transaction hash after successful ledger confirmation
   */
  async setRecencyDecayConfig(
    adminKeypair: KeypairLike,
    config: RecencyDecayConfig,
  ): Promise<string> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);

    const publicKey = getPublicKey(adminKeypair);
    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "set_recency_decay",
          new Address(publicKey).toScVal(),
          nativeToScVal(config.enabled),
          nativeToScVal(config.decayBpsPerDay, { type: "u32" }),
          nativeToScVal(config.minRecencyBps, { type: "u32" })
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(adminKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      "setRecencyDecayConfig",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * Get the weight multiplier in basis points for a credential type.
   *
   * @param credentialType - The credential type label (e.g. "kyc", "employment")
   * @returns Weight in basis points (default 100)
   */
  async getCredentialTypeWeight(credentialType: string): Promise<number> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "get_credential_type_weight",
          nativeToScVal(credentialType),
        ),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return Number(scValToNative(resultScVal));
  }

  /**
   * Set the weight multiplier in basis points for a credential type.
   *
   * @param adminKeypair - Stellar keypair of the contract admin
   * @param credentialType - The credential type label
   * @param weightBps - Weight in basis points
   * @returns Transaction hash after successful ledger confirmation
   */
  async setCredentialTypeWeight(
    adminKeypair: KeypairLike,
    credentialType: string,
    weightBps: number,
  ): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);

    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);

    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "set_credential_type_weight",
          new Address(publicKey).toScVal(),
          nativeToScVal(credentialType),
          nativeToScVal(weightBps, { type: "u32" }),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(adminKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      "setCredentialTypeWeight",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * List known credential types and their configured weights.
   *
   * @param types - Optional list of credential types to query (defaults to standard types)
   * @returns Array of credential types and their weights in basis points
   */
  async listCredentialTypeWeights(
    types: string[] = ["generic", "kyc", "employment", "education", "income"],
  ): Promise<CredentialTypeWeight[]> {
    const results: CredentialTypeWeight[] = [];
    for (const t of types) {
      try {
        const weight = await this.getCredentialTypeWeight(t);
        results.push({ type: t, weight });
      } catch {
        // Skip types that fail to query
      }
    }
    return results;
  }

  /**
   * Fetch the scoring weights currently configured on the credit-oracle contract.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns The current ScoringWeights configuration
   */
  async getWeights(): Promise<ScoringWeights> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("get_scoring_weights"))
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return parseScoringWeights(resultScVal);
  }

  /**
   * Fetch scoring weights queued for activation on the credit-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns Pending weights and their effective ledger, or null when none exist
   */
  async getPendingWeights(): Promise<PendingWeights | null> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("get_pending_weights"))
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const native = scValToNative(resultScVal);
    if (native === null || native === undefined) {
      return null;
    }
    if (typeof native !== "object") {
      throw new Error("get_pending_weights returned an invalid result");
    }

    const raw = native as Record<string, unknown>;
    const rawWeights = raw["weights"];
    if (
      rawWeights === null ||
      rawWeights === undefined ||
      typeof rawWeights !== "object"
    ) {
      throw new Error("get_pending_weights returned invalid weights");
    }
    const weights = rawWeights as Record<string, unknown>;

    return {
      weights: {
        vcWeight: Number(weights["vc_weight"]),
        txWeight: Number(weights["tx_weight"]),
        repaymentWeight: Number(weights["repayment_weight"]),
      },
      effectiveLedger: Number(raw["effective_ledger"]),
    };
  }

  /**
   * Fetch aggregate protocol counters from the identity-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns Totals for anchored DIDs, anchored VCs, and revoked VCs
   */
  async getIdentityProtocolStats(): Promise<IdentityProtocolStats> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("get_protocol_stats"))
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return parseIdentityProtocolStats(resultScVal);
  }

  /**
   * Fetch aggregate protocol counters from the credit-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns Totals for scored subjects and recorded repayments
   */
  async getCreditProtocolStats(): Promise<CreditProtocolStats> {
    const server = this.server;
    const contract = new Contract(this.config.creditOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("get_protocol_stats"))
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "credit-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return parseCreditProtocolStats(resultScVal);
  }

  /**
   * Get the weight multiplier in basis points for an issuer.
   *
   * @param issuer - The issuer address (Stellar G...)
   * @returns Weight in basis points (default 100)
   */
  async getIssuerTier(issuer: string): Promise<number> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call("get_issuer_tier", new Address(issuer).toScVal()),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return Number(scValToNative(resultScVal));
  }

  /**
   * Set the weight multiplier in basis points for an issuer.
   *
   * @param adminKeypair - Stellar keypair of the contract admin
   * @param issuer - The issuer address
   * @param weightBps - Weight in basis points
   * @returns Transaction hash after successful ledger confirmation
   */
  async setIssuerTier(
    adminKeypair: KeypairLike,
    issuer: string,
    weightBps: number,
  ): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "set_issuer_tier",
          new Address(publicKey).toScVal(),
          new Address(issuer).toScVal(),
          nativeToScVal(weightBps, { type: "u32" }),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(adminKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      "setIssuerTier",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * List all registered issuers and their trust multiplier tiers.
   *
   * @returns Array of IssuerTier objects containing issuer address, bps, and multiplier string
   */
  async listIssuerTiers(): Promise<IssuerTier[]> {
    const issuers = await this.listIssuers();
    const results: IssuerTier[] = [];
    for (const issuer of issuers) {
      try {
        const bps = await this.getIssuerTier(issuer);
        results.push({
          issuer,
          bps,
          multiplier: `${bps} bps = ${(bps / 100).toFixed(2)}x`,
        });
      } catch {
        // Skip issuers that fail to query
      }
    }
    return results;
  }

  /**
   * Returns the list of all currently registered (non-deregistered) trusted issuers.
   *
   * Calls `list_issuers` on the identity-oracle contract via read-only simulation.
   *
   * @returns Array of Stellar G... addresses of registered issuers
   */
  async listIssuers(): Promise<string[]> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("list_issuers"))
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    const native = scValToNative(resultScVal);
    return (native as unknown[]).map((addr) => String(addr));
  }

  /**
   * Returns the list of all currently registered (non-deregistered) trusted issuers.
   *
   * Uses a read-only simulation against the identity-oracle contract.
   *
   * @returns Array of Stellar G... addresses of registered issuers
   */
  async getRegisteredIssuers(): Promise<string[]> {
    return this.listIssuers();
  }

  /**
   * List governance proposals starting from `fromId` up to `limit`.
   *
   * Uses a read-only simulation against the governance contract.
   *
   * @param fromId - Proposal ID to start listing from
   * @param limit - Maximum number of proposals to fetch (capped at 20 on-chain)
   * @param includeInactive - Whether to include executed or cancelled proposals (default false)
   * @returns Array of GovernanceProposal objects
   */
  async listProposals(
    fromId: number | bigint,
    limit: number,
    includeInactive = false,
  ): Promise<GovernanceProposal[]> {
    if (!this.config.governanceId) {
      throw new Error("governanceId is not configured in ProtocolConfig");
    }

    const server = this.server;
    const contract = new Contract(this.config.governanceId);
    const sourceAccount = new Account(this.config.simAccount, "0");

    const tx = new TransactionBuilder(sourceAccount, {
      fee: BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "list_proposals",
          nativeToScVal(BigInt(fromId), { type: "u64" }),
          nativeToScVal(limit, { type: "u32" }),
          nativeToScVal(includeInactive, { type: "bool" }),
        ),
      )
      .setTimeout(30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "governance");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const resultScVal = sim.result?.retval;
    if (!resultScVal) {
      throw new Error("No return value in simulation result");
    }

    return parseGovernanceProposalList(resultScVal);
  }

  /**
   * Generates a zk-SNARK proof that the subject's score is > threshold.
   * Uses the WASM prover module.
   */
  async generateScoreProof(
    subjectAddress: string,
    threshold: number,
    blinding = 12345
  ): Promise<Uint8Array> {
    const scoreRecord = await this.getScore(subjectAddress);
    if (!scoreRecord) {
      throw new Error("Score not computed");
    }

    const txStats = await this.getTxStats(subjectAddress) || { volume30d: 0n, txCount30d: 0, avgCounterparties: 0 };
    const repaymentRecord = await this.getRepaymentRecord(subjectAddress) || { onTimeCount: 0, totalCount: 0, totalRepaid: 0n };
    const weights = await this.getWeights();

    // Default simplified vcPoints logic (same as credit-oracle when decay is disabled)
    const vcPoints = Math.min(100, scoreRecord.vcCount * 20);

    const subjectHash = hash(nativeToScVal(subjectAddress, { type: "address" }).address().toXDR());
    const oracleHash = hash(nativeToScVal(this.config.creditOracleId, { type: "address" }).address().toXDR());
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

  /**
   * Submits a generated zk-SNARK proof to the on-chain score-range-verifier.
   *
   * The `proof` parameter must be the value returned by {@link generateScoreProof},
   * which encodes the raw 384-byte Groth16 proof followed by a 68-byte trailer
   * containing the public inputs (score_commitment, snapshot_ledger,
   * domain_separator) needed by the on-chain verifier.
   *
   * @param payerKeypair - Payer keypair for the transaction
   * @param subjectAddress - Address of the subject being verified
   * @param threshold - The threshold score
   * @param proof - The proof bytes returned by generateScoreProof
   * @param verifierContractId - Contract ID of the score-range-verifier
   * @returns true if verified
   */
  async verifyScoreProof(
    payerKeypair: KeypairLike,
    subjectAddress: string,
    threshold: number,
    proof: Uint8Array,
    verifierContractId: string
  ): Promise<boolean> {
    // Split the proof payload produced by generateScoreProof:
    //   bytes [0..proofLen)   — raw Groth16 proof (everything before the 68-byte trailer)
    //   bytes [N..N+32)       — score_commitment  (32 bytes)
    //   bytes [N+32..N+36)    — snapshot_ledger   (u32 big-endian)
    //   bytes [N+36..N+68)    — domain_separator  (32 bytes)
    const TRAILER_SIZE = 68;
    if (proof.length < TRAILER_SIZE) {
      throw new SDKError("TRANSACTION_FAILED", "Invalid proof payload: too short");
    }
    const proofLen = proof.length - TRAILER_SIZE;
    const rawProof = proof.slice(0, proofLen);
    const scoreCommitment = proof.slice(proofLen, proofLen + 32);
    const snapshotLedger = new DataView(proof.buffer, proof.byteOffset + proofLen + 32, 4).getUint32(0, false);
    const domainSeparator = proof.slice(proofLen + 36, proofLen + 68);

    // Deterministic nonce: SHA-256(proof || subjectAddress || threshold_be)
    const thresholdBuf = Buffer.alloc(4);
    thresholdBuf.writeUInt32BE(threshold, 0);
    const nonce = hash(Buffer.concat([
      Buffer.from(rawProof),
      Buffer.from(subjectAddress),
      thresholdBuf,
    ]));

    const contract = new Contract(verifierContractId);
    const publicKey = getPublicKey(payerKeypair);

    const accountData = await this.server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        contract.call(
          "verify_and_consume",
          new Address(publicKey).toScVal(),
          nativeToScVal(Buffer.from(rawProof), { type: "bytes" }),
          nativeToScVal(
            {
              threshold: threshold,
              subject: new Address(subjectAddress),
              credit_oracle_id: new Address(this.config.creditOracleId),
              score_commitment: scoreCommitment,
              snapshot_ledger: snapshotLedger,
              domain_separator: domainSeparator,
            },
            { type: "map" }
          ),
          nativeToScVal(Buffer.from(nonce), { type: "bytes" }),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throw new Error(`Simulation failed: ${sim.error}`);
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(payerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      this.server,
      preparedTx,
      this.config.maxRetries,
      (submissionResponse) => new Error(`Submission failed: ${submissionResponse.errorResult}`),
    );

    await waitForTransactionConfirmation(
      this.server,
      txHash,
      "verifyScoreProof",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return true; // if confirmation passed
  }

  /**
   * Poll for VCAnch events emitted by an identity-oracle contract.
   *
   * The first poll starts at the latest ledger returned by the RPC server.
   * Subsequent polls begin after the latest ledger seen by this subscription.
   *
   * @param contractId - Identity-oracle contract ID to monitor
   * @param callback - Called with the issuer, subject, and 32-byte VC hash
   * @returns A function that stops future polls for this subscription
   */
  onVCAnchored(
    contractId: string,
    callback: (issuer: string, subject: string, vcHash: Buffer) => void,
  ): Unsubscribe {
    return this.subscribeToEvents(contractId, "VCAnch", (value) => {
      const [issuer, subject, vcHash] = parseEventTuple(value, "VCAnch", 3);
      callback(String(issuer), String(subject), toBuffer(vcHash));
    });
  }

  /**
   * Poll for Score events emitted by a credit-oracle contract.
   *
   * @param contractId - Credit-oracle contract ID to monitor
   * @param callback - Called with the subject address and computed score
   * @returns A function that stops future polls for this subscription
   */
  onScoreComputed(
    contractId: string,
    callback: (subject: string, score: number) => void,
  ): Unsubscribe {
    return this.subscribeToEvents(contractId, "Score", (value) => {
      const [subject, score] = parseEventTuple(value, "Score", 2);
      callback(String(subject), Number(score));
    });
  }

  /**
   * Poll for Revoked events emitted by a revocation-registry contract.
   *
   * @param contractId - Revocation-registry contract ID to monitor
   * @param callback - Called with the issuer and 32-byte VC hash
   * @returns A function that stops future polls for this subscription
   */
  onVCRevoked(
    contractId: string,
    callback: (issuer: string, vcHash: Buffer) => void,
  ): Unsubscribe {
    return this.subscribeToEvents(contractId, "Revoked", (value) => {
      const [issuer, vcHash] = parseEventTuple(value, "Revoked", 2);
      callback(String(issuer), toBuffer(vcHash));
    });
  }

  /**
   * Poll for the credit-oracle's dispute events (`DsptFild`, `DsptRslv`,
   * `DsptRjct`, `DsptExpr`) for a single subject.
   *
   * A dispute is raised by `flag_score_input` and closed by `resolve_dispute`,
   * which emits `DsptRslv` when the admin accepts the flag and `DsptRjct` when
   * they reject it. A stale dispute can also be closed by `expire_dispute`,
   * which emits `DsptExpr` once the review timeout has elapsed. All events
   * carry `(subject, input_key)`, so the subscription filters on `subject`
   * locally and derives `status` from the event topic. Events from before the
   * subscription started are skipped, and all topics share one poll per
   * interval.
   *
   * @param subject - Subject address whose disputes to watch
   * @param callback - Called with each matching {@link DisputeEvent}
   * @returns A function that stops future polls for this subscription
   */
  subscribeToDisputeEvents(
    subject: string,
    callback: (event: DisputeEvent) => void,
  ): Unsubscribe {
    return this.subscribeToEvents(
      this.config.creditOracleId,
      DISPUTE_EVENT_TOPICS,
      (value, eventName) => {
        const status = DISPUTE_EVENT_STATUS[eventName as DisputeEventType];
        if (status === undefined) {
          return;
        }

        const [eventSubject, inputKey] = parseEventTuple(value, eventName, 2);
        if (String(eventSubject) !== subject) {
          return;
        }

        callback({
          eventType: eventName as DisputeEventType,
          subject: String(eventSubject),
          inputKey: String(inputKey),
          status,
        });
      },
    );
  }

  /**
   * Subscribe to `Score` events emitted by the credit-oracle contract.
   *
   * Polls `getEvents` at the configured `pollIntervalMs` (default 1 000 ms).
   * The first poll starts at the latest ledger available from the RPC server;
   * subsequent polls advance past the highest ledger already seen, so no event
   * is delivered twice.
   *
   * @param callback - Called with a {@link ScoreEvent} for every score update
   * @returns An unsubscribe function — call it to stop future polls
   */
  subscribeToScoreEvents(callback: (event: ScoreEvent) => void): Unsubscribe {
    return this.subscribeToEvents(
      this.config.creditOracleId,
      "Score",
      (value, _eventName, rawEvent) => {
        const [subject, score] = parseEventTuple(value, "Score", 2);
        callback({
          subject: String(subject),
          score: Number(score),
          ledger: rawEvent.ledger,
          timestamp: Math.floor(
            new Date(rawEvent.ledgerClosedAt).getTime() / 1000,
          ),
        });
      },
    );
  }

  private async submitBatchRevokeChunk(
    issuerKeypair: KeypairLike,
    vcHashes: Buffer[],
  ): Promise<string> {
    const server = this.server;
    const registryContract = new Contract(this.config.revocationRegistryId);
    const publicKey = getPublicKey(issuerKeypair);

    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(
        registryContract.call(
          "batch_revoke",
          new Address(publicKey).toScVal(),
          xdr.ScVal.scvVec(
            vcHashes.map((vcHash) =>
              nativeToScVal(new Uint8Array(vcHash), { type: "bytes" }),
            ),
          ),
        ),
      )
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "revocation-registry");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new SDKError(
        "TRANSACTION_FAILED",
        "batchRevokeVC simulation returned an unexpected response",
      );
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(issuerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        createRevokeError(
          `batchRevokeVC submission failed: ${response.errorResult}`,
          response.errorResult,
        ),
    );

    try {
      await waitForTransactionConfirmation(
        server,
        txHash,
        "batchRevokeVC",
        getConfirmationTimeoutMs(this.config),
        getTransactionPollIntervalMs(this.config),
      );
    } catch (error) {
      throw createRevokeError(
        `batchRevokeVC failed; this chunk rolled back: ${getErrorMessage(error)}`,
        error,
      );
    }

    return txHash;
  }

  private async submitBatchAnchorChunk(
    issuerKeypair: KeypairLike,
    entries: { subject: string; vcHash: Buffer; type?: string }[],
  ): Promise<string> {
    const server = this.server;
    const contract = new Contract(this.config.identityOracleId);
    const publicKey = getPublicKey(issuerKeypair);

    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());
    const txBuilder = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    });

    for (const entry of entries) {
      const operation = entry.type
        ? contract.call(
            "anchor_vc_typed",
            new Address(publicKey).toScVal(),
            new Address(entry.subject).toScVal(),
            nativeToScVal(new Uint8Array(entry.vcHash), { type: "bytes" }),
            nativeToScVal(entry.type),
          )
        : contract.call(
            "anchor_vc",
            new Address(publicKey).toScVal(),
            new Address(entry.subject).toScVal(),
            nativeToScVal(new Uint8Array(entry.vcHash), { type: "bytes" }),
          );
      txBuilder.addOperation(operation);
    }

    const tx = txBuilder
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();
    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, "identity-oracle");
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new SDKError(
        "TRANSACTION_FAILED",
        "batchAnchorVCs simulation returned an unexpected response",
      );
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(issuerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new SDKError(
          "TRANSACTION_FAILED",
          `batchAnchorVCs submission failed: ${response.errorResult}`,
        ),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      "batchAnchorVCs",
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  private subscribeToEvents(
    contractId: string,
    eventName: string | readonly string[],
    handleValue: (
      value: xdr.ScVal,
      eventName: string,
      event: SorobanRpc.Api.EventResponse,
    ) => void,
  ): Unsubscribe {
    const eventNames = typeof eventName === "string" ? [eventName] : eventName;
    const pollIntervalMs = this.config.pollIntervalMs ?? 1000;
    if (!Number.isFinite(pollIntervalMs) || pollIntervalMs <= 0) {
      throw new Error("pollIntervalMs must be a positive number");
    }

    let active = true;
    let polling = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let lastSeenLedger: number | undefined;

    const poll = async (): Promise<void> => {
      if (!active || polling) {
        return;
      }

      polling = true;
      try {
        if (lastSeenLedger === undefined) {
          const latestLedger = await this.server.getLatestLedger();
          lastSeenLedger = latestLedger.sequence;
        }

        if (!active) {
          return;
        }

        const response = await this.server.getEvents({
          startLedger: lastSeenLedger,
          filters: [
            {
              type: "contract",
              contractIds: [contractId],
              topics: eventNames.map((name) => [
                xdr.ScVal.scvSymbol(name).toXDR("base64"),
              ]),
            },
          ],
          limit: 100,
        });

        const latestEventLedger = response.events.reduce(
          (highestLedger, event) => Math.max(highestLedger, event.ledger),
          lastSeenLedger,
        );
        lastSeenLedger = Math.max(response.latestLedger, latestEventLedger) + 1;

        for (const event of response.events) {
          if (!active) {
            break;
          }
          handleValue(event.value, resolveEventName(event, eventNames), event);
        }
      } catch {
        // Keep polling after transient RPC failures. The ledger cursor is only
        // advanced after a successful getEvents response.
      } finally {
        polling = false;
        if (active) {
          timer = setTimeout(() => void poll(), pollIntervalMs);
        }
      }
    };

    void poll();

    return () => {
      active = false;
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
    };
  }

  private async submitContractTransaction(
    signerKeypair: KeypairLike,
    contractName:
      | "identity-oracle"
      | "credit-oracle"
      | "revocation-registry"
      | "governance",
    operation: xdr.Operation,
    operationName: string,
  ): Promise<string> {
    const server = this.server;
    const publicKey = getPublicKey(signerKeypair);
    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(operation)
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error ?? "Simulation failed", contractName);
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(signerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      operationName,
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }

  /**
   * Pause all write operations on the identity-oracle contract.
   *
   * Submits a signed transaction to the identity-oracle contract. Requires the admin
   * keypair to authorize the operation. When paused, write operations (such as anchoring
   * DIDs or credentials) will fail until unpaused. Read operations remain functional.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async pauseIdentityOracle(adminKeypair: KeypairLike): Promise<string> {
    const contract = new Contract(this.config.identityOracleId);
    return this.submitContractTransaction(
      adminKeypair,
      "identity-oracle",
      contract.call("pause"),
      "pauseIdentityOracle",
    );
  }

  /**
   * Resume write operations on the identity-oracle contract.
   *
   * Submits a signed transaction to the identity-oracle contract. Requires the admin
   * keypair to authorize the operation.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async unpauseIdentityOracle(adminKeypair: KeypairLike): Promise<string> {
    const contract = new Contract(this.config.identityOracleId);
    return this.submitContractTransaction(
      adminKeypair,
      "identity-oracle",
      contract.call("unpause"),
      "unpauseIdentityOracle",
    );
  }

  /**
   * Pause all write operations on the credit-oracle contract.
   *
   * Submits a signed transaction to the credit-oracle contract. Requires the admin
   * keypair to authorize the operation. When paused, score computation and other write
   * operations will fail until unpaused. Read operations remain functional.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async pauseCreditOracle(adminKeypair: KeypairLike): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);
    const contract = new Contract(this.config.creditOracleId);
    return this.submitContractTransaction(
      adminKeypair,
      "credit-oracle",
      contract.call("pause", new Address(publicKey).toScVal()),
      "pauseCreditOracle",
    );
  }

  /**
   * Resume write operations on the credit-oracle contract.
   *
   * Submits a signed transaction to the credit-oracle contract. Requires the admin
   * keypair to authorize the operation.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async unpauseCreditOracle(adminKeypair: KeypairLike): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);
    const contract = new Contract(this.config.creditOracleId);
    return this.submitContractTransaction(
      adminKeypair,
      "credit-oracle",
      contract.call("unpause", new Address(publicKey).toScVal()),
      "unpauseCreditOracle",
    );
  }

  /**
   * Pause all write operations on the revocation-registry contract.
   *
   * Submits a signed transaction to the revocation-registry contract. Requires the admin
   * keypair to authorize the operation. When paused, credential revocations will fail until
   * unpaused. Read operations remain functional.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async pauseRevocationRegistry(adminKeypair: KeypairLike): Promise<string> {
    const contract = new Contract(this.config.revocationRegistryId);
    return this.submitContractTransaction(
      adminKeypair,
      "revocation-registry",
      contract.call("pause"),
      "pauseRevocationRegistry",
    );
  }

  /**
   * Resume write operations on the revocation-registry contract.
   *
   * Submits a signed transaction to the revocation-registry contract. The admin
   * address is passed explicitly and must match the stored admin; the contract
   * rejects the call with `NotPaused` if it is not currently paused. Requires the
   * admin keypair to authorize the operation.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async unpauseRevocationRegistry(adminKeypair: KeypairLike): Promise<string> {
    const publicKey = getPublicKey(adminKeypair);
    const contract = new Contract(this.config.revocationRegistryId);
    return this.submitContractTransaction(
      adminKeypair,
      "revocation-registry",
      contract.call("unpause", new Address(publicKey).toScVal()),
      "unpauseRevocationRegistry",
    );
  }

  /**
   * Propose a new admin for a contract (step 1 of the two-step transfer).
   *
   * Submits a signed `propose_new_admin` transaction to the target contract.
   * The current admin is unchanged until the proposed admin calls
   * {@link StellarDIDCreditSDK.acceptAdmin}. Requires the current admin
   * keypair to authorize the operation.
   *
   * @param contract - Contract target name (for example `"identity-oracle"`,
   *   `"credit-oracle"` or `"revocation-registry"`), an alias such as
   *   `"creditOracle"`, or a configured contract ID from {@link ProtocolConfig}
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the current admin
   * @param newAdmin - Stellar G.../C... address of the proposed admin, or a keypair for it
   * @returns Transaction hash after successful ledger confirmation
   */
  async proposeNewAdmin(
    contract: ContractTarget | string,
    adminKeypair: KeypairLike,
    newAdmin: string | KeypairLike,
  ): Promise<string> {
    const target = this.resolveContractTarget(contract);
    const newAdminAddress = this.resolveAdminAddress(newAdmin, "newAdmin");
    const contractInstance = new Contract(target.contractId);
    return this.submitContractTransaction(
      adminKeypair,
      target.name,
      contractInstance.call(
        "propose_new_admin",
        new Address(newAdminAddress).toScVal(),
      ),
      "proposeNewAdmin",
    );
  }

  /**
   * Accept a pending two-step admin transfer (step 2).
   *
   * Submits a signed `accept_admin` transaction to the target contract. The
   * signer must be the address previously proposed via
   * {@link StellarDIDCreditSDK.proposeNewAdmin}; the contract promotes it to
   * admin and clears the pending entry. Requires the new admin keypair to
   * authorize the operation.
   *
   * @param contract - Contract target name, alias, or configured contract ID
   *   (see {@link StellarDIDCreditSDK.proposeNewAdmin})
   * @param newAdminKeypair - Stellar keypair (or object with publicKey) of the proposed admin
   * @param newAdmin - Optional explicit admin address to accept as; defaults to
   *   the public key of `newAdminKeypair`
   * @returns Transaction hash after successful ledger confirmation
   */
  async acceptAdmin(
    contract: ContractTarget | string,
    newAdminKeypair: KeypairLike,
    newAdmin?: string | KeypairLike,
  ): Promise<string> {
    const target = this.resolveContractTarget(contract);
    const newAdminAddress = this.resolveAdminAddress(
      newAdmin ?? newAdminKeypair,
      "newAdmin",
    );
    const contractInstance = new Contract(target.contractId);
    return this.submitContractTransaction(
      newAdminKeypair,
      target.name,
      contractInstance.call(
        "accept_admin",
        new Address(newAdminAddress).toScVal(),
      ),
      "acceptAdmin",
    );
  }

  /**
   * Check whether a contract is paused.
   *
   * Uses a read-only simulation (no signing required) against the target
   * contract's `is_paused` entry point.
   *
   * @param contract - Contract target name, alias, or configured contract ID
   *   (see {@link StellarDIDCreditSDK.proposeNewAdmin})
   * @returns `true` when the contract is paused, otherwise `false`
   */
  async isPaused(contract: ContractTarget | string): Promise<boolean> {
    return this.simulateIsPaused(this.resolveContractTarget(contract));
  }

  /**
   * Extend a contract's storage TTL so its configuration does not expire.
   *
   * Submits a signed `maintain_storage` transaction to the target contract.
   * The contract requires the stored admin to authorize the call, so the
   * caller keypair must be the current admin.
   *
   * @param contract - Contract target name, alias, or configured contract ID
   *   (see {@link StellarDIDCreditSDK.proposeNewAdmin})
   * @param callerKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async maintainStorage(
    contract: ContractTarget | string,
    callerKeypair: KeypairLike,
  ): Promise<string> {
    const target = this.resolveContractTarget(contract);
    const contractInstance = new Contract(target.contractId);
    return this.submitContractTransaction(
      callerKeypair,
      target.name,
      contractInstance.call("maintain_storage"),
      "maintainStorage",
    );
  }

  /**
   * Propose a new identity-oracle admin. See {@link StellarDIDCreditSDK.proposeNewAdmin}.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the current admin
   * @param newAdmin - Address (or keypair) of the proposed admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async proposeNewAdminIdentityOracle(
    adminKeypair: KeypairLike,
    newAdmin: string | KeypairLike,
  ): Promise<string> {
    return this.proposeNewAdmin("identity-oracle", adminKeypair, newAdmin);
  }

  /**
   * Propose a new credit-oracle admin. See {@link StellarDIDCreditSDK.proposeNewAdmin}.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the current admin
   * @param newAdmin - Address (or keypair) of the proposed admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async proposeNewAdminCreditOracle(
    adminKeypair: KeypairLike,
    newAdmin: string | KeypairLike,
  ): Promise<string> {
    return this.proposeNewAdmin("credit-oracle", adminKeypair, newAdmin);
  }

  /**
   * Propose a new revocation-registry admin. See {@link StellarDIDCreditSDK.proposeNewAdmin}.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the current admin
   * @param newAdmin - Address (or keypair) of the proposed admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async proposeNewAdminRevocationRegistry(
    adminKeypair: KeypairLike,
    newAdmin: string | KeypairLike,
  ): Promise<string> {
    return this.proposeNewAdmin("revocation-registry", adminKeypair, newAdmin);
  }

  /**
   * Accept a pending identity-oracle admin transfer. See {@link StellarDIDCreditSDK.acceptAdmin}.
   *
   * @param newAdminKeypair - Stellar keypair (or object with publicKey) of the proposed admin
   * @param newAdmin - Optional explicit admin address; defaults to the keypair public key
   * @returns Transaction hash after successful ledger confirmation
   */
  async acceptAdminIdentityOracle(
    newAdminKeypair: KeypairLike,
    newAdmin?: string | KeypairLike,
  ): Promise<string> {
    return this.acceptAdmin("identity-oracle", newAdminKeypair, newAdmin);
  }

  /**
   * Accept a pending credit-oracle admin transfer. See {@link StellarDIDCreditSDK.acceptAdmin}.
   *
   * @param newAdminKeypair - Stellar keypair (or object with publicKey) of the proposed admin
   * @param newAdmin - Optional explicit admin address; defaults to the keypair public key
   * @returns Transaction hash after successful ledger confirmation
   */
  async acceptAdminCreditOracle(
    newAdminKeypair: KeypairLike,
    newAdmin?: string | KeypairLike,
  ): Promise<string> {
    return this.acceptAdmin("credit-oracle", newAdminKeypair, newAdmin);
  }

  /**
   * Accept a pending revocation-registry admin transfer. See {@link StellarDIDCreditSDK.acceptAdmin}.
   *
   * @param newAdminKeypair - Stellar keypair (or object with publicKey) of the proposed admin
   * @param newAdmin - Optional explicit admin address; defaults to the keypair public key
   * @returns Transaction hash after successful ledger confirmation
   */
  async acceptAdminRevocationRegistry(
    newAdminKeypair: KeypairLike,
    newAdmin?: string | KeypairLike,
  ): Promise<string> {
    return this.acceptAdmin("revocation-registry", newAdminKeypair, newAdmin);
  }

  /**
   * Check whether the identity-oracle is paused. See {@link StellarDIDCreditSDK.isPaused}.
   *
   * @returns `true` when the contract is paused, otherwise `false`
   */
  async isPausedIdentityOracle(): Promise<boolean> {
    return this.isPaused("identity-oracle");
  }

  /** Alias for {@link StellarDIDCreditSDK.isPausedIdentityOracle}. */
  async isIdentityOraclePaused(): Promise<boolean> {
    return this.isPausedIdentityOracle();
  }

  /**
   * Check whether the credit-oracle is paused. See {@link StellarDIDCreditSDK.isPaused}.
   *
   * @returns `true` when the contract is paused, otherwise `false`
   */
  async isPausedCreditOracle(): Promise<boolean> {
    return this.isPaused("credit-oracle");
  }

  /** Alias for {@link StellarDIDCreditSDK.isPausedCreditOracle}. */
  async isCreditOraclePaused(): Promise<boolean> {
    return this.isPausedCreditOracle();
  }

  /**
   * Check whether the revocation-registry is paused. See {@link StellarDIDCreditSDK.isPaused}.
   *
   * @returns `true` when the contract is paused, otherwise `false`
   */
  async isPausedRevocationRegistry(): Promise<boolean> {
    return this.isPaused("revocation-registry");
  }

  /** Alias for {@link StellarDIDCreditSDK.isPausedRevocationRegistry}. */
  async isRevocationRegistryPaused(): Promise<boolean> {
    return this.isPausedRevocationRegistry();
  }

  /**
   * Extend the identity-oracle storage TTL. See {@link StellarDIDCreditSDK.maintainStorage}.
   *
   * @param callerKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async maintainStorageIdentityOracle(
    callerKeypair: KeypairLike,
  ): Promise<string> {
    return this.maintainStorage("identity-oracle", callerKeypair);
  }

  /**
   * Extend the credit-oracle storage TTL. See {@link StellarDIDCreditSDK.maintainStorage}.
   *
   * @param callerKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async maintainStorageCreditOracle(
    callerKeypair: KeypairLike,
  ): Promise<string> {
    return this.maintainStorage("credit-oracle", callerKeypair);
  }

  /**
   * Extend the revocation-registry storage TTL. See {@link StellarDIDCreditSDK.maintainStorage}.
   *
   * @param callerKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @returns Transaction hash after successful ledger confirmation
   */
  async maintainStorageRevocationRegistry(
    callerKeypair: KeypairLike,
  ): Promise<string> {
    return this.maintainStorage("revocation-registry", callerKeypair);
  }

  private resolveContractTarget(contract: ContractTarget | string): {
    name: ContractTarget;
    contractId: string;
  } {
    if (typeof contract !== "string" || !contract.trim()) {
      throw new Error(
        'Unknown contract target: expected "identity-oracle", "credit-oracle", "revocation-registry" or "governance", or a configured contract ID',
      );
    }
    const trimmed = contract.trim();
    const normalized = trimmed.toLowerCase().replace(/[-_]/g, "");
    const byAlias: Record<string, ContractTarget> = {
      identityoracle: "identity-oracle",
      identity: "identity-oracle",
      identityoracleid: "identity-oracle",
      creditoracle: "credit-oracle",
      credit: "credit-oracle",
      creditoracleid: "credit-oracle",
      revocationregistry: "revocation-registry",
      revocation: "revocation-registry",
      revocationregistryid: "revocation-registry",
      governance: "governance",
      governanceid: "governance",
    };
    const name = byAlias[normalized];
    if (name) {
      return { name, contractId: this.contractIdForTarget(name) };
    }
    const candidates: Array<[ContractTarget, string | undefined]> = [
      ["identity-oracle", this.config.identityOracleId],
      ["credit-oracle", this.config.creditOracleId],
      ["revocation-registry", this.config.revocationRegistryId],
      ["governance", this.config.governanceId],
    ];
    for (const [candidateName, contractId] of candidates) {
      if (contractId && trimmed === contractId) {
        return { name: candidateName, contractId };
      }
    }
    throw new Error(
      `Unknown contract target: ${contract}. Expected "identity-oracle", "credit-oracle", "revocation-registry" or "governance", or a configured contract ID`,
    );
  }

  private contractIdForTarget(name: ContractTarget): string {
    switch (name) {
      case "identity-oracle":
        return this.config.identityOracleId;
      case "credit-oracle":
        return this.config.creditOracleId;
      case "revocation-registry":
        return this.config.revocationRegistryId;
      case "governance":
        return this.config.governanceId as string;
    }
  }

  private resolveAdminAddress(
    value: string | KeypairLike,
    label: string,
  ): string {
    const address =
      typeof value === "string" ? value.trim() : getPublicKey(value)?.trim();
    if (!address) {
      throw new Error(`${label} must be a non-empty address or keypair`);
    }
    return address;
  }

  private async simulateIsPaused(target: {
    name: ContractTarget;
    contractId: string;
  }): Promise<boolean> {
    const contract = new Contract(target.contractId);
    const sourceAccount = new Account(this.config.simAccount, "0");
    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee || BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(contract.call("is_paused"))
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await this.server.simulateTransaction(tx);
    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error, target.name);
    }
    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const retval = sim.result?.retval;
    if (!retval) {
      throw new Error("No return value in simulation result");
    }
    const value = scValToNative(retval);
    if (typeof value !== "boolean") {
      throw new Error("is_paused returned a non-boolean result");
    }
    return value;
  }

  /**
   * Upgrade the identity-oracle contract WASM bytecode in-place.
   *
   * Submits a signed transaction to the identity-oracle contract. Requires the admin
   * keypair to authorize the operation.
   *
   * **Security Warning:** Contract WASM upgrades are irreversible once confirmed on-chain.
   * Ensure that the new WASM hash corresponds to a thoroughly audited and tested binary
   * before proceeding. Upgrading with an invalid or buggy bytecode can permanently disable
   * or compromise the contract.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @param newWasmHash - SHA-256 hash of the new WASM bytecode (must be a 32-byte Buffer)
   * @returns Transaction hash after successful ledger confirmation
   * @throws Error if newWasmHash is not a 32-byte Buffer
   */
  async upgradeIdentityOracle(
    adminKeypair: KeypairLike,
    newWasmHash: Buffer,
  ): Promise<string> {
    if (!Buffer.isBuffer(newWasmHash) || newWasmHash.length !== 32) {
      throw new Error("newWasmHash must be a 32-byte Buffer");
    }
    const contract = new Contract(this.config.identityOracleId);
    const hashScVal = nativeToScVal(new Uint8Array(newWasmHash), {
      type: "bytes",
    });
    return this.submitContractTransaction(
      adminKeypair,
      "identity-oracle",
      contract.call("upgrade", hashScVal),
      "upgradeIdentityOracle",
    );
  }

  /**
   * Upgrade the revocation-registry contract WASM bytecode in-place.
   *
   * Submits a signed transaction to the revocation-registry contract. Requires the admin
   * keypair to authorize the operation.
   *
   * **Security Warning:** Contract WASM upgrades are irreversible once confirmed on-chain.
   * Ensure that the new WASM hash corresponds to a thoroughly audited and tested binary
   * before proceeding. Upgrading with an invalid or buggy bytecode can permanently disable
   * or compromise the contract.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @param newWasmHash - SHA-256 hash of the new WASM bytecode (must be a 32-byte Buffer)
   * @returns Transaction hash after successful ledger confirmation
   * @throws Error if newWasmHash is not a 32-byte Buffer
   */
  async upgradeRevocationRegistry(
    adminKeypair: KeypairLike,
    newWasmHash: Buffer,
  ): Promise<string> {
    if (!Buffer.isBuffer(newWasmHash) || newWasmHash.length !== 32) {
      throw new Error("newWasmHash must be a 32-byte Buffer");
    }
    const contract = new Contract(this.config.revocationRegistryId);
    const hashScVal = nativeToScVal(new Uint8Array(newWasmHash), {
      type: "bytes",
    });
    return this.submitContractTransaction(
      adminKeypair,
      "revocation-registry",
      contract.call("upgrade", hashScVal),
      "upgradeRevocationRegistry",
    );
  }

  /**
   * Upgrade the credit-oracle contract WASM bytecode in-place.
   *
   * Submits a signed transaction to the credit-oracle contract. Requires the admin
   * keypair to authorize the operation.
   *
   * **Security Warning:** Contract WASM upgrades are irreversible once confirmed on-chain.
   * Ensure that the new WASM hash corresponds to a thoroughly audited and tested binary
   * before proceeding. Upgrading with an invalid or buggy bytecode can permanently disable
   * or compromise the contract.
   *
   * @param adminKeypair - Stellar keypair (or object with publicKey) of the contract admin
   * @param newWasmHash - SHA-256 hash of the new WASM bytecode (must be a 32-byte Buffer)
   * @returns Transaction hash after successful ledger confirmation
   * @throws Error if newWasmHash is not a 32-byte Buffer
   */
  async upgradeCreditOracle(
    adminKeypair: KeypairLike,
    newWasmHash: Buffer,
  ): Promise<string> {
    if (!Buffer.isBuffer(newWasmHash) || newWasmHash.length !== 32) {
      throw new Error("newWasmHash must be a 32-byte Buffer");
    }
    const publicKey = getPublicKey(adminKeypair);
    const contract = new Contract(this.config.creditOracleId);
    const hashScVal = nativeToScVal(new Uint8Array(newWasmHash), {
      type: "bytes",
    });
    return this.submitContractTransaction(
      adminKeypair,
      "credit-oracle",
      contract.call("upgrade", new Address(publicKey).toScVal(), hashScVal),
      "upgradeCreditOracle",
    );
  }
}

/** Thrown when get_score is called for an address that has no computed score yet. */
export class ScoreNotComputedError extends Error {
  constructor(address?: string) {
    super(
      address
        ? `No score computed for address: ${address}`
        : "Score has not been computed",
    );
    this.name = "ScoreNotComputedError";
  }
}

function getPublicKey(keypair: KeypairLike): string {
  return typeof keypair.publicKey === "function"
    ? keypair.publicKey()
    : keypair.publicKey;
}

function toUnsignedBigInt(value: GovernanceInteger): bigint {
  assertSafeInteger(value);
  const result = BigInt(value);
  if (result < 0n) {
    throw new Error("integer values must be non-negative");
  }
  return result;
}

function toPositiveBigInt(value: GovernanceInteger): bigint {
  assertSafeInteger(value);
  const result = BigInt(value);
  if (result <= 0n) {
    throw new Error("voteWeight must be positive");
  }
  return result;
}

function assertSafeInteger(value: GovernanceInteger): void {
  if (typeof value === "number" && !Number.isSafeInteger(value)) {
    throw new Error("number values must be safe integers; use bigint instead");
  }
}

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

function parseScoringWeights(scVal: xdr.ScVal): ScoringWeights {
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

function parseRecencyDecayConfig(scVal: xdr.ScVal): RecencyDecayConfig {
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

function parseIdentityProtocolStats(scVal: xdr.ScVal): IdentityProtocolStats {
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

function parseCreditProtocolStats(scVal: xdr.ScVal): CreditProtocolStats {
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

function parseGovernanceProposal(native: unknown): GovernanceProposal {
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
function parseVCRecordList(scVal: xdr.ScVal): VCRecord[] {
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

function parseDisputeRecord(native: unknown): DisputeRecord {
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
function parseGovernanceProposalList(scVal: xdr.ScVal): GovernanceProposal[] {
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

type SendTransactionErrorFactory = (
  response: SorobanRpc.Api.SendTransactionResponse,
) => Error;

async function sendTransactionWithRetry(
  server: SorobanRpc.Server,
  transaction: Parameters<SorobanRpc.Server["sendTransaction"]>[0],
  maxRetries = 3,
  errorFactory: SendTransactionErrorFactory,
): Promise<string> {
  const retries = normalizeMaxRetries(maxRetries);

  for (let attempt = 0; ; attempt++) {
    let response: SorobanRpc.Api.SendTransactionResponse;
    try {
      response = await server.sendTransaction(transaction);
    } catch (error) {
      if (!isRetryableError(error) || attempt >= retries) {
        throw error;
      }

      await sleep(getRetryDelayMs(attempt));
      continue;
    }

    // DUPLICATE means an earlier attempt already reached the RPC successfully.
    if (response.status === "PENDING" || response.status === "DUPLICATE") {
      return response.hash;
    }

    if (response.status !== "TRY_AGAIN_LATER" || attempt >= retries) {
      throw errorFactory(response);
    }

    await sleep(getRetryDelayMs(attempt));
  }
}

function parseEventTuple(
  scVal: xdr.ScVal,
  eventName: string,
  expectedLength: number,
): unknown[] {
  const native = scValToNative(scVal);
  if (!Array.isArray(native) || native.length !== expectedLength) {
    throw new Error(
      `${eventName} event data must be a tuple with ${expectedLength} values`,
    );
  }
  return native;
}

/**
 * Names the event a polled record belongs to. A single-topic subscription can
 * answer without decoding; multi-topic subscriptions read the event topic.
 */
function resolveEventName(
  event: { topic?: xdr.ScVal[] },
  eventNames: readonly string[],
): string {
  if (eventNames.length === 1) {
    return eventNames[0];
  }

  const topic = event.topic?.[0];
  if (topic === undefined) {
    return "";
  }

  const decoded = String(scValToNative(topic));
  return eventNames.includes(decoded) ? decoded : "";
}

function toBuffer(value: unknown): Buffer {
  if (Buffer.isBuffer(value)) {
    return value;
  }
  if (value instanceof Uint8Array) {
    return Buffer.from(value);
  }
  throw new Error("event data contains an invalid byte value");
}

async function waitForTransactionConfirmation(
  server: SorobanRpc.Server,
  txHash: string,
  operationName: string,
  timeoutMs = 20_000,
  delayMs = 1000,
): Promise<void> {
  const normalizedTimeoutMs = Number.isFinite(timeoutMs)
    ? Math.max(0, timeoutMs)
    : 30_000;
  const pollDelayMs = Number.isFinite(delayMs) ? Math.max(1, delayMs) : 1000;
  const deadline = Date.now() + normalizedTimeoutMs;

  for (;;) {
    if (Date.now() >= deadline) {
      throwTransactionTimeout(operationName, txHash);
    }

    let result: Awaited<ReturnType<SorobanRpc.Server["getTransaction"]>>;
    try {
      result = await withTimeout(
        server.getTransaction(txHash),
        deadline - Date.now(),
        () => createTransactionTimeoutError(operationName, txHash),
      );
    } catch (error) {
      if (error instanceof SDKError) {
        throw error;
      }
      if (!isRetryableError(error)) {
        throw error;
      }
      if (Date.now() >= deadline) {
        throwTransactionTimeout(operationName, txHash);
      }
      await sleep(Math.min(pollDelayMs, deadline - Date.now()));
      continue;
    }

    switch (result.status as string) {
      case "SUCCESS":
        return;
      case "FAILED": {
        const resultXdr = extractResultXdr(result);
        throw new SDKError(
          "TRANSACTION_FAILED",
          `${operationName} transaction failed for ${txHash}; resultXdr: ${resultXdr ?? "unknown"}`,
          {
            cause: result,
            transactionHash: txHash,
            resultXdr,
          },
        );
      }
      case "NOT_FOUND":
      case "PENDING":
        if (Date.now() >= deadline) {
          throwTransactionTimeout(operationName, txHash);
        }
        await sleep(Math.min(pollDelayMs, deadline - Date.now()));
        break;
      default:
        throw new Error(
          `Unexpected transaction status for ${txHash}: ${String(result.status)}`,
        );
    }
  }
}

function createTransactionTimeoutError(
  operationName: string,
  txHash: string,
): SDKError {
  return new SDKError(
    "TRANSACTION_TIMEOUT",
    `Timed out waiting for ${operationName} transaction confirmation: ${txHash}`,
  );
}

function throwTransactionTimeout(operationName: string, txHash: string): never {
  throw createTransactionTimeoutError(operationName, txHash);
}

function getConfirmationTimeoutMs(config: ProtocolConfig): number {
  return config.confirmationTimeoutMs ?? (config.timeoutSeconds ?? 30) * 1000;
}

function getTransactionPollIntervalMs(config: ProtocolConfig): number {
  const configured = config.pollIntervalMs;
  if (!Number.isFinite(configured) || configured === undefined) {
    return 5000;
  }
  return Math.max(1, configured);
}

function extractResultXdr(value: unknown): string | undefined {
  if (typeof value !== "object" || value === null) {
    return undefined;
  }

  const candidate = value as Record<string, unknown>;
  const raw =
    candidate["resultXdr"] ??
    candidate["result_xdr"] ??
    candidate["errorResultXdr"] ??
    candidate["error_result_xdr"];
  return raw === undefined || raw === null ? undefined : String(raw);
}

function normalizeMaxRetries(maxRetries: number): number {
  return Number.isFinite(maxRetries) ? Math.max(0, Math.floor(maxRetries)) : 3;
}

function getRetryDelayMs(attempt: number): number {
  return 1000 * 2 ** attempt;
}

function isRetryableError(error: unknown): boolean {
  const candidate = error as {
    code?: unknown;
    status?: unknown;
    statusCode?: unknown;
    response?: { status?: unknown; statusCode?: unknown };
  } | null;

  const httpStatus = [
    candidate?.status,
    candidate?.statusCode,
    candidate?.response?.status,
    candidate?.response?.statusCode,
  ]
    .map((status) => Number(status))
    .find((status) => Number.isInteger(status) && status > 0);
  if (httpStatus !== undefined) {
    return [408, 429, 500, 502, 503, 504].includes(httpStatus);
  }

  const code = String(candidate?.code ?? "").toUpperCase();
  if (
    [
      "ECONNRESET",
      "ECONNREFUSED",
      "ENETUNREACH",
      "ETIMEDOUT",
      "EAI_AGAIN",
    ].includes(code)
  ) {
    return true;
  }

  const message =
    error instanceof Error
      ? error.message.toLowerCase()
      : String(error).toLowerCase();
  return /\b503\b|timeout|timed out|network|fetch failed|unavailable|socket/.test(
    message,
  );
}

function createRevokeError(message: string, details: unknown): SDKError {
  if (containsIssuerMismatch(details)) {
    return new SDKError(
      "NOT_REGISTERED_ISSUER",
      "The issuer is not registered for this VC hash",
      { cause: details },
    );
  }

  if (details instanceof SDKError && details.code === "TRANSACTION_TIMEOUT") {
    return new SDKError("TRANSACTION_TIMEOUT", message, {
      cause: details,
      transactionHash: details.transactionHash,
      resultXdr: details.resultXdr,
    });
  }

  if (details instanceof SDKError && details.code === "TRANSACTION_FAILED") {
    if (containsIssuerMismatch(details.cause)) {
      return new SDKError(
        "NOT_REGISTERED_ISSUER",
        "The issuer is not registered for this VC hash",
        {
          cause: details,
          transactionHash: details.transactionHash,
          resultXdr: details.resultXdr,
        },
      );
    }

    return new SDKError("TRANSACTION_FAILED", message, {
      cause: details,
      transactionHash: details.transactionHash,
      resultXdr: details.resultXdr,
    });
  }

  return new SDKError("TRANSACTION_FAILED", message, { cause: details });
}

function containsIssuerMismatch(value: unknown): boolean {
  if (value instanceof RevocationRegistryError && value.code === 3) {
    return true;
  }
  if (value instanceof IdentityOracleError && value.code === 3) {
    return true;
  }
  const text = getErrorMessage(value).toLowerCase();
  return (
    text.includes("issuermismatch") ||
    text.includes("issuer mismatch") ||
    /error\(contract,\s*#3\)/i.test(text)
  );
}

function getErrorMessage(value: unknown): string {
  if (value instanceof Error) {
    return value.message;
  }
  if (typeof value === "string") {
    return value;
  }
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}

function isVerifyVCNegativeSimulationError(error: unknown): boolean {
  if (error instanceof IdentityOracleError) {
    return error.code === 7 || error.code === 8;
  }
  const text = getErrorMessage(error).toLowerCase();
  return (
    text.includes("contractpaused") ||
    text.includes("contract paused") ||
    /error\(contract,\s*#8\)/i.test(text) ||
    text.includes("vcnotfound") ||
    text.includes("unknown subject") ||
    text.includes("not found")
  );
}

function withTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number,
  createError: () => Error,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(
      () => reject(createError()),
      Math.max(0, timeoutMs),
    );

    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(timer);
        reject(error);
      },
    );
  });
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export default StellarDIDCreditSDK;
