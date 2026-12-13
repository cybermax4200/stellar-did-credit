export type SDKErrorCode =
  | "INVALID_VC_HASH"
  | "MISSING_REVOCATION_REGISTRY"
  | "NOT_REGISTERED_ISSUER"
  | "TRANSACTION_FAILED"
  | "TRANSACTION_TIMEOUT"
  | "COOLDOWN_ACTIVE";

// ---------------------------------------------------------------------------
// Contract error hierarchy
// ---------------------------------------------------------------------------

/** Base class for typed errors returned by Soroban smart contracts. */
export class ContractError extends Error {
  constructor(
    public readonly code: number,
    public readonly contractName: string,
    message: string,
  ) {
    super(message);
    this.name = "ContractError";
  }
}

export class IdentityOracleError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "identity-oracle", message);
    this.name = "IdentityOracleError";
  }
}

export class CreditOracleError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "credit-oracle", message);
    this.name = "CreditOracleError";
  }
}

export class RevocationRegistryError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "revocation-registry", message);
    this.name = "RevocationRegistryError";
  }
}

export class GovernanceError extends ContractError {
  constructor(code: number, message: string) {
    super(code, "governance", message);
    this.name = "GovernanceError";
  }
}

// ---------------------------------------------------------------------------
// Error code maps (numeric code → human-readable variant name)
// ---------------------------------------------------------------------------

const IDENTITY_ORACLE_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "IssuerNotRegistered",
  4: "InvalidCID",
  5: "NoPendingAdmin",
  6: "DuplicateVC",
  7: "VCNotFound",
  8: "ContractPaused",
  9: "InvalidRevocationRegistry",
  10: "VCLimitReached",
  11: "InvalidIssuerTier",
};

const CREDIT_ORACLE_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "FeederNotRegistered",
  4: "LenderNotRegistered",
  5: "InvalidWeights",
  6: "NoPendingAdmin",
  7: "ComputeCooldownActive",
  8: "DisputeAlreadyPending",
  9: "DisputeNotFound",
  10: "InvalidInputKey",
  11: "InvalidIdentityOracle",
  12: "ContractPaused",
  13: "InvalidRecencyConfig",
  14: "TimelockNotExpired",
  15: "NoPendingWeights",
  16: "NotInitialized",
  17: "InvalidAmount",
  18: "InvalidComputeCooldown",
};

const REVOCATION_REGISTRY_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "IssuerMismatch",
  4: "NoPendingAdmin",
  5: "BatchTooLarge",
  6: "ContractPaused",
  7: "ReentrancyDetected",
  8: "InvalidBatchLimit",
  9: "EmptyBatch",
  10: "InvalidRevocationReason",
  11: "NotPaused",
};

const GOVERNANCE_ERROR_CODES: Record<number, string> = {
  1: "AlreadyInitialized",
  2: "NotAuthorized",
  3: "ProposalNotFound",
  4: "ProposalExpired",
  5: "ProposalNotExpired",
  6: "ProposalAlreadyExecuted",
  7: "InvalidWeights",
  8: "InvalidQuorum",
  9: "InvalidVoteWeight",
  10: "QuorumNotMet",
  11: "TimelockNotExpired",
  12: "VoterNotRegistered",
  13: "InsufficientVoteWeight",
  14: "ProposalAlreadyCancelled",
  15: "NoPendingWeights",
  16: "ContractPaused",
  17: "VoteTallyOverflow",
  18: "ProposalRejected",
  19: "InvalidVotingPeriod",
};

const ERROR_CODE_MAPS: Record<string, Record<number, string>> = {
  "identity-oracle": IDENTITY_ORACLE_ERROR_CODES,
  "credit-oracle": CREDIT_ORACLE_ERROR_CODES,
  "revocation-registry": REVOCATION_REGISTRY_ERROR_CODES,
  governance: GOVERNANCE_ERROR_CODES,
};

// ---------------------------------------------------------------------------
// Contract error parsing
// ---------------------------------------------------------------------------

const CONTRACT_ERROR_RE = /Error\(Contract,\s*#(\d+)\)/i;

/**
 * Parse a Soroban simulation or transaction error string and return the
 * numeric contract error code, or `null` if the string does not match the
 * `Error(Contract, #N)` pattern.
 */
export function parseContractErrorCode(errorString: string): number | null {
  const match = CONTRACT_ERROR_RE.exec(errorString);
  return match ? Number(match[1]) : null;
}

/**
 * Parse a Soroban error string and throw the appropriate typed contract error
 * for the given contract name.
 *
 * @param errorString - The raw error string from Soroban RPC
 * @param contractName - One of "identity-oracle", "credit-oracle",
 *   "revocation-registry", "governance"
 * @throws {IdentityOracleError | CreditOracleError | RevocationRegistryError |
 *   GovernanceError} when a recognized contract error code is found
 * @throws {Error} when the error string does not match a known contract error
 *   pattern (re-thrown as-is)
 */
export function throwContractError(
  errorString: string,
  contractName:
    | "identity-oracle"
    | "credit-oracle"
    | "revocation-registry"
    | "governance",
): never {
  const code = parseContractErrorCode(errorString);
  const codeMap = ERROR_CODE_MAPS[contractName];
  const variantName = code !== null && codeMap ? codeMap[code] : undefined;
  const message =
    code !== null && variantName
      ? `${variantName} (code ${code})`
      : errorString;

  switch (contractName) {
    case "identity-oracle":
      throw new IdentityOracleError(code ?? 0, message);
    case "credit-oracle":
      throw new CreditOracleError(code ?? 0, message);
    case "revocation-registry":
      throw new RevocationRegistryError(code ?? 0, message);
    case "governance":
      throw new GovernanceError(code ?? 0, message);
  }
}

export class SDKError extends Error {
  constructor(
    public readonly code: SDKErrorCode,
    message: string,
    options?: {
      cause?: unknown;
      transactionHash?: string;
      resultXdr?: string;
    },
  ) {
    super(message);
    if (options?.cause !== undefined) {
      this.cause = options.cause;
    }
    this.transactionHash = options?.transactionHash;
    this.resultXdr = options?.resultXdr;
    this.name = "SDKError";
  }

  declare readonly cause?: unknown;
  declare readonly transactionHash?: string;
  declare readonly resultXdr?: string;
}

export function isComputeCooldownActiveError(error: unknown): boolean {
  if (error === null || error === undefined) {
    return false;
  }

  if (typeof error === "number") {
    return error === 7;
  }

  const candidates: string[] = [];

  if (typeof error === "string") {
    candidates.push(error);
  } else if (typeof error === "object") {
    if ("code" in error) {
      const code = (error as { code?: unknown }).code;
      if (typeof code === "number" && code === 7) {
        return true;
      }
      if (typeof code === "string" && code.toLowerCase().includes("cooldown")) {
        return true;
      }
    }

    if ("message" in error) {
      const message = (error as { message?: unknown }).message;
      if (typeof message === "string") {
        candidates.push(message);
      }
    }
    if ("error" in error) {
      const nestedError = (error as { error?: unknown }).error;
      if (typeof nestedError === "string") {
        candidates.push(nestedError);
      } else if (nestedError && typeof nestedError === "object") {
        const nestedMessage = "message" in nestedError ? nestedError.message : undefined;
        if (typeof nestedMessage === "string") {
          candidates.push(nestedMessage);
        }
      }
    }
  }

  return candidates.some((candidate) => {
    const normalized = candidate.toLowerCase();
    return normalized.includes("cooldown") || parseContractErrorCode(candidate) === 7;
  });
}


/** Thrown when get_score is called for an address that has no computed score yet. */
export class ScoreNotComputedError extends Error {
  constructor(address?: string) {
    super(
      address
        ? `No score computed for address: ${address}`
        : "Score has not been computed",
    );
    this.name = "ScoreNotComputedError";
  }
}

export function createRevokeError(message: string, details: unknown): SDKError {
  if (containsIssuerMismatch(details)) {
    return new SDKError(
      "NOT_REGISTERED_ISSUER",
      "The issuer is not registered for this VC hash",
      { cause: details },
    );
  }

  if (details instanceof SDKError && details.code === "TRANSACTION_TIMEOUT") {
    return new SDKError("TRANSACTION_TIMEOUT", message, {
      cause: details,
      transactionHash: details.transactionHash,
      resultXdr: details.resultXdr,
    });
  }

  if (details instanceof SDKError && details.code === "TRANSACTION_FAILED") {
    if (containsIssuerMismatch(details.cause)) {
      return new SDKError(
        "NOT_REGISTERED_ISSUER",
        "The issuer is not registered for this VC hash",
        {
          cause: details,
          transactionHash: details.transactionHash,
          resultXdr: details.resultXdr,
        },
      );
    }

    return new SDKError("TRANSACTION_FAILED", message, {
      cause: details,
      transactionHash: details.transactionHash,
      resultXdr: details.resultXdr,
    });
  }

  return new SDKError("TRANSACTION_FAILED", message, { cause: details });
}

function containsIssuerMismatch(value: unknown): boolean {
  if (value instanceof RevocationRegistryError && value.code === 3) {
    return true;
  }
  if (value instanceof IdentityOracleError && value.code === 3) {
    return true;
  }
  const text = getErrorMessage(value).toLowerCase();
  return (
    text.includes("issuermismatch") ||
    text.includes("issuer mismatch") ||
    /error\(contract,\s*#3\)/i.test(text)
  );
}

export function getErrorMessage(value: unknown): string {
  if (value instanceof Error) {
    return value.message;
  }
  if (typeof value === "string") {
    return value;
  }
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}
