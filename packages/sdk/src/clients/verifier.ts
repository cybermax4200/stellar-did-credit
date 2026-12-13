import {
  Contract,
  SorobanRpc,
  TransactionBuilder,
  BASE_FEE,
  Account,
  scValToNative,
  nativeToScVal,
  Address,
  Keypair,
  hash
} from "@stellar/stellar-sdk";
import { IdentityOracleError, SDKError, throwContractError, getErrorMessage } from "../errors";
import { getPublicKey, sendTransactionWithRetry, waitForTransactionConfirmation, getConfirmationTimeoutMs, getTransactionPollIntervalMs, RpcClientBase } from "../rpc";
import type { KeypairLike } from "../types";

export class VerifierClient extends RpcClientBase {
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
