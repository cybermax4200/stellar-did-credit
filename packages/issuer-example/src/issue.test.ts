import { parseArgs, normalizeSubjectAddress, requireEnv, runIssue } from "./issue";
import { hashVC, buildKycCredential } from "./hash";

describe("parseArgs", () => {
  it("parses required and default values", () => {
    const args = parseArgs(["--subject", "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"]);
    expect(args).toMatchObject({
      subject: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
      kycLevel: "basic",
      country: "XX",
      revoke: false,
      help: false,
      issuanceDate: "2026-06-28T12:00:00Z",
      verifiedAt: "2026-06-28T10:00:00Z",
    });
  });

  it("supports --help flag", () => {
    expect(parseArgs(["--help"]).help).toBe(true);
  });

  it("supports --type flag", () => {
    const args = parseArgs(["--subject", "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF", "--type", "KYCCredential"]);
    expect(args.type).toBe("KYCCredential");
  });

  it("supports --reason flag", () => {
    const args = parseArgs(["--subject", "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF", "--revoke", "--reason", "2"]);
    expect(args.reason).toBe(2);
    expect(args.revoke).toBe(true);
  });

  it("rejects missing value for --subject", () => {
    expect(() => parseArgs(["--subject"])).toThrow("Missing value for --subject");
  });

  it("rejects flag-like value for --subject", () => {
    expect(() => parseArgs(["--subject", "--revoke"])).toThrow("Missing value for --subject");
  });

  it("rejects missing value for --type", () => {
    expect(() => parseArgs(["--type"])).toThrow("Missing value for --type");
  });

  it("rejects missing value for --reason", () => {
    expect(() => parseArgs(["--reason"])).toThrow("Missing value for --reason");
  });

  it("rejects invalid --reason values", () => {
    expect(() => parseArgs(["--reason", "5"])).toThrow("--reason must be an integer between 0 and 4");
    expect(() => parseArgs(["--reason", "-1"])).toThrow("--reason must be an integer between 0 and 4");
    expect(() => parseArgs(["--reason", "abc"])).toThrow("--reason must be an integer between 0 and 4");
  });

  it("rejects unknown flags", () => {
    expect(() => parseArgs(["--nope"])).toThrow("Unknown flag: --nope");
  });
});

describe("normalizeSubjectAddress", () => {
  it("uppercases and validates a Stellar address", () => {
    expect(
      normalizeSubjectAddress("gaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaawhf")
    ).toBe("GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF");
  });

  it("rejects invalid addresses", () => {
    expect(() => normalizeSubjectAddress("not-an-address")).toThrow(
      "Error: --subject must be a valid Stellar address"
    );
  });
});

describe("requireEnv", () => {
  it("returns the value when present", () => {
    expect(requireEnv("X", { X: "1" } as NodeJS.ProcessEnv)).toBe("1");
  });

  it("throws when missing", () => {
    expect(() => requireEnv("MISSING", {} as NodeJS.ProcessEnv)).toThrow(
      "Error: environment variable MISSING is not set"
    );
  });
});

describe("runIssue", () => {
  const subjectAddress = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";
  const issuerAddress = "GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
  const issuerKeypair = { publicKey: () => issuerAddress };
  const baseOptions = {
    subjectAddress,
    kycLevel: "basic",
    country: "NG",
    issuanceDate: "2026-06-28T12:00:00Z",
    verifiedAt: "2026-06-28T10:00:00Z",
    revokeAfterIssue: false,
  };

  function expectedHash() {
    const vc = buildKycCredential({
      issuerDid: `did:stellar:testnet:${issuerAddress}`,
      subjectDid: `did:stellar:testnet:${subjectAddress}`,
      kycLevel: "basic",
      country: "NG",
      issuanceDate: "2026-06-28T12:00:00Z",
      verifiedAt: "2026-06-28T10:00:00Z",
    });
    return hashVC(vc);
  }

  it("skips anchoring when VC is already anchored", async () => {
    const sdk = {
      verifyVC: jest.fn().mockResolvedValue(true),
      issueVC: jest.fn(),
      revokeVC: jest.fn(),
    };
    const log = jest.fn();

    const result = await runIssue(baseOptions, { sdk, issuerKeypair, log });

    expect(sdk.verifyVC).toHaveBeenCalledTimes(1);
    const [calledSubject, calledHash] = sdk.verifyVC.mock.calls[0];
    expect(calledSubject).toBe(subjectAddress);
    expect((calledHash as Buffer).toString("hex")).toBe(expectedHash().toString("hex"));
    expect(sdk.issueVC).not.toHaveBeenCalled();
    expect(sdk.revokeVC).not.toHaveBeenCalled();
    expect(result.alreadyAnchored).toBe(true);
    expect(result.issueTxHash).toBeUndefined();
  });

  it("anchors a VC and passes --type through to issueVC", async () => {
    const sdk = {
      verifyVC: jest.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true),
      issueVC: jest.fn().mockResolvedValue("tx-issue-1"),
      revokeVC: jest.fn(),
    };
    const log = jest.fn();

    const result = await runIssue(
      { ...baseOptions, credentialType: "KYCCredential" },
      { sdk, issuerKeypair, log }
    );

    expect(sdk.issueVC).toHaveBeenCalledTimes(1);
    expect(sdk.issueVC.mock.calls[0][0]).toBe(issuerKeypair);
    expect(sdk.issueVC.mock.calls[0][1]).toBe(subjectAddress);
    expect((sdk.issueVC.mock.calls[0][2] as Buffer).toString("hex")).toBe(expectedHash().toString("hex"));
    expect(sdk.issueVC.mock.calls[0][3]).toBe("KYCCredential");
    expect(result.alreadyAnchored).toBe(false);
    expect(result.issueTxHash).toBe("tx-issue-1");
    expect(sdk.revokeVC).not.toHaveBeenCalled();
  });

  it("revokes after issue and passes --reason through to revokeVC", async () => {
    const sdk = {
      verifyVC: jest.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true),
      issueVC: jest.fn().mockResolvedValue("tx-issue-2"),
      revokeVC: jest.fn().mockResolvedValue("tx-revoke-2"),
    };
    const log = jest.fn();

    const result = await runIssue(
      { ...baseOptions, revokeAfterIssue: true, revocationReason: 3 },
      { sdk, issuerKeypair, log }
    );

    expect(sdk.revokeVC).toHaveBeenCalledTimes(1);
    expect(sdk.revokeVC.mock.calls[0][0]).toBe(issuerKeypair);
    expect((sdk.revokeVC.mock.calls[0][1] as Buffer).toString("hex")).toBe(expectedHash().toString("hex"));
    expect(sdk.revokeVC.mock.calls[0][2]).toBe(3);
    expect(result.revocationTxHash).toBe("tx-revoke-2");
  });
});
