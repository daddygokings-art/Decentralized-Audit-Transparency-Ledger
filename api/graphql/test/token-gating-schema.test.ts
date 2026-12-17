import { describe, expect, it } from "vitest";
import { buildASTSchema, parse, print, validate } from "graphql";
import tokenGatingTypeDefs, { tokenGatingTypeDefs as namedTypeDefs } from "../src/token-gating-schema";

const base = `
  type Query { _empty: String }
  type Mutation { _empty: String }
  type Subscription { _empty: String }
`;
const schema = buildASTSchema(parse(`${base}\n${print(tokenGatingTypeDefs)}`));

describe("token-gating-schema", () => {
  it("exports the same parsed document as default and named exports", () => {
    expect(namedTypeDefs).toBe(tokenGatingTypeDefs);
    expect(tokenGatingTypeDefs.kind).toBe("Document");
    expect(tokenGatingTypeDefs.definitions.length).toBeGreaterThan(20);
  });

  it("defines token standards and subgraph event types", () => {
    const standards: any = schema.getType("TokenStandard");
    expect(standards.getValues().map((value: any) => value.name)).toEqual([
      "STELLAR_ASSET", "ERC20", "ERC721", "ERC1155",
    ]);
    const events: any = schema.getType("SubgraphEventType");
    expect(events.getValues().map((value: any) => value.name)).toEqual(expect.arrayContaining([
      "EVENT_LOGGED", "GOVERNANCE", "SNAPSHOT", "ARCHIVE",
    ]));
  });

  it("defines core token, holding, verification, marketplace, and stats types", () => {
    for (const name of [
      "SubgraphEvent", "TokenSpec", "TokenTier", "TierHolding", "VerificationRecord",
      "StreamAccessControl", "UserStreamAccess", "MarketplaceListing", "PageInfo",
      "MarketplacePurchaseResult", "TokenGatingStats", "TierStatistics",
    ]) {
      expect(schema.getType(name), name).toBeDefined();
    }
    const tier: any = schema.getType("TokenTier");
    expect(String(tier.getFields().purchasePrice.type)).toBe("BigInt!");
    expect(String(tier.getFields().tokenRequirements.type)).toBe("[TokenSpec!]!");
  });

  it("extends query, mutation, and subscription roots", () => {
    expect(schema.getQueryType()?.getFields()).toHaveProperty("tokenTiers");
    expect(schema.getQueryType()?.getFields()).toHaveProperty("subgraphEvents");
    expect(schema.getQueryType()?.getFields()).toHaveProperty("verifyTokenBalance");
    expect(schema.getMutationType()?.getFields()).toHaveProperty("createTokenTier");
    expect(schema.getMutationType()?.getFields()).toHaveProperty("purchaseFromMarketplace");
    expect(schema.getSubscriptionType()?.getFields()).toHaveProperty("tierUpdated");
    expect(schema.getSubscriptionType()?.getFields()).toHaveProperty("purchaseCompleted");
  });

  it("defines inputs and BigInt scalar, and validates operations", () => {
    for (const name of ["TokenSpecInput", "MarketplaceListingInput", "VerificationInput", "BigInt"]) {
      expect(schema.getType(name), name).toBeDefined();
    }
    expect(validate(schema, parse("{ tokenTiers { tierId enabled } }"))).toEqual([]);
    expect(validate(schema, parse("{ tokenTier { tierId } }")).length).toBeGreaterThan(0);
    expect(validate(schema, parse("{ unknownField }"))[0].message).toContain("unknownField");
    expect(() => parse("{ tokenTiers( }")).toThrow();
  });
});
