import {
  Address,
  Keypair,
  nativeToScVal,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";
import StellarDIDCreditSDK, { buildCreditOracleDataKey } from "../index";

function makeContractDataEntry(
  contractId: string,
  keyScVal: xdr.ScVal,
  valScVal: xdr.ScVal,
) {
  const entryData = xdr.LedgerEntryData.contractData(
    new xdr.ContractDataEntry({
      ext: xdr.ExtensionPoint.fromXDR(Buffer.from([0, 0, 0, 0])),
      contract: new Address(contractId).toScAddress(),
      key: keyScVal,
      durability: xdr.ContractDataDurability.persistent(),
      val: valScVal,
    }),
  );

  return {
    key: xdr.LedgerKey.contractData(
      new xdr.LedgerKeyContractData({
        contract: new Address(contractId).toScAddress(),
        key: keyScVal,
        durability: xdr.ContractDataDurability.persistent(),
      }),
    ),
    val: entryData,
    lastModifiedLedgerSeq: 12345,
  };
}

describe("credit-oracle direct persistent ledger reads (real XDR)", () => {
  const creditOracleId = Address.contract(Buffer.alloc(32, 7)).toString();
  const identityOracleId = Address.contract(Buffer.alloc(32, 8)).toString();
  const revocationRegistryId = Address.contract(Buffer.alloc(32, 9)).toString();
  const subjectAddress = Keypair.random().publicKey();
  const simAccount = Keypair.random().publicKey();

  function createSdk(
    getLedgerEntries: jest.Mock,
  ): StellarDIDCreditSDK {
    const sdk = new StellarDIDCreditSDK({
      rpcUrl: "http://localhost:8000",
      networkPassphrase: "Test SDF Network ; September 2015",
      identityOracleId,
      creditOracleId,
      revocationRegistryId,
      simAccount,
    });
    (sdk as unknown as { server: { getLedgerEntries: jest.Mock } }).server = {
      getLedgerEntries,
    };
    return sdk;
  }

  it("builds persistent LedgerKey::ContractData matching DataKey::TxStats(Address)", () => {
    const ledgerKey = buildCreditOracleDataKey(
      creditOracleId,
      "TxStats",
      subjectAddress,
    );
    expect(ledgerKey.switch().name).toBe("contractData");
    const cd = ledgerKey.contractData();
    expect(cd.durability().name).toBe("persistent");
    expect(Address.fromScAddress(cd.contract()).toString()).toBe(
      creditOracleId,
    );
    expect(scValToNative(cd.key())).toEqual(["TxStats", subjectAddress]);
  });

  it("builds persistent LedgerKey::ContractData matching DataKey::RepaymentRecord(Address)", () => {
    const ledgerKey = buildCreditOracleDataKey(
      creditOracleId,
      "RepaymentRecord",
      subjectAddress,
    );
    expect(ledgerKey.switch().name).toBe("contractData");
    const cd = ledgerKey.contractData();
    expect(cd.durability().name).toBe("persistent");
    expect(Address.fromScAddress(cd.contract()).toString()).toBe(
      creditOracleId,
    );
    expect(scValToNative(cd.key())).toEqual([
      "RepaymentRecord",
      subjectAddress,
    ]);
  });

  it("decodes a real XDR TxStats entry and returns null when absent", async () => {
    const keyScVal = xdr.ScVal.scvVec([
      xdr.ScVal.scvSymbol("TxStats"),
      new Address(subjectAddress).toScVal(),
    ]);
    const valScVal = xdr.ScVal.scvMap([
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("avg_counterparties"),
        val: nativeToScVal(8, { type: "u32" }),
      }),
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("tx_count_30d"),
        val: nativeToScVal(45, { type: "u32" }),
      }),
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("volume_30d"),
        val: nativeToScVal(5_000_000n, { type: "i128" }),
      }),
    ]);

    const getLedgerEntries = jest
      .fn()
      .mockResolvedValueOnce({
        entries: [makeContractDataEntry(creditOracleId, keyScVal, valScVal)],
      })
      .mockResolvedValueOnce({ entries: [] });

    const sdk = createSdk(getLedgerEntries);

    await expect(sdk.getTxStats(subjectAddress)).resolves.toEqual({
      volume30d: 5_000_000n,
      txCount30d: 45,
      avgCounterparties: 8,
    });

    await expect(sdk.getTxStats(subjectAddress)).resolves.toBeNull();

    const requestedKey = getLedgerEntries.mock.calls[0][0] as xdr.LedgerKey;
    expect(scValToNative(requestedKey.contractData().key())).toEqual([
      "TxStats",
      subjectAddress,
    ]);
  });

  it("decodes V2 and legacy V1 real XDR RepaymentRecord entries and returns null when absent", async () => {
    const keyScVal = xdr.ScVal.scvVec([
      xdr.ScVal.scvSymbol("RepaymentRecord"),
      new Address(subjectAddress).toScVal(),
    ]);
    const v2ValScVal = xdr.ScVal.scvMap([
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("on_time_count"),
        val: nativeToScVal(19, { type: "u32" }),
      }),
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("total_count"),
        val: nativeToScVal(20, { type: "u32" }),
      }),
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("total_repaid"),
        val: nativeToScVal(1_250_000n, { type: "i128" }),
      }),
    ]);
    const v1ValScVal = xdr.ScVal.scvMap([
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("on_time_count"),
        val: nativeToScVal(7, { type: "u32" }),
      }),
      new xdr.ScMapEntry({
        key: xdr.ScVal.scvSymbol("total_count"),
        val: nativeToScVal(9, { type: "u32" }),
      }),
    ]);

    const getLedgerEntries = jest
      .fn()
      .mockResolvedValueOnce({
        entries: [makeContractDataEntry(creditOracleId, keyScVal, v2ValScVal)],
      })
      .mockResolvedValueOnce({
        entries: [makeContractDataEntry(creditOracleId, keyScVal, v1ValScVal)],
      })
      .mockResolvedValueOnce({ entries: [] });

    const sdk = createSdk(getLedgerEntries);

    await expect(sdk.getRepaymentRecord(subjectAddress)).resolves.toEqual({
      onTimeCount: 19,
      totalCount: 20,
      totalRepaid: 1_250_000n,
    });

    await expect(sdk.getRepaymentRecord(subjectAddress)).resolves.toEqual({
      onTimeCount: 7,
      totalCount: 9,
      totalRepaid: 0n,
    });

    await expect(sdk.getRepaymentRecord(subjectAddress)).resolves.toBeNull();
  });
});
