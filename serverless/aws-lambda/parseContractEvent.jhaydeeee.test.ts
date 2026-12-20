import { describe, expect, it } from "vitest";
import { parseContractEvent } from "./parseContractEvent";

const valid = { id: "a", index: 1, timestamp: 2, eventType: "T", submitter: "S", metadata: {}, eventHash: "h" };

describe("parseContractEvent", () => {
  it("accepts a valid event", () => {
    expect(parseContractEvent(JSON.stringify(valid)).ok).toBe(true);
  });
  it("rejects malformed JSON without throwing", () => {
    expect(parseContractEvent("{oops").ok).toBe(false);
  });
  it("rejects non-objects and missing or mistyped keys", () => {
    expect(parseContractEvent("null").ok).toBe(false);
    expect(parseContractEvent("[]").ok).toBe(false);
    expect(parseContractEvent(JSON.stringify({ ...valid, index: "1" })).ok).toBe(false);
    expect(parseContractEvent(JSON.stringify({ ...valid, id: undefined })).ok).toBe(false);
  });
});
