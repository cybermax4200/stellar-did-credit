import {
  SorobanRpc,
  TransactionBuilder,
  BASE_FEE,
  Account,
  xdr,
  Keypair,
} from "@stellar/stellar-sdk";
import { SDKError, throwContractError } from "./errors";
import type { NetworkType, ProtocolConfig, KeypairLike } from "./types";

/**
 * Network configurations for Stellar networks.
 */
export const NETWORK_CONFIGS: Record<
  Exclude<NetworkType, "custom">,
  Partial<ProtocolConfig>
> = {
  testnet: {
    networkPassphrase: "Test SDF Network ; September 2015",
    rpcUrl: "https://soroban-testnet.stellar.org",
    simAccount: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  },
  mainnet: {
    networkPassphrase: "Public Global Stellar Network ; September 2015",
    rpcUrl: "https://soroban-rpc.mainnet.stellarchain.io",
    // Note: SIM_ACCOUNT for mainnet must be set explicitly to a funded account
    simAccount: "",
  },
  futurenet: {
    networkPassphrase: "Test SDF Future Network ; October 2022",
    rpcUrl: "https://rpc-futurenet.stellar.org",
    simAccount: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
  },
};

/**
 * Create a ProtocolConfig with network-specific defaults.
 *
 * @param network - Network type (testnet, mainnet, futurenet, custom)
 * @param overrides - Configuration overrides
 * @returns Complete ProtocolConfig with network defaults applied
 */
export function createNetworkConfig(
  network: NetworkType,
  overrides: Partial<ProtocolConfig> = {},
): Partial<ProtocolConfig> {
  if (network === "custom") {
    return overrides;
  }

  const networkDefaults = NETWORK_CONFIGS[network];
  return {
    ...networkDefaults,
    ...overrides,
  };
}

export function getPublicKey(keypair: KeypairLike): string {
  return typeof keypair.publicKey === "function"
    ? keypair.publicKey()
    : keypair.publicKey;
}

type SendTransactionErrorFactory = (
  response: SorobanRpc.Api.SendTransactionResponse,
) => Error;

export async function sendTransactionWithRetry(
  server: SorobanRpc.Server,
  transaction: Parameters<SorobanRpc.Server["sendTransaction"]>[0],
  maxRetries = 3,
  errorFactory: SendTransactionErrorFactory,
): Promise<string> {
  const retries = normalizeMaxRetries(maxRetries);

  for (let attempt = 0; ; attempt++) {
    let response: SorobanRpc.Api.SendTransactionResponse;
    try {
      response = await server.sendTransaction(transaction);
    } catch (error) {
      if (!isRetryableError(error) || attempt >= retries) {
        throw error;
      }

      await sleep(getRetryDelayMs(attempt));
      continue;
    }

    // DUPLICATE means an earlier attempt already reached the RPC successfully.
    if (response.status === "PENDING" || response.status === "DUPLICATE") {
      return response.hash;
    }

    if (response.status !== "TRY_AGAIN_LATER" || attempt >= retries) {
      throw errorFactory(response);
    }

    await sleep(getRetryDelayMs(attempt));
  }
}

export async function waitForTransactionConfirmation(
  server: SorobanRpc.Server,
  txHash: string,
  operationName: string,
  timeoutMs = 20_000,
  delayMs = 1000,
): Promise<void> {
  const normalizedTimeoutMs = Number.isFinite(timeoutMs)
    ? Math.max(0, timeoutMs)
    : 30_000;
  const pollDelayMs = Number.isFinite(delayMs) ? Math.max(1, delayMs) : 1000;
  const deadline = Date.now() + normalizedTimeoutMs;

  for (;;) {
    if (Date.now() >= deadline) {
      throwTransactionTimeout(operationName, txHash);
    }

    let result: Awaited<ReturnType<SorobanRpc.Server["getTransaction"]>>;
    try {
      result = await withTimeout(
        server.getTransaction(txHash),
        deadline - Date.now(),
        () => createTransactionTimeoutError(operationName, txHash),
      );
    } catch (error) {
      if (error instanceof SDKError) {
        throw error;
      }
      if (!isRetryableError(error)) {
        throw error;
      }
      if (Date.now() >= deadline) {
        throwTransactionTimeout(operationName, txHash);
      }
      await sleep(Math.min(pollDelayMs, deadline - Date.now()));
      continue;
    }

    switch (result.status as string) {
      case "SUCCESS":
        return;
      case "FAILED": {
        const resultXdr = extractResultXdr(result);
        throw new SDKError(
          "TRANSACTION_FAILED",
          `${operationName} transaction failed for ${txHash}; resultXdr: ${resultXdr ?? "unknown"}`,
          {
            cause: result,
            transactionHash: txHash,
            resultXdr,
          },
        );
      }
      case "NOT_FOUND":
      case "PENDING":
        if (Date.now() >= deadline) {
          throwTransactionTimeout(operationName, txHash);
        }
        await sleep(Math.min(pollDelayMs, deadline - Date.now()));
        break;
      default:
        throw new Error(
          `Unexpected transaction status for ${txHash}: ${String(result.status)}`,
        );
    }
  }
}

function createTransactionTimeoutError(
  operationName: string,
  txHash: string,
): SDKError {
  return new SDKError(
    "TRANSACTION_TIMEOUT",
    `Timed out waiting for ${operationName} transaction confirmation: ${txHash}`,
  );
}

function throwTransactionTimeout(operationName: string, txHash: string): never {
  throw createTransactionTimeoutError(operationName, txHash);
}

export function getConfirmationTimeoutMs(config: ProtocolConfig): number {
  return config.confirmationTimeoutMs ?? (config.timeoutSeconds ?? 30) * 1000;
}

export function getTransactionPollIntervalMs(config: ProtocolConfig): number {
  const configured = config.pollIntervalMs;
  if (!Number.isFinite(configured) || configured === undefined) {
    return 5000;
  }
  return Math.max(1, configured);
}

function extractResultXdr(value: unknown): string | undefined {
  if (typeof value !== "object" || value === null) {
    return undefined;
  }

  const candidate = value as Record<string, unknown>;
  const raw =
    candidate["resultXdr"] ??
    candidate["result_xdr"] ??
    candidate["errorResultXdr"] ??
    candidate["error_result_xdr"];
  return raw === undefined || raw === null ? undefined : String(raw);
}

function normalizeMaxRetries(maxRetries: number): number {
  return Number.isFinite(maxRetries) ? Math.max(0, Math.floor(maxRetries)) : 3;
}

function getRetryDelayMs(attempt: number): number {
  return 1000 * 2 ** attempt;
}

function isRetryableError(error: unknown): boolean {
  const candidate = error as {
    code?: unknown;
    status?: unknown;
    statusCode?: unknown;
    response?: { status?: unknown; statusCode?: unknown };
  } | null;

  const httpStatus = [
    candidate?.status,
    candidate?.statusCode,
    candidate?.response?.status,
    candidate?.response?.statusCode,
  ]
    .map((status) => Number(status))
    .find((status) => Number.isInteger(status) && status > 0);
  if (httpStatus !== undefined) {
    return [408, 429, 500, 502, 503, 504].includes(httpStatus);
  }

  const code = String(candidate?.code ?? "").toUpperCase();
  if (
    [
      "ECONNRESET",
      "ECONNREFUSED",
      "ENETUNREACH",
      "ETIMEDOUT",
      "EAI_AGAIN",
    ].includes(code)
  ) {
    return true;
  }

  const message =
    error instanceof Error
      ? error.message.toLowerCase()
      : String(error).toLowerCase();
  return /\b503\b|timeout|timed out|network|fetch failed|unavailable|socket/.test(
    message,
  );
}

function withTimeout<T>(
  promise: Promise<T>,
  timeoutMs: number,
  createError: () => Error,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(
      () => reject(createError()),
      Math.max(0, timeoutMs),
    );

    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(timer);
        reject(error);
      },
    );
  });
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export abstract class RpcClientBase {
  constructor(
    protected readonly config: ProtocolConfig,
    protected readonly server: SorobanRpc.Server,
  ) {}

  protected async submitContractTransaction(
    signerKeypair: KeypairLike,
    contractName:
      | "identity-oracle"
      | "credit-oracle"
      | "revocation-registry"
      | "governance",
    operation: xdr.Operation,
    operationName: string,
  ): Promise<string> {
    const server = this.server;
    const publicKey = getPublicKey(signerKeypair);
    const accountData = await server.getAccount(publicKey);
    const sourceAccount = new Account(publicKey, accountData.sequenceNumber());

    const tx = new TransactionBuilder(sourceAccount, {
      fee: this.config.baseFee ?? BASE_FEE,
      networkPassphrase: this.config.networkPassphrase,
    })
      .addOperation(operation)
      .setTimeout(this.config.timeoutSeconds ?? 30)
      .build();

    const sim = await server.simulateTransaction(tx);

    if (SorobanRpc.Api.isSimulationError(sim)) {
      throwContractError(sim.error ?? "Simulation failed", contractName);
    }

    if (!SorobanRpc.Api.isSimulationSuccess(sim)) {
      throw new Error("Simulation returned unexpected response");
    }

    const preparedTx = SorobanRpc.assembleTransaction(tx, sim).build();
    preparedTx.sign(signerKeypair as Keypair);

    const txHash = await sendTransactionWithRetry(
      server,
      preparedTx,
      this.config.maxRetries,
      (response) =>
        new Error(`Transaction submission failed: ${response.errorResult}`),
    );

    await waitForTransactionConfirmation(
      server,
      txHash,
      operationName,
      getConfirmationTimeoutMs(this.config),
      getTransactionPollIntervalMs(this.config),
    );

    return txHash;
  }
}
