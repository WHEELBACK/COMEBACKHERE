import { describe, it, expect, vi, afterEach } from "vitest";
import { fetchEvents, RequestTimeoutError } from "../components/InvoiceTimeline";

describe("InvoiceTimeline fetchEvents timeout and cancellation", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("aborts a hanging request after timeoutMs and clears its timer", async () => {
    vi.useFakeTimers();
    const clearTimeoutSpy = vi.spyOn(globalThis, "clearTimeout");

    vi.spyOn(globalThis, "fetch").mockImplementation(
      (_input, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => {
            reject(init.signal?.reason ?? new DOMException("Aborted", "AbortError"));
          });
        })
    );

    const promise = fetchEvents("inv-1", "http://localhost:3000", { timeoutMs: 250 });
    const assertion = expect(promise).rejects.toBeInstanceOf(RequestTimeoutError);

    await vi.advanceTimersByTimeAsync(250);
    await assertion;
    expect(clearTimeoutSpy).toHaveBeenCalled();
  });

  it("cancels an in-flight request when caller AbortSignal aborts", async () => {
    const caller = new AbortController();
    const clearTimeoutSpy = vi.spyOn(globalThis, "clearTimeout");

    vi.spyOn(globalThis, "fetch").mockImplementation(
      (_input, init) =>
        new Promise((_resolve, reject) => {
          init?.signal?.addEventListener("abort", () => {
            reject(new DOMException("Aborted", "AbortError"));
          });
        })
    );

    const promise = fetchEvents("inv-2", "http://localhost:3000", {
      timeoutMs: 10_000,
      signal: caller.signal,
    });
    caller.abort();

    await expect(promise).rejects.toThrow();
    expect(clearTimeoutSpy).toHaveBeenCalled();
  });

  it("distinguishes HTTP 4xx/5xx responses from timeouts", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(null, { status: 503, statusText: "Service Unavailable" })
    );

    const promise = fetchEvents("inv-3", "http://localhost:3000", { timeoutMs: 5_000 });
    await expect(promise).rejects.toThrow("HTTP 503: Service Unavailable");
  });
});
