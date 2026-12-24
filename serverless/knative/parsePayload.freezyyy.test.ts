import { describe, it, expect, vi } from "vitest";
import { parsePayload, PayloadError } from "./parsePayload";

describe("parsePayload", () => {
  vi.spyOn(console, "warn").mockImplementation(() => undefined);

  it("returns a plain event object", () => {
    expect(parsePayload('{"a":1}')).toEqual({ a: 1 });
  });
  it("unwraps CloudEvents data", () => {
    expect(parsePayload('{"data":{"a":2}}')).toEqual({ a: 2 });
  });
  it("rejects corrupted JSON", () => {
    expect(() => parsePayload('{"a":')).toThrow(PayloadError);
  });
  it("rejects wrong shapes", () => {
    for (const bad of ["null", "[1]", "3", '{"data":"x"}']) {
      expect(() => parsePayload(bad)).toThrow(PayloadError);
    }
  });
});
