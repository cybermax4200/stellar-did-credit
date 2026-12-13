/**
 * Minimal issuer script for the stellar-did-credit protocol.
 *
 * Usage:
 *   ISSUER_SECRET=YOUR_STELLAR_SECRET_KEY npm run issue -- --subject GSUBJECT... --kyc-level basic --country NG
 *   ISSUER_SECRET=YOUR_STELLAR_SECRET_KEY npm run issue -- --subject GSUBJECT... --revoke
 *
 * Required environment variables:
 *   ISSUER_SECRET        — Stellar secret key of a registered issuer (starts with S)
 *   IDENTITY_ORACLE_ID   — Contract address of the identity-oracle
 *   CREDIT_ORACLE_ID     — Contract address of the credit-oracle
 *   REVOCATION_REG_ID    — Contract address of the revocation-registry
 *
 * Optional environment variables:
 *   NETWORK_PASSPHRASE   — Defaults to Stellar testnet passphrase
 *   RPC_URL              — Defaults to the public Soroban testnet RPC
 *   SIM_ACCOUNT          — Any funded testnet account used as fee source for read-only sims
 */

import { Keypair } from "@stellar/stellar-sdk";
import canonicalize from "canonicalize";
import { StellarDIDCreditSDK } from "@stellar-did-credit/sdk";
import { buildKycCredential, hashVC } from "./hash";

// ---------------------------------------------------------------------------
// CLI argument parsing
// ---------------------------------------------------------------------------

export interface ParsedArgs {
  subject?: string;
  kycLevel: string;
  country: string;
  revoke: boolean;
  issuanceDate: string;
  verifiedAt: string;
  type?: string;
  reason?: number;
  help: boolean;
}

const USAGE = `Usage:
  npm run issue -- --subject <G... or C...> [--kyc-level basic] [--country XX] [--type <credentialType>] [--revoke] [--reason <0..4>] [--issuance-date <iso>] [--verified-at <iso>]

Options:
  --subject <address>       Stellar subject address (required unless --help)
  --kyc-level <level>       KYC level (default: basic)
  --country <code>          Country code (default: XX)
  --type <credentialType>   Credential type to anchor (e.g. KYCCredential)
  --revoke                  Revoke the credential after anchoring
  --reason <0..4>           Revocation reason code (0=unspecified,1=keyCompromise,2=affiliationChanged,3=superseded,4=cessationOfOperation)
  --issuance-date <iso>     Credential issuance date
  --verified-at <iso>       Verification timestamp
  --help                    Show this help message`;

const BOOLEAN_FLAGS = new Set(["revoke", "help"]);
const VALUE_FLAGS = new Set([
  "subject",
  "kyc-level",
  "country",
  "issuance-date",
  "verified-at",
  "type",
  "reason",
]);

export function parseArgs(argv: string[]): ParsedArgs {
  const raw: Record<string, string> = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (!arg.startsWith("--")) {
      throw new Error(`Unexpected argument: ${arg}`);
    }
    const key = arg.slice(2);
    if (!BOOLEAN_FLAGS.has(key) && !VALUE_FLAGS.has(key)) {
      throw new Error(`Unknown flag: --${key}`);
    }
    if (BOOLEAN_FLAGS.has(key)) {
      raw[key] = "true";
      continue;
    }
    const value = argv[i + 1];
    if (value === undefined || value.startsWith("--")) {
      throw new Error(`Missing value for --${key}`);
    }
    raw[key] = value;
    i++;
  }

  let reason: number | undefined;
  if (raw["reason"] !== undefined) {
    if (!/^[0-4]$/.test(raw["reason"])) {
      throw new Error("--reason must be an integer between 0 and 4");
    }
    reason = Number(raw["reason"]);
  }

  return {
    subject: raw["subject"],
    kycLevel: raw["kyc-level"] ?? "basic",
    country: raw["country"] ?? "XX",
    revoke: raw["revoke"] === "true",
    issuanceDate: raw["issuance-date"] ?? "2026-06-28T12:00:00Z",
    verifiedAt: raw["verified-at"] ?? "2026-06-28T10:00:00Z",
    type: raw["type"],
    reason,
    help: raw["help"] === "true",
  };
}

export function printHelp(): void {
  console.log(USAGE);
}

export function normalizeSubjectAddress(subjectAddress: string): string {
  const subjectAddressUpper = subjectAddress.toUpperCase();
  const stellarAddressRegex = /^[GC][A-Z2-7]{55}$/;
  if (!stellarAddressRegex.test(subjectAddressUpper)) {
    throw new Error(
      "Error: --subject must be a valid Stellar address (G... or C..., 56 base32 characters)"
    );
  }
  return subjectAddressUpper;
}

export function requireEnv(name: string, env: NodeJS.ProcessEnv = process.env): string {
  const value = env[name];
  if (!value) {
    throw new Error(`Error: environment variable ${name} is not set`);
  }
  return value;
}

export interface IssueConfig {
  issuerSecret: string;
  identityOracleId: string;
  creditOracleId: string;
  revocationRegId: string;
  networkPassphrase: string;
  rpcUrl: string;
  simAccount: string;
}

export function loadConfig(env: NodeJS.ProcessEnv = process.env): IssueConfig {
  return {
    issuerSecret: requireEnv("ISSUER_SECRET", env),
    identityOracleId: requireEnv("IDENTITY_ORACLE_ID", env),
    creditOracleId: requireEnv("CREDIT_ORACLE_ID", env),
    revocationRegId: requireEnv("REVOCATION_REG_ID", env),
    networkPassphrase:
      env["NETWORK_PASSPHRASE"] ?? "Test SDF Network ; September 2015",
    rpcUrl: env["RPC_URL"] ?? "https://soroban-testnet.stellar.org",
    simAccount:
      env["SIM_ACCOUNT"] ??
      "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  };
}

export interface IssueDeps {
  sdk: {
    verifyVC(subjectAddress: string, vcHash: Buffer): Promise<boolean>;
    issueVC(
      issuerKeypair: { publicKey(): string },
      subjectAddress: string,
      vcHash: Buffer,
      type?: string
    ): Promise<string>;
    revokeVC(
      issuerKeypair: { publicKey(): string },
      vcHash: Buffer,
      reason?: number
    ): Promise<string>;
  };
  issuerKeypair: { publicKey(): string };
  log?: (message?: unknown, ...optional: unknown[]) => void;
}

export interface RunIssueOptions {
  subjectAddress: string;
  kycLevel: string;
  country: string;
  issuanceDate: string;
  verifiedAt: string;
  revokeAfterIssue: boolean;
  credentialType?: string;
  revocationReason?: number;
}

export interface RunIssueResult {
  vcHash: string;
  issueTxHash?: string;
  revocationTxHash?: string;
  alreadyAnchored: boolean;
  vc: object;
}

export async function runIssue(
  options: RunIssueOptions,
  deps: IssueDeps
): Promise<RunIssueResult> {
  const log = deps.log ?? console.log;
  const issuerAddress = deps.issuerKeypair.publicKey();
  const issuerDid = `did:stellar:testnet:${issuerAddress}`;
  const subjectDid = `did:stellar:testnet:${options.subjectAddress}`;

  const vc = buildKycCredential({
    issuerDid,
    subjectDid,
    kycLevel: options.kycLevel,
    country: options.country,
    issuanceDate: options.issuanceDate,
    verifiedAt: options.verifiedAt,
  });

  log("\nVerifiable Credential:");
  log(JSON.stringify(vc, null, 2));

  const canonical = canonicalize(vc);
  if (!canonical) {
    throw new Error("canonicalize() returned undefined — check your VC object");
  }

  log("\nCanonical form:");
  log(canonical);

  const vcHash = hashVC(vc);
  log("\nSHA-256 hash (hex):", vcHash.toString("hex"));

  const alreadyAnchored = await deps.sdk.verifyVC(options.subjectAddress, vcHash);
  if (alreadyAnchored) {
    log("\nVC already anchored, skipping.");
    return { vcHash: vcHash.toString("hex"), alreadyAnchored: true, vc };
  }

  log("\nAnchoring credential hash on-chain...");
  log("  Issuer :", issuerAddress);
  log("  Subject:", options.subjectAddress);

  const issueTxHash = await deps.sdk.issueVC(
    deps.issuerKeypair,
    options.subjectAddress,
    vcHash,
    options.credentialType
  );

  log("\nSuccess!");
  log("  Transaction hash:", issueTxHash);
  log(
    "  View on explorer:",
    `https://stellar.expert/explorer/testnet/tx/${issueTxHash}`
  );

  const confirmed = await deps.sdk.verifyVC(options.subjectAddress, vcHash);
  log("  Verified on-chain:", confirmed);

  let revocationTxHash: string | undefined;
  if (options.revokeAfterIssue) {
    log("\nRevoking credential hash on-chain...");
    revocationTxHash = await deps.sdk.revokeVC(
      deps.issuerKeypair,
      vcHash,
      options.revocationReason
    );
    log("  Revocation transaction hash:", revocationTxHash);
    log(
      "  View on explorer:",
      `https://stellar.expert/explorer/testnet/tx/${revocationTxHash}`
    );
  }

  log("\n--- Store this record off-chain ---");
  log({
    vcHash: vcHash.toString("hex"),
    issueTxHash,
    revocationTxHash,
    subject: options.subjectAddress,
    issuer: issuerAddress,
    anchoredAt: options.issuanceDate,
    vc,
  });

  return {
    vcHash: vcHash.toString("hex"),
    issueTxHash,
    revocationTxHash,
    alreadyAnchored: false,
    vc,
  };
}

export async function main(argv: string[] = process.argv.slice(2), env: NodeJS.ProcessEnv = process.env): Promise<void> {
  const args = parseArgs(argv);
  if (args.help) {
    printHelp();
    return;
  }

  if (!args.subject) {
    throw new Error("Error: --subject <G... or C...> is required");
  }

  const subjectAddress = normalizeSubjectAddress(args.subject);
  const config = loadConfig(env);

  const issuerKeypair = Keypair.fromSecret(config.issuerSecret);
  const sdk = new StellarDIDCreditSDK({
    identityOracleId: config.identityOracleId,
    creditOracleId: config.creditOracleId,
    revocationRegistryId: config.revocationRegId,
    networkPassphrase: config.networkPassphrase,
    rpcUrl: config.rpcUrl,
    simAccount: config.simAccount,
  }) as unknown as IssueDeps["sdk"];

  await runIssue(
    {
      subjectAddress,
      kycLevel: args.kycLevel,
      country: args.country,
      issuanceDate: args.issuanceDate,
      verifiedAt: args.verifiedAt,
      revokeAfterIssue: args.revoke,
      credentialType: args.type,
      revocationReason: args.reason,
    },
    { sdk, issuerKeypair }
  );
}
if (require.main === module) {
  main().catch((err) => {
    console.error("\nFailed:", err instanceof Error ? err.message : err);
    process.exit(1);
  });
}
