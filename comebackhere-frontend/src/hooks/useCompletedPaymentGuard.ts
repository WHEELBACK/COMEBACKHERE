import { useCallback } from "react"

const KEY = "cbh:completedPayments"

function getSafeSessionStorage(): Storage | null {
  if (typeof window === "undefined") {
    return null
  }
  try {
    return window.sessionStorage ?? null
  } catch {
    return null
  }
}

export function parseCompletedPayments(raw: string | null): string[] {
  if (raw == null || raw.trim() === "") {
    return []
  }

  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch (err) {
    console.warn("[useCompletedPaymentGuard] Evicting corrupted sessionStorage payload.", err)
    throw err
  }

  if (!Array.isArray(parsed)) {
    throw new Error("Expected completed payments payload to be an array")
  }

  return parsed.filter(
    (entry): entry is string | number =>
      (typeof entry === "string" && entry.trim().length > 0) ||
      (typeof entry === "number" && Number.isFinite(entry))
  ).map(String)
}

export function readCompletedPayments(): string[] {
  const storage = getSafeSessionStorage()
  if (!storage) {
    return []
  }

  try {
    const raw = storage.getItem(KEY)
    const ids = parseCompletedPayments(raw)
    if (raw !== null && ids.length !== (JSON.parse(raw) as unknown[]).length) {
      storage.setItem(KEY, JSON.stringify(ids))
    }
    return ids
  } catch {
    try {
      storage.removeItem(KEY)
    } catch {
      // ignore storage cleanup errors
    }
    return []
  }
}

/**
 * Remembers invoices paid in this browser session so that back/forward
 * navigation (including bfcache restores) cannot submit the payment again.
 */
export function useCompletedPaymentGuard() {
  const isCompleted = useCallback(
    (id: string | number) => readCompletedPayments().includes(String(id)),
    []
  )
  const markCompleted = useCallback((id: string | number) => {
    const storage = getSafeSessionStorage()
    if (!storage) {
      return
    }
    try {
      const normalized = String(id)
      const current = readCompletedPayments()
      if (!current.includes(normalized)) {
        storage.setItem(KEY, JSON.stringify([...current, normalized]))
      }
    } catch {
      // storage unavailable; the on-chain status check remains the backstop
    }
  }, [])
  return { isCompleted, markCompleted }
}
