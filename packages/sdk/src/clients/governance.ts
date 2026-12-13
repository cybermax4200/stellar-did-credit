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
} from "@stellar/stellar-sdk";
import { throwContractError } from "../errors";
import { getPublicKey, sendTransactionWithRetry, waitForTransactionConfirmation, getConfirmationTimeoutMs, getTransactionPollIntervalMs } from "../rpc";
import { scoringWeightsToScVal, parseGovernanceProposal, parseGovernanceProposalList } from "../xdr";
import type { ScoringWeights, GovernanceProposal, ProtocolConfig, KeypairLike, GovernanceInteger } from "../types";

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
export async function listProposals(
  config: ProtocolConfig,
  server: SorobanRpc.Server,
  fromId: number | bigint,
  limit: number,
  includeInactive = false,
): Promise<GovernanceProposal[]> {
  if (!config.governanceId) {
    throw new Error("governanceId is not configured in ProtocolConfig");
  }

      const contract = new Contract(config.governanceId);
  const sourceAccount = new Account(config.simAccount, "0");

  const tx = new TransactionBuilder(sourceAccount, {
    fee: BASE_FEE,
    networkPassphrase: config.networkPassphrase,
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
