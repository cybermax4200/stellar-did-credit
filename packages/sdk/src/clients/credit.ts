import {
  Contract,
  SorobanRpc,
  TransactionBuilder,
  BASE_FEE,
  Account,
  scValToNative,
  nativeToScVal,
  Address,
  Keypair
} from "@stellar/stellar-sdk";
import { SDKError, ScoreNotComputedError, throwContractError, isComputeCooldownActiveError } from "../errors";
import { getPublicKey, sendTransactionWithRetry, waitForTransactionConfirmation, getConfirmationTimeoutMs, getTransactionPollIntervalMs, RpcClientBase } from "../rpc";
import { parseScoreRecord, parseScoringWeights, parseRecencyDecayConfig, parseCreditProtocolStats, parseDisputeRecord } from "../xdr";
import type { ScoreRecord, TxStats, ScoringWeights, PendingWeights, RecencyDecayConfig, CredentialTypeWeight, RepaymentRecord, DisputeRecord, CreditProtocolStats, KeypairLike } from "../types";

export class CreditClient extends RpcClientBase {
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
