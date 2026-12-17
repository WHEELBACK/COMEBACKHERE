import { describe, it, expect } from "vitest"
import { parseDistributionEnvelope } from "./fee-distributor.js"

describe("parseDistributionEnvelope", () => {
  it("returns null for malformed JSON without throwing", () => {
    expect(parseDistributionEnvelope("{truncated")).toBeNull()
  })

  it("rejects non-object and schema-mismatched payloads", () => {
    expect(parseDistributionEnvelope("null")).toBeNull()
    expect(parseDistributionEnvelope("[]")).toBeNull()
    expect(
      parseDistributionEnvelope(JSON.stringify({ job: {}, enqueued_at: "not-a-date" })),
    ).toBeNull()
    expect(
      parseDistributionEnvelope(
        JSON.stringify({
          job: {
            idempotency_key: "k1",
            merchant_address: "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
            token: "USDC",
            gross_amount: "1000",
          },
          enqueued_at: "2026-01-01T00:00:00.000Z",
          unexpected: true,
        }),
      ),
    ).toBeNull()
  })
})
