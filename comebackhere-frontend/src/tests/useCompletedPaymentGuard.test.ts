import { describe, it, expect, beforeEach, vi } from "vitest";
import {
  parseCompletedPayments,
  readCompletedPayments,
} from "../hooks/useCompletedPaymentGuard";

const KEY = "cbh:completedPayments";

describe("useCompletedPaymentGuard storage validation (#1312)", () => {
  beforeEach(() => {
    sessionStorage.clear();
    vi.restoreAllMocks();
  });

  it("parses valid completed payment arrays", () => {
    expect(parseCompletedPayments('["inv-1", 42]')).toEqual(["inv-1", "42"]);
    sessionStorage.setItem(KEY, '["inv-1", 42]');
    expect(readCompletedPayments()).toEqual(["inv-1", "42"]);
  });

  it("evicts corrupted JSON without throwing", () => {
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    sessionStorage.setItem(KEY, "{not-valid-json");

    expect(readCompletedPayments()).toEqual([]);
    expect(sessionStorage.getItem(KEY)).toBeNull();
    expect(warnSpy).toHaveBeenCalled();
  });

  it("rejects non-array payloads and filters invalid element types", () => {
    sessionStorage.setItem(KEY, '{"unexpected":true}');
    expect(readCompletedPayments()).toEqual([]);
    expect(sessionStorage.getItem(KEY)).toBeNull();

    sessionStorage.setItem(KEY, '["inv-1", {"bad":1}, null, "", 99]');
    expect(readCompletedPayments()).toEqual(["inv-1", "99"]);
  });
});
