import { Keypair, nativeToScVal, Transaction, xdr } from "@stellar/stellar-sdk";
import { StellarDIDCreditSDK, type ProtocolConfig } from "../index";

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

describe("credit-oracle vc_type_weight ABI & Symbol encoding (#1373)", () => {
  const admin = Keypair.random();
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
    mockSendTransaction.mockResolvedValue({ status: "PENDING", hash: "tx_weight" });
    mockGetTransaction.mockResolvedValue({ status: "SUCCESS" });
  });

  function extractInvoke(tx: Transaction): xdr.InvokeContractArgs {
    const op = tx.operations[0] as { func?: xdr.HostFunction };
    const invoke = op.func?.invokeContract();
    if (!invoke) throw new Error("expected invokeContract host function");
    return invoke;
  }

  it("getCredentialTypeWeight invokes get_vc_type_weight with ScVal::Symbol", async () => {
    mockSimulateTransaction.mockResolvedValueOnce({
      result: { retval: nativeToScVal(200, { type: "u32" }) },
    });

    const sdk = new StellarDIDCreditSDK(config);
    const weight = await sdk.getCredentialTypeWeight("kyc_premium");

    expect(weight).toBe(200);
    const tx = mockSimulateTransaction.mock.calls[0][0] as Transaction;
    const invoke = extractInvoke(tx);
    expect(invoke.functionName().toString()).toBe("get_vc_type_weight");
    const args = invoke.args();
    expect(args).toHaveLength(1);
    expect(args[0].switch()).toBe(xdr.ScValType.scvSymbol());
    expect(args[0].sym().toString()).toBe("kyc_premium");
  });

  it("setCredentialTypeWeight invokes set_vc_type_weight with ScVal::Symbol and u32 weight", async () => {
    mockSimulateTransaction.mockResolvedValueOnce({ result: {} });

    const sdk = new StellarDIDCreditSDK(config);
    const txHash = await sdk.setCredentialTypeWeight(admin, "employment", 150);

    expect(txHash).toBe("tx_weight");
    const tx = mockSimulateTransaction.mock.calls[0][0] as Transaction;
    const invoke = extractInvoke(tx);
    expect(invoke.functionName().toString()).toBe("set_vc_type_weight");
    const args = invoke.args();
    expect(args).toHaveLength(3);
    expect(args[0].switch()).toBe(xdr.ScValType.scvAddress());
    expect(args[1].switch()).toBe(xdr.ScValType.scvSymbol());
    expect(args[1].sym().toString()).toBe("employment");
    expect(args[2].switch()).toBe(xdr.ScValType.scvU32());
    expect(args[2].u32()).toBe(150);
  });
});
