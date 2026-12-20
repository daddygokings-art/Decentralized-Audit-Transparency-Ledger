import { parseLabels } from "../EventBusMetricsReporter";

describe("parseLabels", () => {
  let warn: jest.SpyInstance;
  beforeEach(() => {
    warn = jest.spyOn(console, "warn").mockImplementation(() => undefined);
  });
  afterEach(() => warn.mockRestore());

  it("parses a valid label object", () => {
    expect(parseLabels('{"topic":"a"}')).toEqual({ topic: "a" });
    expect(warn).not.toHaveBeenCalled();
  });

  it("falls back to empty labels on corrupted JSON", () => {
    expect(parseLabels('{"topic":')).toEqual({});
    expect(warn).toHaveBeenCalledTimes(1);
  });

  it("rejects schema-mismatched payloads", () => {
    for (const bad of ["null", "[1]", '"x"', '{"a":1}']) {
      expect(parseLabels(bad)).toEqual({});
    }
    expect(warn).toHaveBeenCalledTimes(4);
  });
});
