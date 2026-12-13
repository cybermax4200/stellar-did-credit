import {
  SorobanRpc,
  scValToNative,
  xdr
} from "@stellar/stellar-sdk";
import type { ProtocolConfig, Unsubscribe, DisputeEventType, DisputeStatus, ScoreEvent, DisputeEvent } from "./types";

const DISPUTE_EVENT_STATUS: Record<DisputeEventType, DisputeStatus> = {
  DsptFild: "Pending",
  DsptRslv: "Resolved",
  DsptRjct: "Rejected",
  DsptExpr: "Expired",
};

const DISPUTE_EVENT_TOPICS: DisputeEventType[] = [
  "DsptFild",
  "DsptRslv",
  "DsptRjct",
  "DsptExpr",
];

function parseEventTuple(
  scVal: xdr.ScVal,
  eventName: string,
  expectedLength: number,
): unknown[] {
  const native = scValToNative(scVal);
  if (!Array.isArray(native) || native.length !== expectedLength) {
    throw new Error(
      `${eventName} event data must be a tuple with ${expectedLength} values`,
    );
  }
  return native;
}

/**
 * Names the event a polled record belongs to. A single-topic subscription can
 * answer without decoding; multi-topic subscriptions read the event topic.
 */
function resolveEventName(
  event: { topic?: xdr.ScVal[] },
  eventNames: readonly string[],
): string {
  if (eventNames.length === 1) {
    return eventNames[0];
  }

  const topic = event.topic?.[0];
  if (topic === undefined) {
    return "";
  }

  const decoded = String(scValToNative(topic));
  return eventNames.includes(decoded) ? decoded : "";
}

function toBuffer(value: unknown): Buffer {
  if (Buffer.isBuffer(value)) {
    return value;
  }
  if (value instanceof Uint8Array) {
    return Buffer.from(value);
  }
  throw new Error("event data contains an invalid byte value");
}

export function subscribeToEvents(
  server: SorobanRpc.Server,
  config: ProtocolConfig,
  contractId: string,
  eventName: string | readonly string[],
  handleValue: (
    value: xdr.ScVal,
    eventName: string,
    event: SorobanRpc.Api.EventResponse,
  ) => void,
): Unsubscribe {
  const eventNames = typeof eventName === "string" ? [eventName] : eventName;
  const pollIntervalMs = config.pollIntervalMs ?? 1000;
  if (!Number.isFinite(pollIntervalMs) || pollIntervalMs <= 0) {
    throw new Error("pollIntervalMs must be a positive number");
  }

  let active = true;
  let polling = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let lastSeenLedger: number | undefined;

  const poll = async (): Promise<void> => {
    if (!active || polling) {
      return;
    }

    polling = true;
    try {
      if (lastSeenLedger === undefined) {
        const latestLedger = await server.getLatestLedger();
        lastSeenLedger = latestLedger.sequence;
      }

      if (!active) {
        return;
      }

      const response = await server.getEvents({
        startLedger: lastSeenLedger,
        filters: [
          {
            type: "contract",
            contractIds: [contractId],
            topics: eventNames.map((name) => [
              xdr.ScVal.scvSymbol(name).toXDR("base64"),
            ]),
          },
        ],
        limit: 100,
      });

      const latestEventLedger = response.events.reduce(
        (highestLedger, event) => Math.max(highestLedger, event.ledger),
        lastSeenLedger,
      );
      lastSeenLedger = Math.max(response.latestLedger, latestEventLedger) + 1;

      for (const event of response.events) {
        if (!active) {
          break;
        }
        handleValue(event.value, resolveEventName(event, eventNames), event);
      }
    } catch {
      // Keep polling after transient RPC failures. The ledger cursor is only
      // advanced after a successful getEvents response.
    } finally {
      polling = false;
      if (active) {
        timer = setTimeout(() => void poll(), pollIntervalMs);
      }
    }
  };

  void poll();

  return () => {
    active = false;
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
  };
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
export function onVCAnchored(
  server: SorobanRpc.Server,
  config: ProtocolConfig,
  contractId: string,
  callback: (issuer: string, subject: string, vcHash: Buffer) => void,
): Unsubscribe {
  return subscribeToEvents(server, config, contractId, "VCAnch", (value) => {
    const [issuer, subject, vcHash] = parseEventTuple(value, "VCAnch", 3);
    callback(String(issuer), String(subject), toBuffer(vcHash));
  });
}

/**
 * Poll for Score events emitted by a credit-oracle contract.
 *
 * @param contractId - Credit-oracle contract ID to monitor
 * @param callback - Called with the subject address and computed score
 * @returns A function that stops future polls for this subscription
 */
export function onScoreComputed(
  server: SorobanRpc.Server,
  config: ProtocolConfig,
  contractId: string,
  callback: (subject: string, score: number) => void,
): Unsubscribe {
  return subscribeToEvents(server, config, contractId, "Score", (value) => {
    const [subject, score] = parseEventTuple(value, "Score", 2);
    callback(String(subject), Number(score));
  });
}

/**
 * Poll for Revoked events emitted by a revocation-registry contract.
 *
 * @param contractId - Revocation-registry contract ID to monitor
 * @param callback - Called with the issuer and 32-byte VC hash
 * @returns A function that stops future polls for this subscription
 */
export function onVCRevoked(
  server: SorobanRpc.Server,
  config: ProtocolConfig,
  contractId: string,
  callback: (issuer: string, vcHash: Buffer) => void,
): Unsubscribe {
  return subscribeToEvents(server, config, contractId, "Revoked", (value) => {
    const [issuer, vcHash] = parseEventTuple(value, "Revoked", 2);
    callback(String(issuer), toBuffer(vcHash));
  });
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
export function subscribeToDisputeEvents(
  server: SorobanRpc.Server,
  config: ProtocolConfig,
  subject: string,
  callback: (event: DisputeEvent) => void,
): Unsubscribe {
  return subscribeToEvents(server, config, 
    config.creditOracleId,
    DISPUTE_EVENT_TOPICS,
    (value, eventName) => {
      const status = DISPUTE_EVENT_STATUS[eventName as DisputeEventType];
      if (status === undefined) {
        return;
      }

      const [eventSubject, inputKey] = parseEventTuple(value, eventName, 2);
      if (String(eventSubject) !== subject) {
        return;
      }

      callback({
        eventType: eventName as DisputeEventType,
        subject: String(eventSubject),
        inputKey: String(inputKey),
        status,
      });
    },
  );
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
export function subscribeToScoreEvents(
  server: SorobanRpc.Server,
  config: ProtocolConfig,callback: (event: ScoreEvent) => void): Unsubscribe {
  return subscribeToEvents(server, config, 
    config.creditOracleId,
    "Score",
    (value, _eventName, rawEvent) => {
      const [subject, score] = parseEventTuple(value, "Score", 2);
      callback({
        subject: String(subject),
        score: Number(score),
        ledger: rawEvent.ledger,
        timestamp: Math.floor(
          new Date(rawEvent.ledgerClosedAt).getTime() / 1000,
        ),
      });
    },
  );
}
