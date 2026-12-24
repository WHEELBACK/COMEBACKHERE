import { describe, expect, it, vi } from "vitest"
import { InMemoryDeduplicationStore } from "../middleware/webhookSignatureVerification.js"

describe("InMemoryDeduplicationStore timer cleanup", () => {
  it("tracks a delivery id until its expiry timer fires", async () => {
    vi.useFakeTimers()
    try {
      const store = new InMemoryDeduplicationStore()
      store.add("delivery-1", 1) // 1 second

      expect(store.has("delivery-1")).toBe(true)

      vi.advanceTimersByTime(1_000)
      expect(store.has("delivery-1")).toBe(false)
    } finally {
      vi.useRealTimers()
    }
  })

  it("reschedules instead of stacking timers on repeated add", async () => {
    vi.useFakeTimers()
    try {
      const setTimeoutSpy = vi.spyOn(globalThis, "setTimeout")
      const clearTimeoutSpy = vi.spyOn(globalThis, "clearTimeout")
      setTimeoutSpy.mockClear()
      clearTimeoutSpy.mockClear()

      const store = new InMemoryDeduplicationStore()
      store.add("delivery-1", 60) // 60 seconds
      store.add("delivery-1", 120) // reschedule to 120 seconds

      expect(setTimeoutSpy).toHaveBeenCalledTimes(2)
      // The previous timer must be cleared, not stacked.
      expect(clearTimeoutSpy).toHaveBeenCalledTimes(1)
      expect(store.has("delivery-1")).toBe(true)

      // The old (60s) expiry must not remove the entry (stale generation).
      vi.advanceTimersByTime(60_000)
      expect(store.has("delivery-1")).toBe(true)

      // The current (120s) expiry removes it.
      vi.advanceTimersByTime(60_000)
      expect(store.has("delivery-1")).toBe(false)
    } finally {
      vi.useRealTimers()
    }
  })

  it("clear() removes every timer with zero pending handles", async () => {
    vi.useFakeTimers()
    try {
      const setTimeoutSpy = vi.spyOn(globalThis, "setTimeout")
      const clearTimeoutSpy = vi.spyOn(globalThis, "clearTimeout")
      setTimeoutSpy.mockClear()
      clearTimeoutSpy.mockClear()

      const store = new InMemoryDeduplicationStore()
      store.add("delivery-1")
      store.add("delivery-2")
      store.add("delivery-3")

      expect(setTimeoutSpy).toHaveBeenCalledTimes(3)
      expect(store.has("delivery-1")).toBe(true)
      expect(store.has("delivery-2")).toBe(true)
      expect(store.has("delivery-3")).toBe(true)

      store.clear()

      // Every created timer was cleared on teardown.
      expect(clearTimeoutSpy).toHaveBeenCalledTimes(3)
      expect(store.has("delivery-1")).toBe(false)
      expect(store.has("delivery-2")).toBe(false)
      expect(store.has("delivery-3")).toBe(false)

      // Zero pending handles: created count equals cleared count.
      expect(setTimeoutSpy).toHaveBeenCalledTimes(clearTimeoutSpy.mock.calls.length)
    } finally {
      vi.useRealTimers()
    }
  })
})
