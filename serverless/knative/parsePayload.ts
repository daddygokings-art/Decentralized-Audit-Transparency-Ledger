import { ContractEvent } from "../core/types";

export class PayloadError extends Error {}

/** Safely parse a request body into an event; throws PayloadError on malformed or wrongly shaped input. */
export function parsePayload(body: string): ContractEvent {
  let payload: unknown;
  try {
    payload = JSON.parse(body);
  } catch (err: any) {
    console.warn(`[knative] Malformed JSON body (${body.length} bytes): ${err.message}`);
    throw new PayloadError(`Malformed JSON payload: ${err.message}`);
  }
  if (typeof payload !== "object" || payload === null || Array.isArray(payload)) {
    console.warn("[knative] Rejected payload: expected a JSON object");
    throw new PayloadError("Invalid payload: expected a JSON object");
  }
  const data = (payload as { data?: unknown }).data;
  const event = data === undefined || data === null || data === "" ? payload : data;
  if (typeof event !== "object" || event === null || Array.isArray(event)) {
    console.warn("[knative] Rejected payload: 'data' is not an object");
    throw new PayloadError("Invalid payload: 'data' must be a JSON object");
  }
  return event as ContractEvent;
}
