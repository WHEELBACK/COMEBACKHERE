import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import request from "supertest"
import { createApp, JSON_BODY_LIMIT, READINESS_TIMEOUT_MS, withReadinessTimeout } from "../app.js"
import { connectMongo } from "../db/mongo.js"
import { pingIndexerRedis } from "../indexer.js"
import { buildSorobanClient } from "../lib/soroban.js"
import { startComplianceIndexer } from "../services/compliance-indexer.js"

vi.mock("../services/compliance-indexer.js", () => ({
  startComplianceIndexer: vi.fn(),
}))

vi.mock("../db/mongo.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../db/mongo.js")>()
  return { ...actual, connectMongo: vi.fn() }
})

vi.mock("../indexer.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../indexer.js")>()
  return { ...actual, pingIndexerRedis: vi.fn() }
})

vi.mock("../lib/soroban.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/soroban.js")>()
  return { ...actual, buildSorobanClient: vi.fn() }
})

const mongoMock = vi.mocked(connectMongo)
const redisPingMock = vi.mocked(pingIndexerRedis)
const sorobanMock = vi.mocked(buildSorobanClient)

function healthyDependencies(): void {
  mongoMock.mockResolvedValue({ command: vi.fn(async () => ({ ok: 1 })) } as never)
  redisPingMock.mockResolvedValue("PONG")
  sorobanMock.mockReturnValue({ getHealth: vi.fn(async () => ({ status: "healthy" })) } as never)
}

describe("createApp", () => {
  const originalRpcUrl = process.env.SOROBAN_RPC_URL
  const originalMetrics = process.env.METRICS_ENABLED

  beforeEach(() => {
    vi.clearAllMocks()
    healthyDependencies()
    process.env.SOROBAN_RPC_URL = "http://soroban-rpc.test"
    delete process.env.METRICS_ENABLED
  })

  afterEach(() => {
    for (const [key, value] of Object.entries({ SOROBAN_RPC_URL: originalRpcUrl, METRICS_ENABLED: originalMetrics })) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  })

  describe("basics", () => {
    it("starts the compliance indexer when the app is created", () => {
      createApp()

      expect(startComplianceIndexer).toHaveBeenCalledTimes(1)
    })

    it("serves the health check and hides x-powered-by", async () => {
      const app = createApp()

      const res = await request(app).get("/health")

      expect(res.status).toBe(200)
      expect(res.body).toEqual({ status: "ok" })
      expect(res.headers["x-powered-by"]).toBeUndefined()
    })
  })

  describe("security headers", () => {
    it("locks down API responses with a strict CSP and nosniff", async () => {
      const app = createApp()

      const res = await request(app).get("/health")

      expect(res.headers["content-security-policy"]).toContain("default-src 'none'")
      expect(res.headers["content-security-policy"]).toContain("frame-ancestors 'none'")
      expect(res.headers["content-security-policy"]).toContain("base-uri 'none'")
      expect(res.headers["x-content-type-options"]).toBe("nosniff")
    })

    it("relaxes the CSP just enough for Swagger UI", async () => {
      const app = createApp()

      const res = await request(app).get("/api-docs/")

      expect(res.status).toBe(200)
      const csp = res.headers["content-security-policy"]
      expect(csp).toContain("default-src 'self'")
      expect(csp).toContain("style-src 'self' 'unsafe-inline'")
      expect(csp).toContain("img-src 'self' data:")
    })
  })

  describe("OpenAPI docs", () => {
    it("exposes the raw OpenAPI JSON spec", async () => {
      const app = createApp()

      const res = await request(app).get("/api-docs/swagger.json")

      expect(res.status).toBe(200)
      expect(res.headers["content-type"]).toMatch(/application\/json/)
      expect(res.body).toEqual(expect.objectContaining({ openapi: expect.any(String) }))
    })
  })

  describe("correlation ids", () => {
    it("echoes a safe client-supplied X-Request-Id", async () => {
      const app = createApp()

      const res = await request(app).get("/health").set("X-Request-Id", "req-abc_123")

      expect(res.headers["x-request-id"]).toBe("req-abc_123")
    })

    it("generates a UUID when the header is missing", async () => {
      const app = createApp()

      const res = await request(app).get("/health")

      expect(res.headers["x-request-id"]).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/)
    })

    it("replaces an unsafe header value", async () => {
      const app = createApp()

      const res = await request(app).get("/health").set("X-Request-Id", "bad id with spaces")

      expect(res.headers["x-request-id"]).not.toBe("bad id with spaces")
      expect(res.headers["x-request-id"]).toMatch(/^[0-9a-f-]{36}$/)
    })
  })

  describe("errors", () => {
    it("returns the standard 404 envelope for unknown routes", async () => {
      const app = createApp()

      const res = await request(app).get("/does-not-exist").set("X-Request-Id", "req-404")

      expect(res.status).toBe(404)
      expect(res.body).toEqual({
        error: {
          code: "NOT_FOUND",
          message: "Route GET /does-not-exist not found",
          details: null,
          correlationId: "req-404",
        },
      })
    })

    it("returns a 400 INVALID_JSON envelope for malformed JSON", async () => {
      const app = createApp()

      const res = await request(app)
        .post("/invoices")
        .set("Content-Type", "application/json")
        .set("X-Request-Id", "req-json")
        .send('{"broken":')

      expect(res.status).toBe(400)
      expect(res.body.error).toEqual(
        expect.objectContaining({ code: "INVALID_JSON", correlationId: "req-json" }),
      )
    })

    it("returns a 413 PAYLOAD_TOO_LARGE envelope above the JSON body limit", async () => {
      const app = createApp()

      const res = await request(app)
        .post("/invoices")
        .set("Content-Type", "application/json")
        .send(JSON.stringify({ data: "x".repeat(200 * 1024) }))

      expect(JSON_BODY_LIMIT).toBe("100kb")
      expect(res.status).toBe(413)
      expect(res.body.error).toEqual(
        expect.objectContaining({
          code: "PAYLOAD_TOO_LARGE",
          message: "Request body exceeds the maximum allowed size",
          details: { limitBytes: 100 * 1024 },
        }),
      )
    })
  })

  describe("CORS", () => {
    const ALLOWED = "https://app.example.com"
    const BLOCKED = "https://evil.example.com"

    it("echoes an allowlisted origin", async () => {
      const app = createApp({ corsOrigins: [ALLOWED] })

      const res = await request(app).get("/health").set("Origin", ALLOWED)

      expect(res.status).toBe(200)
      expect(res.headers["access-control-allow-origin"]).toBe(ALLOWED)
    })

    it("rejects an unknown origin before the route runs", async () => {
      const app = createApp({ corsOrigins: [ALLOWED] })

      const res = await request(app).get("/health").set("Origin", BLOCKED)

      expect(res.status).toBe(403)
      expect(res.headers["access-control-allow-origin"]).toBeUndefined()
      expect(res.body.error.code).toBe("CORS_ORIGIN_NOT_ALLOWED")
    })
  })

  describe("metrics", () => {
    it("serves Prometheus metrics by default", async () => {
      const app = createApp()

      const res = await request(app).get("/metrics")

      expect(res.status).toBe(200)
      expect(res.headers["content-type"]).toMatch(/text\/plain/)
      expect(res.text).toContain("http_request_duration_seconds")
    })

    it("omits the metrics route when METRICS_ENABLED=false", async () => {
      process.env.METRICS_ENABLED = "false"
      const app = createApp()

      const res = await request(app).get("/metrics")

      expect(res.status).toBe(404)
      expect(res.body.error.code).toBe("NOT_FOUND")
    })
  })

  describe("readiness", () => {
    async function readiness() {
      const app = createApp()
      const res = await request(app).get("/health/ready")
      return res
    }

    it("returns 200 when Mongo, Redis and Soroban RPC are healthy", async () => {
      const res = await readiness()

      expect(res.status).toBe(200)
      expect(res.body).toEqual({
        status: "ok",
        dependencies: { mongo: "ok", redis: "ok", sorobanRpc: "ok" },
      })
    })

    it("returns 503 with the failing dependency when Mongo is unavailable", async () => {
      mongoMock.mockRejectedValueOnce(new Error("mongo down"))

      const res = await readiness()

      expect(res.status).toBe(503)
      expect(res.body).toEqual({
        status: "error",
        dependencies: { mongo: "unavailable", redis: "ok", sorobanRpc: "ok" },
      })
    })

    it("returns 503 when Redis does not answer PONG", async () => {
      redisPingMock.mockResolvedValueOnce("LOADING")

      const res = await readiness()

      expect(res.status).toBe(503)
      expect(res.body.dependencies.redis).toBe("unavailable")
    })

    it("returns 503 when the Soroban RPC URL is not configured", async () => {
      delete process.env.SOROBAN_RPC_URL

      const res = await readiness()

      expect(res.status).toBe(503)
      expect(res.body.dependencies.sorobanRpc).toBe("unavailable")
    })

    it("returns 503 when the Soroban client cannot report health", async () => {
      sorobanMock.mockReturnValueOnce({} as never)

      const res = await readiness()

      expect(res.status).toBe(503)
      expect(res.body.dependencies.sorobanRpc).toBe("unavailable")
    })

    it("returns 503 when getHealth rejects", async () => {
      sorobanMock.mockReturnValueOnce({ getHealth: vi.fn(async () => Promise.reject(new Error("rpc down"))) } as never)

      const res = await readiness()

      expect(res.status).toBe(503)
      expect(res.body.dependencies.sorobanRpc).toBe("unavailable")
    })
  })

  describe("withReadinessTimeout timer cleanup", () => {
    it("clears its timer when the probe resolves before the timeout", async () => {
      vi.useFakeTimers()
      try {
        const setTimeoutSpy = vi.spyOn(globalThis, "setTimeout")
        const clearTimeoutSpy = vi.spyOn(globalThis, "clearTimeout")
        setTimeoutSpy.mockClear()
        clearTimeoutSpy.mockClear()

        const result = await withReadinessTimeout(async () => true)

        expect(result).toBe(true)
        // One timer created, one cleared: zero pending handles.
        expect(setTimeoutSpy).toHaveBeenCalledTimes(1)
        expect(clearTimeoutSpy).toHaveBeenCalledTimes(1)
      } finally {
        vi.useRealTimers()
      }
    })

    it("clears its timer and resolves false when the probe hangs past the timeout", async () => {
      vi.useFakeTimers()
      try {
        const setTimeoutSpy = vi.spyOn(globalThis, "setTimeout")
        const clearTimeoutSpy = vi.spyOn(globalThis, "clearTimeout")
        setTimeoutSpy.mockClear()
        clearTimeoutSpy.mockClear()

        const promise = withReadinessTimeout(() => new Promise(() => {}))
        vi.advanceTimersByTime(READINESS_TIMEOUT_MS)
        const result = await promise

        expect(result).toBe(false)
        // One timer created, one cleared: zero pending handles.
        expect(setTimeoutSpy).toHaveBeenCalledTimes(1)
        expect(clearTimeoutSpy).toHaveBeenCalledTimes(1)
      } finally {
        vi.useRealTimers()
      }
    })
  })
})
