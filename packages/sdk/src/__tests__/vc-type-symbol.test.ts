import { Keypair, Transaction, xdr } from "@stellar/stellar-sdk";
import {
  StellarDIDCreditSDK,
  validateSorobanSymbol,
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

describe("credential_type ScVal::Symbol encoding (#1374)", () => {
  const issuer = Keypair.random();
  const subject = Keypair.random().publicKey();
  const config: ProtocolConfig = {
    identityOracleId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    creditOracleId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    governanceId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    revocationRegistryId: "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM",
    simAccount: "GCZRUROFMVTL55BZJJBGIB3S366QKQMADFJG6SXCSJRTJNUQMCCR32IO",
    rpcUrl: "https://soroban-testnet.stellar.org",
    networkPassphrase: "Test SDF Network ; September 2015",
  };

  beforeEach(() => {
    jest.clearAllMocks();
    mockGetAccount.mockResolvedValue({ sequenceNumber: () => "100" });
    mockSimulateTransaction.mockResolvedValue({ result: {} });
    mockSendTransaction.mockResolvedValue({ status: "PENDING", hash: "tx_hash_symbol" });
    mockGetTransaction.mockResolvedValue({ status: "SUCCESS" });
  });

  function extractInvokeArgs(tx: Transaction, opIndex = 0): xdr.ScVal[] {
    const op = tx.operations[opIndex] as {
      func?: xdr.HostFunction;
    };
    const invoke = op.func?.invokeContract();
    if (!invoke) throw new Error("expected invokeContract host function");
    return invoke.args();
  }

  it("validateSorobanSymbol accepts valid symbols and rejects invalid characters or length > 32", () => {
    expect(validateSorobanSymbol("kyc")).toBe("kyc");
    expect(validateSorobanSymbol("KYC_Level_2")).toBe("KYC_Level_2");
    expect(validateSorobanSymbol("a".repeat(32))).toBe("a".repeat(32));

    expect(() => validateSorobanSymbol("")).toThrow(/Soroban Symbol/);
    expect(() => validateSorobanSymbol("kyc-tier")).toThrow(/Soroban Symbol/);
    expect(() => validateSorobanSymbol("kyc tier")).toThrow(/Soroban Symbol/);
    expect(() => validateSorobanSymbol("a".repeat(33))).toThrow(/Soroban Symbol/);
  });

  it("issueVC encodes credential_type as ScVal::Symbol (scvSymbol)", async () => {
    const sdk = new StellarDIDCreditSDK(config);
    await sdk.issueVC(issuer, subject, Buffer.alloc(32, 7), "kyc_verified");

    expect(mockSimulateTransaction).toHaveBeenCalledTimes(1);
    const tx = mockSimulateTransaction.mock.calls[0][0] as Transaction;
    const args = extractInvokeArgs(tx, 0);
    expect(args).toHaveLength(4);
    expect(args[3].switch()).toBe(xdr.ScValType.scvSymbol());
    expect(args[3].sym().toString()).toBe("kyc_verified");
  });

  it("issueVC rejects invalid credential_type before fetching account or simulating", async () => {
    const sdk = new StellarDIDCreditSDK(config);
    await expect(
      sdk.issueVC(issuer, subject, Buffer.alloc(32, 7), "invalid-symbol!"),
    ).rejects.toThrow(/Soroban Symbol/);
    expect(mockGetAccount).not.toHaveBeenCalled();
    expect(mockSimulateTransaction).not.toHaveBeenCalled();
  });

  it("batchAnchorVCs encodes credential_type as ScVal::Symbol and rejects invalid symbols upfront", async () => {
    const sdk = new StellarDIDCreditSDK(config);
    await sdk.batchAnchorVCs(issuer, [
      { subject, vcHash: Buffer.alloc(32, 1), type: "income_proof" },
      { subject, vcHash: Buffer.alloc(32, 2) },
    ]);

    expect(mockSimulateTransaction).toHaveBeenCalledTimes(1);
    const tx = mockSimulateTransaction.mock.calls[0][0] as Transaction;
    const typedArgs = extractInvokeArgs(tx, 0);
    expect(typedArgs).toHaveLength(4);
    expect(typedArgs[3].switch()).toBe(xdr.ScValType.scvSymbol());
    expect(typedArgs[3].sym().toString()).toBe("income_proof");

    const untypedArgs = extractInvokeArgs(tx, 1);
    expect(untypedArgs).toHaveLength(3);

    jest.clearAllMocks();
    await expect(
      sdk.batchAnchorVCs(issuer, [
        { subject, vcHash: Buffer.alloc(32, 1), type: "a".repeat(33) },
      ]),
    ).rejects.toThrow(/Soroban Symbol/);
    expect(mockGetAccount).not.toHaveBeenCalled();
    expect(mockSimulateTransaction).not.toHaveBeenCalled();
  });
});
