import { afterEach, beforeEach, describe, expect, it, vi } from "vitest"
import { MongoClient, MongoServerSelectionError } from "mongodb"
import {
  AUTH_QUERY_MAX_TIME_MS,
  DEFAULT_PAGE_SIZE,
  MAX_AUTH_QUERY_RESULTS,
  MAX_PAGE_SIZE,
  _resetMongoSingleton,
  authQueryOptions,
  clampAuthQueryLimit,
  closeMongo,
  connectMongo,
  ensureIndexes,
  flushApiKeyLastUsed,
  getComplianceAuditCollection,
  getCursorsCollection,
  getIndexerGapsCollection,
  getInvoiceEventsCollection,
  getInvoicesCollection,
  getMerchantApiKeysCollection,
  getSettlementsCollection,
} from "../db/mongo.js"
import { logger } from "../lib/logger.js"

vi.mock("../lib/logger.js", () => ({
  logger: { info: vi.fn(), warn: vi.fn(), error: vi.fn(), debug: vi.fn(), child: vi.fn() },
}))

vi.mock("mongodb", async (importOriginal) => {
  const actual = await importOriginal<typeof import("mongodb")>()
  return { ...actual, MongoClient: vi.fn() }
})

const MongoClientMock = vi.mocked(MongoClient)

function fakeDb(overrides: Record<string, unknown> = {}) {
  const collections = new Map<string, { createIndex: ReturnType<typeof vi.fn>; bulkWrite: ReturnType<typeof vi.fn> }>()
  const db = {
    collection: vi.fn((name: string) => {
      if (!collections.has(name)) {
        collections.set(name, { createIndex: vi.fn(async () => `${name}_index`), bulkWrite: vi.fn(async () => ({ modifiedCount: 0 })) })
      }
      return collections.get(name)
    }),
    command: vi.fn(async () => ({ ok: 1 })),
    ...overrides,
  }
  return { db: db as never, collections }
}

function fakeClient(db: unknown) {
  const handlers = new Map<string, (arg: unknown) => void>()
  const client = {
    connect: vi.fn(async () => undefined),
    db: vi.fn(() => db),
    close: vi.fn(async () => undefined),
    on: vi.fn((event: string, handler: (arg: unknown) => void) => {
      handlers.set(event, handler)
      return client
    }),
    handlers,
  }
  return client
}

describe("mongo pagination/auth query helpers", () => {
  it("exports stable limits", () => {
    expect(DEFAULT_PAGE_SIZE).toBe(20)
    expect(MAX_PAGE_SIZE).toBe(100)
    expect(MAX_AUTH_QUERY_RESULTS).toBe(500)
    expect(AUTH_QUERY_MAX_TIME_MS).toBe(5_000)
  })

  it.each([
    [undefined, DEFAULT_PAGE_SIZE],
    [Number.NaN, DEFAULT_PAGE_SIZE],
    [Number.POSITIVE_INFINITY, DEFAULT_PAGE_SIZE],
    [-10, 1],
    [0, 1],
    [1.9, 1],
    [20, 20],
    [499.9, 499],
    [500, 500],
    [10_000, MAX_AUTH_QUERY_RESULTS],
  ])("clamps %s to %s", (input, expected) => {
    expect(clampAuthQueryLimit(input)).toBe(expected)
  })

  it("builds auth query options from the clamp", () => {
    expect(authQueryOptions()).toEqual({ maxTimeMS: AUTH_QUERY_MAX_TIME_MS, limit: DEFAULT_PAGE_SIZE })
    expect(authQueryOptions(1_000)).toEqual({ maxTimeMS: AUTH_QUERY_MAX_TIME_MS, limit: MAX_AUTH_QUERY_RESULTS })
  })
})

describe("collection getters", () => {
  it("select the expected collection names", () => {
    const { db } = fakeDb()

    getInvoicesCollection(db)
    getSettlementsCollection(db)
    getCursorsCollection(db)
    getInvoiceEventsCollection(db)
    getIndexerGapsCollection(db)
    getComplianceAuditCollection(db)
    getMerchantApiKeysCollection(db)

    const names = vi.mocked((db as never as { collection: ReturnType<typeof vi.fn> }).collection).mock.calls.map(([name]) => name)
    expect(names).toEqual([
      "invoices",
      "settlements",
      "indexer_cursors",
      "invoice_events",
      "indexer_gaps",
      "compliance_audit",
      "merchant_api_keys",
    ])
  })
})

describe("ensureIndexes", () => {
  it("creates every declared index once per database", async () => {
    const { db, collections } = fakeDb()

    await ensureIndexes(db)
    const created = Array.from(collections.values()).reduce((sum, collection) => sum + collection.createIndex.mock.calls.length, 0)

    expect(created).toBeGreaterThanOrEqual(30)
    expect(collections.get("settlements")!.createIndex).toHaveBeenCalledWith({ id: 1 }, { unique: true })
    expect(collections.get("invoices")!.createIndex).toHaveBeenCalledWith({ invoice_id: 1 }, { unique: true })
    expect(collections.get("invoices")!.createIndex).toHaveBeenCalledWith({ status: 1 }, {})
    expect(collections.get("merchant_api_keys")!.createIndex).toHaveBeenCalledWith({ key_hash: 1, revoked_at: 1 }, {})
    expect(logger.info).toHaveBeenCalled()
  })

  it("caches the creation promise for the same Db", async () => {
    const { db, collections } = fakeDb()

    const first = ensureIndexes(db)
    const second = ensureIndexes(db)

    expect(second).toBe(first)
    await first
    const callsAfterFirst = Array.from(collections.values()).reduce((sum, collection) => sum + collection.createIndex.mock.calls.length, 0)
    await ensureIndexes(db)
    const callsAfterSecond = Array.from(collections.values()).reduce((sum, collection) => sum + collection.createIndex.mock.calls.length, 0)
    expect(callsAfterSecond).toBe(callsAfterFirst)
  })

  it("retries after a failure instead of caching a rejection", async () => {
    const { db, collections } = fakeDb()
    collections.set("settlements", {
      createIndex: vi.fn().mockRejectedValueOnce(new Error("index boom")).mockResolvedValue("ok"),
      bulkWrite: vi.fn(),
    })

    await expect(ensureIndexes(db)).rejects.toThrow("index boom")
    const callsAfterFailure = collections.get("settlements")!.createIndex.mock.calls.length
    await expect(ensureIndexes(db)).resolves.toBeUndefined()
    expect(collections.get("settlements")!.createIndex.mock.calls.length).toBeGreaterThan(callsAfterFailure)
  })
})

describe("flushApiKeyLastUsed", () => {
  it("returns 0 without touching the database for an empty list", async () => {
    const { db, collections } = fakeDb()

    await expect(flushApiKeyLastUsed(db, [])).resolves.toBe(0)
    expect(db.collection).not.toHaveBeenCalled()
    expect(collections.size).toBe(0)
  })

  it("dedupes ids, caps the batch and returns the modified count", async () => {
    const { db, collections } = fakeDb()
    const usedAt = new Date("2026-01-01T00:00:00.000Z")
    collections.set("merchant_api_keys", {
      createIndex: vi.fn(),
      bulkWrite: vi.fn(async () => ({ modifiedCount: 2 })),
    })

    await expect(flushApiKeyLastUsed(db, ["a", "a", "b"], usedAt)).resolves.toBe(2)

    const bulkWrite = collections.get("merchant_api_keys")!.bulkWrite
    expect(bulkWrite).toHaveBeenCalledTimes(1)
    const [operations, options] = bulkWrite.mock.calls[0]
    expect(options).toEqual({ ordered: false })
    expect(operations).toEqual([
      { updateOne: { filter: { key_id: "a" }, update: { $set: { last_used_at: usedAt } } } },
      { updateOne: { filter: { key_id: "b" }, update: { $set: { last_used_at: usedAt } } } },
    ])
  })

  it("caps the number of operations at MAX_AUTH_QUERY_RESULTS", async () => {
    const { db, collections } = fakeDb()
    collections.set("merchant_api_keys", {
      createIndex: vi.fn(),
      bulkWrite: vi.fn(async () => ({ modifiedCount: MAX_AUTH_QUERY_RESULTS })),
    })
    const ids = Array.from({ length: MAX_AUTH_QUERY_RESULTS + 100 }, (_, i) => `key-${i}`)

    await flushApiKeyLastUsed(db, ids, new Date())

    expect(collections.get("merchant_api_keys")!.bulkWrite.mock.calls[0][0]).toHaveLength(MAX_AUTH_QUERY_RESULTS)
  })

  it("defaults usedAt to now and tolerates a missing modifiedCount", async () => {
    const { db, collections } = fakeDb()
    collections.set("merchant_api_keys", { createIndex: vi.fn(), bulkWrite: vi.fn(async () => ({})) })
    const before = Date.now()

    await expect(flushApiKeyLastUsed(db, ["a"])).resolves.toBe(0)

    const usedAt = collections.get("merchant_api_keys")!.bulkWrite.mock.calls[0][0][0].updateOne.update.$set.last_used_at as Date
    expect(usedAt.getTime()).toBeGreaterThanOrEqual(before)
    expect(usedAt.getTime()).toBeLessThanOrEqual(Date.now())
  })

  it("swallows write failures so auth never fails", async () => {
    const { db, collections } = fakeDb()
    collections.set("merchant_api_keys", { createIndex: vi.fn(), bulkWrite: vi.fn().mockRejectedValue(new Error("write boom")) })

    await expect(flushApiKeyLastUsed(db, ["a"])).resolves.toBe(0)
    expect(logger.warn).toHaveBeenCalled()
  })
})

describe("connectMongo / closeMongo", () => {
  const originalUri = process.env.MONGODB_URI
  const originalDb = process.env.MONGODB_DB
  let client: ReturnType<typeof fakeClient>
  let db: unknown

  beforeEach(() => {
    _resetMongoSingleton()
    vi.clearAllMocks()
    const fake = fakeDb()
    db = fake.db
    client = fakeClient(db)
    MongoClientMock.mockImplementation(function () {
      return client as never
    })
    process.env.MONGODB_URI = "mongodb://unit-test:27017"
    process.env.MONGODB_DB = "unit_test_db"
  })

  afterEach(() => {
    _resetMongoSingleton()
    for (const [key, value] of Object.entries({ MONGODB_URI: originalUri, MONGODB_DB: originalDb })) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  })

  it("connects with the configured URI/database and ensures indexes", async () => {
    const database = await connectMongo()

    expect(database).toBe(db)
    expect(MongoClientMock).toHaveBeenCalledTimes(1)
    expect(MongoClientMock.mock.calls[0][0]).toBe("mongodb://unit-test:27017")
    expect(MongoClientMock.mock.calls[0][1]).toEqual(
      expect.objectContaining({ maxPoolSize: 50, minPoolSize: 10, serverSelectionTimeoutMS: 5_000 }),
    )
    expect(client.connect).toHaveBeenCalledTimes(1)
    expect(client.db).toHaveBeenCalledWith("unit_test_db")
    expect((db as never as { collection: ReturnType<typeof vi.fn> }).collection).toHaveBeenCalled()
  })

  it("falls back to the local defaults when env vars are unset", async () => {
    delete process.env.MONGODB_URI
    delete process.env.MONGODB_DB

    await connectMongo()

    expect(MongoClientMock.mock.calls[0][0]).toBe("mongodb://localhost:27017")
    expect(client.db).toHaveBeenCalledWith("comebackhere")
  })

  it("reuses the cached database and coalesces concurrent connects", async () => {
    const [first, second] = await Promise.all([connectMongo(), connectMongo()])

    expect(first).toBe(db)
    expect(second).toBe(db)
    expect(MongoClientMock).toHaveBeenCalledTimes(1)

    await connectMongo()
    expect(MongoClientMock).toHaveBeenCalledTimes(1)
  })

  it("wraps MongoServerSelectionError with the URI and a 503 status", async () => {
    const error = new MongoServerSelectionError("selection timed out", { error: new Error("no server") } as never)
    client.connect.mockRejectedValue(error)

    await expect(connectMongo()).rejects.toMatchObject({
      status: 503,
      message: expect.stringMatching(/MongoDB unreachable at mongodb:\/\/unit-test:27017/),
    })
    expect(logger.error).toHaveBeenCalled()
  })

  it("wraps other connection errors and allows a retry", async () => {
    client.connect.mockRejectedValueOnce(new Error("boom"))

    await expect(connectMongo()).rejects.toThrow("Failed to connect to MongoDB: boom")

    await expect(connectMongo()).resolves.toBe(db)
    expect(MongoClientMock).toHaveBeenCalledTimes(2)
  })

  it("resets the singleton when the connection closes", async () => {
    await connectMongo()
    client.handlers.get("close")!({})

    await connectMongo()

    expect(MongoClientMock).toHaveBeenCalledTimes(2)
    expect(logger.warn).toHaveBeenCalledWith(
      "MongoDB connection closed; subsequent requests will reconnect",
    )
  })

  it("logs unexpected client errors", async () => {
    await connectMongo()
    client.handlers.get("error")!(Object.assign(new Error("socket"), { name: "MongoNetworkError" }))

    expect(logger.error).toHaveBeenCalledWith(
      { errorName: "MongoNetworkError" },
      "MongoDB client error",
    )
  })

  it("closes the client and reconnects afterwards", async () => {
    await connectMongo()

    await closeMongo()
    expect(client.close).toHaveBeenCalledTimes(1)

    await closeMongo()
    expect(client.close).toHaveBeenCalledTimes(1)

    await connectMongo()
    expect(MongoClientMock).toHaveBeenCalledTimes(2)
  })
})
