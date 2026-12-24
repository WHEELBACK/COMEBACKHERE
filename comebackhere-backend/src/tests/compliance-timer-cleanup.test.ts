/**
 * Timer cleanup tests for compliance routes (#1226).
 *
 * Verifies:
 *  1. `clearPendingTimers()` clears every pending setTimeout handle created
 *     by this module (zero leaked handles after teardown).
 *  2. `callComplianceOp()` aborts its confirmation polling loop mid-flight
 *     when `clearPendingTimers()` is called (stale callbacks are guarded).
 *  3. `callComplianceOp()` leaves zero pending timers after its polling loop
 *     completes normally, even when every poll returns NOT_FOUND.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from "vitest"
import { SorobanRpc, SorobanDataBuilder, xdr, nativeToScVal } from "stellar-sdk"
import { callComplianceOp, clearPendingTimers, type SorobanClient } from "../routes/compliance.js"

const VALID_ADDRESS = "GDR7WUDWIKWVBCUBVYLOGT3TJF5FGNQU5U7TACDDA2ZIQUETGGUET5XT"
const SIGNER_SECRET = "SD6O7ZRNX5ILY5WSQR5CEWBYXRPWZNZARH3TWWPCVEC3Q5HC6D63BEJQ"
const COMPLIANCE_CONTRACT = "CCV2XK5LVOV2XK5LVOV2XK5LVOV2XK5LVOV2XK5LVOV2XK5LVOV2XMCW"
const NETWORK = "Standalone Network ; February 2025"

const PARSED_SIM_SUCCESS = {
  _parsed: true,
  latestLedger: 1,
  events: [],
  minResourceFee: "0",
  transactionData: new SorobanDataBuilder(),
  result: { auth: [], retval: xdr.ScVal.scvVoid() },
}

const fakeAccount = {
  accountId: () => VALID_ADDRESS,
  sequenceNumber: () => "100",
  incrementSequenceNumber: vi.fn(),
}

function makeMockClient(overrides: Partial<SorobanClient> = {}): SorobanClient {
  return {
    getAccount: vi.fn(),
    simulateTransaction: vi.fn(),
    sendTransaction: vi.fn(),
    getTransaction: vi.fn(),
    ...overrides,
  } as SorobanClient
}

async function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => process.nextTick(resolve))
}

describe("compliance timer cleanup (#1226)", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
    clearPendingTimers()
    vi.restoreAllMocks()
  })

  it("clearPendingTimers() clears pending handles — zero leaked timers", async () => {
    const client = makeMockClient({
      getAccount: vi.fn().mockResolvedValue(fakeAccount),
      simulateTransaction: vi.fn().mockResolvedValue(PARSED_SIM_SUCCESS),
      sendTransaction: vi.fn().mockResolvedValue({ status: "PENDING", hash: "compliance-hash" }),
      getTransaction: vi.fn().mockResolvedValue({
        status: SorobanRpc.Api.GetTransactionStatus.NOT_FOUND,
        latestLedger: 1,
        latestLedgerCloseTime: 0,
        oldestLedger: 1,
        oldestLedgerCloseTime: 0,
      }),
    })

    const args = [nativeToScVal(VALID_ADDRESS, { type: "address" })]

    const promise = callComplianceOp(
      "allow_address",
      args,
      client as any,
      COMPLIANCE_CONTRACT,
      SIGNER_SECRET,
      NETWORK,
    )

    await flushMicrotasks()
    // callComplianceOp registered one delay timer for the confirmation loop.
    expect(vi.getTimerCount()).toBe(1)

    clearPendingTimers()

    // No timer handles may remain after teardown.
    expect(vi.getTimerCount()).toBe(0)

    // The polling loop was aborted mid-flight.
    await expect(promise).rejects.toMatchObject({
      message: expect.stringMatching(/timeout/i),
      status: 504,
    })
    expect(client.getTransaction).not.toHaveBeenCalled()
  })

  it("callComplianceOp leaves zero pending timers after the polling loop completes", async () => {
    const client = makeMockClient({
      getAccount: vi.fn().mockResolvedValue(fakeAccount),
      simulateTransaction: vi.fn().mockResolvedValue(PARSED_SIM_SUCCESS),
      sendTransaction: vi.fn().mockResolvedValue({ status: "PENDING", hash: "compliance-hash" }),
      getTransaction: vi.fn().mockResolvedValue({
        status: SorobanRpc.Api.GetTransactionStatus.SUCCESS,
        latestLedger: 1,
        latestLedgerCloseTime: 0,
        oldestLedger: 1,
        oldestLedgerCloseTime: 0,
      }),
    })

    const args = [nativeToScVal(VALID_ADDRESS, { type: "address" })]

    const promise = callComplianceOp(
      "allow_address",
      args,
      client as any,
      COMPLIANCE_CONTRACT,
      SIGNER_SECRET,
      NETWORK,
    )

    await flushMicrotasks()
    expect(vi.getTimerCount()).toBe(1)

    vi.advanceTimersByTime(1000)
    await flushMicrotasks()

    const result = await promise
    expect(result.status).toBe("Allowed")
    expect(result.hash).toBe("compliance-hash")
    expect(vi.getTimerCount()).toBe(0)
    expect(client.getTransaction).toHaveBeenCalledTimes(1)
  })

  it("callComplianceOp drains all pending timers after a full NOT_FOUND polling loop", async () => {
    const client = makeMockClient({
      getAccount: vi.fn().mockResolvedValue(fakeAccount),
      simulateTransaction: vi.fn().mockResolvedValue(PARSED_SIM_SUCCESS),
      sendTransaction: vi.fn().mockResolvedValue({ status: "PENDING", hash: "compliance-hash" }),
      getTransaction: vi.fn().mockResolvedValue({
        status: SorobanRpc.Api.GetTransactionStatus.NOT_FOUND,
        latestLedger: 1,
        latestLedgerCloseTime: 0,
        oldestLedger: 1,
        oldestLedgerCloseTime: 0,
      }),
    })

    const args = [nativeToScVal(VALID_ADDRESS, { type: "address" })]

    const promise = callComplianceOp(
      "allow_address",
      args,
      client as any,
      COMPLIANCE_CONTRACT,
      SIGNER_SECRET,
      NETWORK,
    )

    // Pump the fake timers to drive all 10 confirmation-poll iterations.
    for (let i = 0; i < 12; i++) {
      await flushMicrotasks()
      if (vi.getTimerCount() === 0) break
      vi.advanceTimersByTime(1000)
      await flushMicrotasks()
    }

    await expect(promise).rejects.toMatchObject({
      message: expect.stringMatching(/timeout/i),
      status: 504,
    })
    expect(client.getTransaction).toHaveBeenCalledTimes(10)
    expect(vi.getTimerCount()).toBe(0)
  })
})
