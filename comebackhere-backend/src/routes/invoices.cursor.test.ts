import { describe, it, expect } from "vitest"
import { decodeInvoiceCursor, encodeInvoiceCursor, parseInvoiceCursorPayload } from "./invoices.js"

describe("invoice cursor JSON parsing and validation", () => {
  it("accepts a valid encoded cursor", () => {
    const encoded = encodeInvoiceCursor({
      created_at: new Date("2026-01-01T00:00:00.000Z"),
      invoice_id: "inv_123",
    })
    expect(decodeInvoiceCursor(encoded)).toEqual({
      createdAt: Date.parse("2026-01-01T00:00:00.000Z"),
      invoiceId: "inv_123",
    })
  })

  it("returns null for malformed JSON without throwing", () => {
    expect(parseInvoiceCursorPayload("{bad json")).toBeNull()
  })

  it("rejects schema-mismatched payloads and unexpected keys", () => {
    expect(parseInvoiceCursorPayload("null")).toBeNull()
    expect(parseInvoiceCursorPayload("[]")).toBeNull()
    expect(parseInvoiceCursorPayload(JSON.stringify({ createdAt: -1, invoiceId: "inv_1" }))).toBeNull()
    expect(parseInvoiceCursorPayload(JSON.stringify({ createdAt: 1000, invoiceId: "" }))).toBeNull()
    expect(
      parseInvoiceCursorPayload(JSON.stringify({ createdAt: 1000, invoiceId: "inv_1", extra: true })),
    ).toBeNull()
  })
})
