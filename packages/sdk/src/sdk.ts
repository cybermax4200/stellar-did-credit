import {
  SorobanRpc
} from "@stellar/stellar-sdk";
import type { ScoreRecord, TxStats, ScoringWeights, PendingWeights, RecencyDecayConfig, CredentialTypeWeight, RepaymentRecord, VCRecord, DisputeRecord, GovernanceProposal, IssuerTier, IdentityProtocolStats, CreditProtocolStats, ProtocolConfig, Unsubscribe, ScoreEvent, DisputeEvent, BatchResult, KeypairLike } from "./types";
import { NETWORK_CONFIGS } from "./rpc";
import { GovernanceClient, listProposals } from "./clients/governance";
import { IdentityClient } from "./clients/identity";
import { CreditClient } from "./clients/credit";
import { RevocationClient } from "./clients/revocation";
import { VerifierClient } from "./clients/verifier";
import { generateScoreProof } from "./zk";
import { onVCAnchored, onScoreComputed, onVCRevoked, subscribeToDisputeEvents, subscribeToScoreEvents } from "./events";

export class StellarDIDCreditSDK {
  private server: SorobanRpc.Server;
  public readonly governance: GovernanceClient;
  private readonly identityClient: IdentityClient;
  private readonly creditClient: CreditClient;
  private readonly revocationClient: RevocationClient;
  private readonly verifierClient: VerifierClient;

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
    this.identityClient = new IdentityClient(this.config, this.server);
    this.creditClient = new CreditClient(this.config, this.server);
    this.revocationClient = new RevocationClient(this.config, this.server);
    this.verifierClient = new VerifierClient(this.config, this.server);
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
    return this.identityClient.anchorDID(subjectKeypair, didDocCid, subjectAddress);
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
    return this.identityClient.issueVC(issuerKeypair, subjectAddress, vcHash, type);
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
    return this.identityClient.batchAnchorVCs(issuerKeypair, entries);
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
    return this.creditClient.computeScore(payerKeypair, subjectAddress);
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
    return this.creditClient.getScore(subjectAddress);
  }

  /** Fetch a subject's dispute record for one score input, or null if absent. */
  async getDispute(
    subjectAddress: string,
    inputKey: string,
  ): Promise<DisputeRecord | null> {
    return this.creditClient.getDispute(subjectAddress, inputKey);
  }

  /** List the latest dispute record for each disputed score input of a subject. */
  async listDisputes(subjectAddress: string): Promise<DisputeRecord[]> {
    return this.creditClient.listDisputes(subjectAddress);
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
    return this.identityClient.getDIDDocument(subjectAddress);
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
    return this.revocationClient.revokeVC(issuerKeypair, vcHash);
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
    return this.revocationClient.batchRevokeVC(issuerKeypair, vcHashes);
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
    return this.identityClient.isDeactivated(subjectAddress);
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
    return this.identityClient.reactivateIdentity(subjectKeypair);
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
    return this.identityClient.isVerified(subjectAddress);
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
    return this.verifierClient.verifyVC(subjectAddress, vcHash);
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
    return this.identityClient.getVCCount(subjectAddress);
  }

  /** Check whether a credential hash has been revoked. */
  async isRevoked(vcHash: Buffer): Promise<boolean> {
    return this.revocationClient.isRevoked(vcHash);
  }

  /** Return the issuer that revoked a credential, or null when it is not revoked. */
  async getRevocationRecord(vcHash: Buffer): Promise<string | null> {
    return this.revocationClient.getRevocationRecord(vcHash);
  }

  /** Return the number of credentials revoked by an issuer. */
  async getRevocationCount(issuer: string): Promise<number> {
    return this.revocationClient.getRevocationCount(issuer);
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
    return this.identityClient.getVCs(subjectAddress);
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
    return this.identityClient.listVCs(subjectAddress);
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
    return this.revocationClient.listRevokedByIssuer(issuer, page, limit);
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
    return this.identityClient.getCredentialType(subjectAddress, vcHash);
  }

  /**
   * Fetch a subject's 30-day transaction statistics from the credit-oracle.
   *
   * @param subjectAddress - Stellar public-key address of the subject
   * @returns Transaction volume (in stroops), transaction count, and average
   * counterparties, or null if no statistics are recorded for the subject
   */
  async getTxStats(subjectAddress: string): Promise<TxStats | null> {
    return this.creditClient.getTxStats(subjectAddress);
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
    return this.creditClient.getRepaymentRecord(subjectAddress);
  }

  /**
   * Fetch the recency decay configuration currently active on the credit-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns The current RecencyDecayConfig
   */
  async getRecencyDecayConfig(): Promise<RecencyDecayConfig> {
    return this.creditClient.getRecencyDecayConfig();
  }

  /** Get the current compute-score cooldown in ledgers. */
  async getComputeCooldownLedgers(): Promise<number> {
    return this.creditClient.getComputeCooldownLedgers();
  }

  /** Set the compute-score cooldown in ledgers. Requires the admin keypair. */
  async setComputeCooldownLedgers(adminKeypair: KeypairLike, ledgers: number): Promise<string> {
    return this.creditClient.setComputeCooldownLedgers(adminKeypair, ledgers);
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
    return this.creditClient.setRecencyDecayConfig(adminKeypair, config);
  }

  /**
   * Get the weight multiplier in basis points for a credential type.
   *
   * @param credentialType - The credential type label (e.g. "kyc", "employment")
   * @returns Weight in basis points (default 100)
   */
  async getCredentialTypeWeight(credentialType: string): Promise<number> {
    return this.creditClient.getCredentialTypeWeight(credentialType);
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
    return this.creditClient.setCredentialTypeWeight(adminKeypair, credentialType, weightBps);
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
    return this.creditClient.listCredentialTypeWeights(types);
  }

  /**
   * Fetch the scoring weights currently configured on the credit-oracle contract.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns The current ScoringWeights configuration
   */
  async getWeights(): Promise<ScoringWeights> {
    return this.creditClient.getWeights();
  }

  /**
   * Fetch scoring weights queued for activation on the credit-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns Pending weights and their effective ledger, or null when none exist
   */
  async getPendingWeights(): Promise<PendingWeights | null> {
    return this.creditClient.getPendingWeights();
  }

  /**
   * Fetch aggregate protocol counters from the identity-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns Totals for anchored DIDs, anchored VCs, and revoked VCs
   */
  async getIdentityProtocolStats(): Promise<IdentityProtocolStats> {
    return this.identityClient.getIdentityProtocolStats();
  }

  /**
   * Fetch aggregate protocol counters from the credit-oracle.
   *
   * Uses a read-only simulation (no signing required).
   *
   * @returns Totals for scored subjects and recorded repayments
   */
  async getCreditProtocolStats(): Promise<CreditProtocolStats> {
    return this.creditClient.getCreditProtocolStats();
  }

  /**
   * Get the weight multiplier in basis points for an issuer.
   *
   * @param issuer - The issuer address (Stellar G...)
   * @returns Weight in basis points (default 100)
   */
  async getIssuerTier(issuer: string): Promise<number> {
    return this.identityClient.getIssuerTier(issuer);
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
    return this.identityClient.setIssuerTier(adminKeypair, issuer, weightBps);
  }

  /**
   * List all registered issuers and their trust multiplier tiers.
   *
   * @returns Array of IssuerTier objects containing issuer address, bps, and multiplier string
   */
  async listIssuerTiers(): Promise<IssuerTier[]> {
    return this.identityClient.listIssuerTiers();
  }

  /**
   * Returns the list of all currently registered (non-deregistered) trusted issuers.
   *
   * Calls `list_issuers` on the identity-oracle contract via read-only simulation.
   *
   * @returns Array of Stellar G... addresses of registered issuers
   */
  async listIssuers(): Promise<string[]> {
    return this.identityClient.listIssuers();
  }

  /**
   * Returns the list of all currently registered (non-deregistered) trusted issuers.
   *
   * Uses a read-only simulation against the identity-oracle contract.
   *
   * @returns Array of Stellar G... addresses of registered issuers
   */
  async getRegisteredIssuers(): Promise<string[]> {
    return this.identityClient.getRegisteredIssuers();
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
    return listProposals(this.config, this.server, fromId, limit, includeInactive);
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
    return generateScoreProof(this, this.config.creditOracleId, subjectAddress, threshold, blinding);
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
    return this.verifierClient.verifyScoreProof(payerKeypair, subjectAddress, threshold, proof, verifierContractId);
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
    return onVCAnchored(this.server, this.config, contractId, callback);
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
    return onScoreComputed(this.server, this.config, contractId, callback);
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
    return onVCRevoked(this.server, this.config, contractId, callback);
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
    return subscribeToDisputeEvents(this.server, this.config, subject, callback);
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
    return subscribeToScoreEvents(this.server, this.config, callback);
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
    return this.identityClient.pauseIdentityOracle(adminKeypair);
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
    return this.identityClient.unpauseIdentityOracle(adminKeypair);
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
    return this.creditClient.pauseCreditOracle(adminKeypair);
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
    return this.creditClient.unpauseCreditOracle(adminKeypair);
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
    return this.revocationClient.pauseRevocationRegistry(adminKeypair);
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
    return this.revocationClient.unpauseRevocationRegistry(adminKeypair);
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
    return this.identityClient.upgradeIdentityOracle(adminKeypair, newWasmHash);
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
    return this.revocationClient.upgradeRevocationRegistry(adminKeypair, newWasmHash);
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
    return this.creditClient.upgradeCreditOracle(adminKeypair, newWasmHash);
  }
}

export default StellarDIDCreditSDK;
