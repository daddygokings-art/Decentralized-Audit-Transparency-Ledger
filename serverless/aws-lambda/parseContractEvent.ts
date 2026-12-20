import { ContractEvent } from "../core/types";

export type ParseResult = { ok: true; event: ContractEvent } | { ok: false; error: string };

/** Safely parse and shape-check a JSON string as a ContractEvent. Never throws. */
export function parseContractEvent(raw: unknown): ParseResult {
  if (typeof raw !== "string") return { ok: false, error: "payload is not a string" };
  let value: any;
  try {
    value = JSON.parse(raw);
  } catch (err: any) {
    return { ok: false, error: `malformed JSON: ${err?.message ?? String(err)}` };
  }
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    return { ok: false, error: "payload is not a JSON object" };
  }
  const strings = ["id", "eventType", "submitter", "eventHash"];
  const numbers = ["index", "timestamp"];
  for (const k of strings) {
    if (typeof value[k] !== "string") return { ok: false, error: `field "${k}" must be a string` };
  }
  for (const k of numbers) {
    if (typeof value[k] !== "number" || !Number.isFinite(value[k])) {
      return { ok: false, error: `field "${k}" must be a finite number` };
    }
  }
  const md = value.metadata;
  if (typeof md !== "string" && (md === null || typeof md !== "object")) {
    return { ok: false, error: `field "metadata" must be an object or string` };
  }
  return { ok: true, event: value as ContractEvent };
}
