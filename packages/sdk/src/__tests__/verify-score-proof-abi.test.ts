import {
  hash,
  Keypair,
  nativeToScVal,
  Transaction,
  xdr,
} from "@stellar/stellar-sdk";
import * as ZkWasm from "@stellar-did-credit/zk-wasm";
import {
  encodeScoreRangePublicInputs,
  hashAddressScVal,
  StellarDIDCreditSDK,
  type ProtocolConfig,
} from "../index";

const mockGetAccount = jest.fn();
const mockSimulateTransaction = jest.fn();
const mockSendTransaction = jest.fn();
const mockGetTransaction = jest.fn();

jest.mock("@stellar/stellar-sdk", () => {
  const actual = jest.requireActual("@stellar/stellar-sdk");
  return {
    ...actual,
    SorobanRpc: {
      ...actual.SorobanRpc,
      Server: jest.fn().mockImplementation(() => ({
        getAccount: mockGetAccount,
        simulateTransaction: mockSimulateTransaction,
        sendTransaction: mockSendTransaction,
        getTransaction: mockGetTransaction,
      })),
      assembleTransaction: jest.fn((tx: Transaction) => ({
        build: () => tx,
      })),
      Api: {
        ...actual.SorobanRpc.Api,
        isSimulationError: (res: { error?: unknown }) => Boolean(res?.error),
        isSimulationSuccess: (res: { result?: unknown }) => Boolean(res?.result),
      },
    },
  };
});

describe("score-range-verifier ABI, ScVal::Address hashing, and bool parsing (#1376)", () => {
  const payer = Keypair.random();
  const subject = Keypair.random().publicKey();
  const verifierContractId = "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM";
  const config: ProtocolConfig = {
    identityOracleId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    creditOracleId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    governanceId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    revocationRegistryId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    simAccount: "GCZRUROFMVTL55BZJJBGIB3S366QKQMADFJG6SXCSJRTJNUQMCCR32IO",
    rpcUrl: "https://soroban-testnet.stellar.org",
    networkPassphrase: "Test SDF Network ; September 2015",
  };

  function buildProofWithTrailer(snapshotLedger = 12345): Uint8Array {
    const rawProof = Buffer.alloc(384, 0xaa);
    const commitment = Buffer.alloc(32, 0x11);
    const ledgerBuf = Buffer.alloc(4);
    ledgerBuf.writeUInt32BE(snapshotLedger, 0);
    const domain = Buffer.alloc(32, 0x22);
    return new Uint8Array(Buffer.concat([rawProof, commitment, ledgerBuf, domain]));
  }

  beforeEach(() => {
    jest.clearAllMocks();
    mockGetAccount.mockResolvedValue({ sequenceNumber: () => "100" });
    mockSendTransaction.mockResolvedValue({ status: "PENDING", hash: "tx_verify" });
  });

  it("hashAddressScVal hashes full ScVal::Address XDR with the 4-byte SCV_ADDRESS tag", () => {
    const scValXdr = nativeToScVal(subject, { type: "address" }).toXDR();
    const bareScAddressXdr = nativeToScVal(subject, { type: "address" }).address().toXDR();

    expect(scValXdr.length).toBe(bareScAddressXdr.length + 4);
    expect(hashAddressScVal(subject)).toEqual(hash(scValXdr));
    expect(hashAddressScVal(subject)).not.toEqual(hash(bareScAddressXdr));
  });

  it("generateScoreProof passes full ScVal::Address hashes to ZkWasm.generate_score_proof", async () => {
    const sdk = new StellarDIDCreditSDK(config);
    jest.spyOn(sdk, "getScore").mockResolvedValue({
      score: 750,
      lastUpdated: 1_700_000_000,
      vcCount: 3,
      repaymentRate: 9500,
      txVolume30d: 1000n,
      previousScore: 700,
      computedAtLedger: 500,
      stale: false,
    });
    jest.spyOn(sdk, "getTxStats").mockResolvedValue({
      volume30d: 1000n,
      txCount30d: 10,
      avgCounterparties: 4,
    });
    jest.spyOn(sdk, "getRepaymentRecord").mockResolvedValue({
      onTimeCount: 5,
      totalCount: 5,
      totalRepaid: 500n,
    });
    jest.spyOn(sdk, "getWeights").mockResolvedValue({
      vcWeight: 40,
      txWeight: 30,
      repaymentWeight: 30,
    });
    jest.spyOn(sdk, "getRecencyDecayConfig").mockResolvedValue({
      enabled: false,
      decayBpsPerDay: 0,
      minRecencyBps: 0,
      decayFloorScore: 300,
    });

    await sdk.generateScoreProof(subject, 600, 999);

    const mockProver = ZkWasm.generate_score_proof as jest.Mock;
    expect(mockProver).toHaveBeenCalledTimes(1);
    const callArgs = mockProver.mock.calls[0];
    // Parameters after 15 scoringArgs + threshold: subjectHash (16), oracleHash (17)
    expect(Buffer.from(callArgs[16])).toEqual(hashAddressScVal(subject));
    expect(Buffer.from(callArgs[17])).toEqual(hashAddressScVal(config.creditOracleId));
  });

  it("encodeScoreRangePublicInputs encodes all 8 fields in sorted key order with exact XDR types", () => {
    const mapScVal = encodeScoreRangePublicInputs({
      threshold: 700,
      subject,
      creditOracleId: config.creditOracleId,
      scoreCommitment: Buffer.alloc(32, 0x11),
      snapshotLedger: 12345,
      domainSeparator: Buffer.alloc(32, 0x22),
      currentTimestamp: 1_700_000_100,
      maxValidityWindow: 3600,
    });

    expect(mapScVal.switch()).toBe(xdr.ScValType.scvMap());
    const entries = mapScVal.map() ?? [];
    const keys = entries.map((e) => e.key().sym().toString());
    expect(keys).toEqual([
      "credit_oracle_id",
      "current_timestamp",
      "domain_separator",
      "max_validity_window",
      "score_commitment",
      "snapshot_ledger",
      "subject",
      "threshold",
    ]);

    const byKey = new Map(entries.map((e) => [e.key().sym().toString(), e.val()]));
    expect(byKey.get("credit_oracle_id")?.switch()).toBe(xdr.ScValType.scvAddress());
    expect(byKey.get("current_timestamp")?.switch()).toBe(xdr.ScValType.scvU64());
    expect(byKey.get("current_timestamp")?.u64().toString()).toBe("1700000100");
    expect(byKey.get("domain_separator")?.switch()).toBe(xdr.ScValType.scvBytes());
    expect(byKey.get("max_validity_window")?.switch()).toBe(xdr.ScValType.scvU64());
    expect(byKey.get("max_validity_window")?.u64().toString()).toBe("3600");
    expect(byKey.get("score_commitment")?.switch()).toBe(xdr.ScValType.scvBytes());
    expect(byKey.get("snapshot_ledger")?.switch()).toBe(xdr.ScValType.scvU32());
    expect(byKey.get("snapshot_ledger")?.u32()).toBe(12345);
    expect(byKey.get("subject")?.switch()).toBe(xdr.ScValType.scvAddress());
    expect(byKey.get("threshold")?.switch()).toBe(xdr.ScValType.scvU32());
    expect(byKey.get("threshold")?.u32()).toBe(700);
  });

  it("verifyScoreProof sends all 8 public inputs and returns true/false from verify_and_consume", async () => {
    const sdk = new StellarDIDCreditSDK(config);
    const proof = buildProofWithTrailer(54321);

    // Case 1: contract confirms with Ok(false) -> MUST return false, not hardcoded true
    mockSimulateTransaction.mockResolvedValueOnce({
      result: { retval: nativeToScVal(false, { type: "bool" }) },
    });
    mockGetTransaction.mockResolvedValueOnce({
      status: "SUCCESS",
      returnValue: nativeToScVal(false, { type: "bool" }),
    });

    const falseResult = await sdk.verifyScoreProof(
      payer,
      subject,
      700,
      proof,
      verifierContractId,
      { currentTimestamp: 1_700_000_500, maxValidityWindow: 7200 },
    );
    expect(falseResult).toBe(false);

    const tx = mockSimulateTransaction.mock.calls[0][0] as Transaction;
    const op = tx.operations[0] as { func?: xdr.HostFunction };
    const invoke = op.func?.invokeContract();
    expect(invoke?.functionName().toString()).toBe("verify_and_consume");
    const publicInputsArg = invoke?.args()[2];
    expect(publicInputsArg?.map()?.map((e) => e.key().sym().toString())).toEqual([
      "credit_oracle_id",
      "current_timestamp",
      "domain_separator",
      "max_validity_window",
      "score_commitment",
      "snapshot_ledger",
      "subject",
      "threshold",
    ]);

    // Case 2: contract confirms with Ok(true) -> returns true
    mockSimulateTransaction.mockResolvedValueOnce({
      result: { retval: nativeToScVal(true, { type: "bool" }) },
    });
    mockGetTransaction.mockResolvedValueOnce({
      status: "SUCCESS",
      returnValue: nativeToScVal(true, { type: "bool" }),
    });

    const trueResult = await sdk.verifyScoreProof(
      payer,
      subject,
      700,
      proof,
      verifierContractId,
      { currentTimestamp: 1_700_000_500, maxValidityWindow: 7200 },
    );
    expect(trueResult).toBe(true);
  });
});
