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
import { SDKError, throwContractError, createRevokeError, getErrorMessage } from "../errors";
import { getPublicKey, sendTransactionWithRetry, waitForTransactionConfirmation, getConfirmationTimeoutMs, getTransactionPollIntervalMs, RpcClientBase } from "../rpc";
import type { BatchResult, KeypairLike } from "../types";

export class RevocationClient extends RpcClientBase {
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
}
