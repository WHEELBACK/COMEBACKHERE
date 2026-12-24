/**
 * Timer cleanup tests for the indexer (#1223).
 *
 * Verifies:
 *  1. All setTimeout handles created by the indexer poll loop are cleared on
 *     teardown (zero pending timers after stopIndexer).
 *  2. Rapid consecutive startIndexer calls do not spawn overlapping loops
 *     (exactly one timer handle at a time).
 *  3. After stopIndexer, advancing fake timers does not trigger new polls
 *     (stale callbacks are guarded by the generation check).
 */

import { describe, it, expect, vi, beforeEach, afterEach } from "vitest"
import { startIndexer, stopIndexer, type IndexerRpc } from "../indexer.js"

// A minimal mock RPC that never returns events, so the indexer keeps polling.
function makeMockRpc(): IndexerRpc {
  return {
    getEvents: vi.fn().mockResolvedValue({ events: [], latestLedger: 1 }),
    getLatestLedger: vi.fn().mockResolvedValue({ sequence: 1 }),
  } as unknown as IndexerRpc
}

const CONTRACT_ID = "CCV2XK5LVOV2XK5LVOV2XK5LVOV2XK5LVOV2XK5LVOV2XK5LVOV2XMCW"

async function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => process.nextTick(resolve))
}

// Wait for pollOnce to advance past the initial ledger fetch. All mocks resolve
// immediately, so a few microtask flushes are enough for pollOnce to schedule
// the recurring setTimeout.
async function waitForFirstPoll(rpc: IndexerRpc): Promise<void> {
  for (let i = 0; i < 100; i++) {
    await flushMicrotasks()
    if ((rpc.getEvents as ReturnType<typeof vi.fn>).mock.calls.length > 0) {
      return
    }
  }
  throw new Error("indexer did not schedule a first poll")
}

describe("indexer timer cleanup (#1223)", () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
    stopIndexer()
    vi.restoreAllMocks()
  })

  it("clears all timer handles on teardown — zero pending timers", async () => {
    const rpc = makeMockRpc()

    await startIndexer({
      rpcUrl: "http://localhost:8000",
      contractId: CONTRACT_ID,
      pollIntervalMs: 50,
      _redisClient: null,
      _db: null,
      _rpc: rpc,
      onError: () => {/* suppress poll errors */},
    })

    await waitForFirstPoll(rpc)

    // Exactly one recurring timer should be pending.
    expect(vi.getTimerCount()).toBe(1)

    stopIndexer()

    // No timer handles may remain after teardown.
    expect(vi.getTimerCount()).toBe(0)
  })

  it("does not spawn overlapping loops on rapid re-start", async () => {
    const rpc = makeMockRpc()

    await startIndexer({
      rpcUrl: "http://localhost:8000",
      contractId: CONTRACT_ID,
      pollIntervalMs: 50,
      _redisClient: null,
      _db: null,
      _rpc: rpc,
      onError: () => {},
    })

    await waitForFirstPoll(rpc)

    const firstTimerCount = vi.getTimerCount()
    expect(firstTimerCount).toBe(1)

    // Re-start without stopping — the previous timer must be cleared first.
    await startIndexer({
      rpcUrl: "http://localhost:8000",
      contractId: CONTRACT_ID,
      pollIntervalMs: 50,
      _redisClient: null,
      _db: null,
      _rpc: rpc,
      onError: () => {},
    })

    await waitForFirstPoll(rpc)

    // Still exactly one timer (the old one was cleared, not stacked).
    expect(vi.getTimerCount()).toBe(1)

    stopIndexer()
    expect(vi.getTimerCount()).toBe(0)
  })

  it("stale timer callbacks do not trigger new polls after stopIndexer", async () => {
    const rpc = makeMockRpc()

    await startIndexer({
      rpcUrl: "http://localhost:8000",
      contractId: CONTRACT_ID,
      pollIntervalMs: 50,
      _redisClient: null,
      _db: null,
      _rpc: rpc,
      onError: () => {},
    })

    await waitForFirstPoll(rpc)

    stopIndexer()

    // Advance timers far beyond the interval — no new poll should fire.
    vi.advanceTimersByTime(10_000)

    expect((rpc.getEvents as ReturnType<typeof vi.fn>)).toHaveBeenCalledTimes(1)
    expect(vi.getTimerCount()).toBe(0)
  })
})
