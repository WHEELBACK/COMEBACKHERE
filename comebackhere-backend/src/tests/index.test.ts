import { afterEach, describe, expect, it, vi } from "vitest"

vi.mock("../app.js", () => ({ createApp: vi.fn() }))
vi.mock("../services/treasury-indexer.js", () => ({
  startTreasuryIndexer: vi.fn(),
  stopTreasuryIndexer: vi.fn(),
}))
vi.mock("../indexer.js", () => ({ stopIndexer: vi.fn() }))
vi.mock("../services/compliance-indexer.js", () => ({ stopComplianceIndexer: vi.fn() }))
vi.mock("../db/mongo.js", () => ({
  closeMongo: vi.fn(),
  connectMongo: vi.fn(),
  ensureIndexes: vi.fn(),
}))
vi.mock("../services/webhook-delivery.js", () => ({
  webhookDeliveryQueue: { resumePending: vi.fn() },
}))
vi.mock("../shutdown.js", () => ({
  createShutdownHandler: vi.fn(),
  resolveWebhookDrainTimeout: vi.fn(),
}))
vi.mock("../lib/env.js", () => ({ validateEnv: vi.fn() }))
vi.mock("../lib/logger.js", () => ({
  logger: { fatal: vi.fn(), error: vi.fn(), info: vi.fn() },
}))

const ENV_KEYS = ["PORT", "SHUTDOWN_TIMEOUT_MS", "WEBHOOK_DRAIN_TIMEOUT_MS"] as const
const originalEnv = Object.fromEntries(ENV_KEYS.map((key) => [key, process.env[key]]))

interface LoadOptions {
  env?: Partial<Record<(typeof ENV_KEYS)[number], string>>
  validateError?: unknown
  connectError?: Error
  resumeError?: Error
}

/**
 * Loads index.ts in a fresh module registry with every dependency mocked.
 * Returns the mock instances that the entrypoint actually saw, plus the
 * captured process signal handlers.
 */
async function loadIndex(options: LoadOptions = {}) {
  vi.resetModules()
  vi.clearAllMocks()

  for (const key of ENV_KEYS) delete process.env[key]
  Object.assign(process.env, options.env ?? {})

  const signalHandlers = new Map<string, () => void>()
  const onSpy = vi.spyOn(process, "on").mockImplementation(((
    event: string,
    handler: () => void,
  ) => {
    signalHandlers.set(event, handler)
    return process
  }) as never)
  const exitError = new Error("process.exit called")
  const exitSpy = vi
    .spyOn(process, "exit")
    .mockImplementation((() => {
      throw exitError
    }) as never)

  const env = await import("../lib/env.js")
  const loggerModule = await import("../lib/logger.js")
  const appModule = await import("../app.js")
  const treasury = await import("../services/treasury-indexer.js")
  const indexer = await import("../indexer.js")
  const compliance = await import("../services/compliance-indexer.js")
  const mongo = await import("../db/mongo.js")
  const webhook = await import("../services/webhook-delivery.js")
  const shutdown = await import("../shutdown.js")

  const database = { name: "fake-db" }
  const server = { listening: true }
  const shutdownFn = vi.fn(async () => undefined)
  const app = { listen: vi.fn((_port: number, callback?: () => void) => {
    callback?.()
    return server
  }) }

  vi.mocked(appModule.createApp).mockReturnValue(app as never)
  vi.mocked(treasury.startTreasuryIndexer).mockReturnValue(undefined)
  vi.mocked(mongo.connectMongo).mockImplementation(async () => {
    if (options.connectError) throw options.connectError
    return database as never
  })
  vi.mocked(mongo.ensureIndexes).mockResolvedValue(undefined)
  vi.mocked(webhook.webhookDeliveryQueue.resumePending).mockImplementation(async () => {
    if (options.resumeError) throw options.resumeError
  })
  vi.mocked(shutdown.resolveWebhookDrainTimeout).mockImplementation((drain, total) => Math.min(drain, total))
  vi.mocked(shutdown.createShutdownHandler).mockReturnValue(shutdownFn)

  if (options.validateError !== undefined) {
    vi.mocked(env.validateEnv).mockImplementation(() => {
      throw options.validateError
    })
  } else {
    vi.mocked(env.validateEnv).mockReturnValue(undefined)
  }

  let importError: unknown
  try {
    await import("../index.js")
  } catch (error) {
    importError = error
  }
  // Let the connectMongo().then(...) and resumePending().catch(...) chains settle.
  await new Promise((resolve) => setTimeout(resolve, 0))

  return {
    importError,
    exitError,
    exitSpy,
    onSpy,
    signalHandlers,
    database,
    server,
    shutdownFn,
    app,
    createApp: vi.mocked(appModule.createApp),
    startTreasuryIndexer: vi.mocked(treasury.startTreasuryIndexer),
    stopTreasuryIndexer: vi.mocked(treasury.stopTreasuryIndexer),
    stopIndexer: vi.mocked(indexer.stopIndexer),
    stopComplianceIndexer: vi.mocked(compliance.stopComplianceIndexer),
    closeMongo: vi.mocked(mongo.closeMongo),
    connectMongo: vi.mocked(mongo.connectMongo),
    ensureIndexes: vi.mocked(mongo.ensureIndexes),
    resumePending: vi.mocked(webhook.webhookDeliveryQueue.resumePending),
    createShutdownHandler: vi.mocked(shutdown.createShutdownHandler),
    resolveWebhookDrainTimeout: vi.mocked(shutdown.resolveWebhookDrainTimeout),
    validateEnv: vi.mocked(env.validateEnv),
    logger: vi.mocked(loggerModule.logger),
  }
}

describe("index.ts entrypoint", () => {
  afterEach(() => {
    vi.restoreAllMocks()
    for (const key of ENV_KEYS) {
      const value = originalEnv[key]
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
  })

  it("validates the environment, boots the app and wires graceful shutdown", async () => {
    const loaded = await loadIndex()

    expect(loaded.importError).toBeUndefined()
    expect(loaded.validateEnv).toHaveBeenCalledWith(process.env)
    expect(loaded.createApp).toHaveBeenCalledTimes(1)
    expect(loaded.startTreasuryIndexer).toHaveBeenCalledTimes(1)
    expect(loaded.connectMongo).toHaveBeenCalledTimes(1)
    expect(loaded.ensureIndexes).toHaveBeenCalledWith(loaded.database)
    expect(loaded.resumePending).toHaveBeenCalledTimes(1)
    expect(loaded.app.listen).toHaveBeenCalledWith(3000, expect.any(Function))
    expect(loaded.logger.info).toHaveBeenCalledWith({ port: 3000 }, "Backend listening")

    expect(loaded.resolveWebhookDrainTimeout).toHaveBeenCalledWith(5000, 10000)
    const shutdownConfig = loaded.createShutdownHandler.mock.calls[0][0]
    expect(shutdownConfig).toEqual(
      expect.objectContaining({
        server: loaded.server,
        webhookQueue: expect.objectContaining({ resumePending: expect.any(Function) }),
        closeMongo: loaded.closeMongo,
        shutdownTimeoutMs: 10000,
        webhookDrainTimeoutMs: 5000,
      }),
    )

    shutdownConfig.stopIndexers()
    expect(loaded.stopTreasuryIndexer).toHaveBeenCalledTimes(1)
    expect(loaded.stopIndexer).toHaveBeenCalledTimes(1)
    expect(loaded.stopComplianceIndexer).toHaveBeenCalledTimes(1)
  })

  it("registers SIGTERM and SIGINT handlers that run the shutdown function", async () => {
    const loaded = await loadIndex()

    expect([...loaded.signalHandlers.keys()]).toEqual(["SIGTERM", "SIGINT"])

    loaded.signalHandlers.get("SIGTERM")!()
    loaded.signalHandlers.get("SIGINT")!()

    expect(loaded.shutdownFn).toHaveBeenNthCalledWith(1, "SIGTERM")
    expect(loaded.shutdownFn).toHaveBeenNthCalledWith(2, "SIGINT")
  })

  it("honours PORT and shutdown timeout overrides", async () => {
    const loaded = await loadIndex({
      env: { PORT: "4321", SHUTDOWN_TIMEOUT_MS: "20000", WEBHOOK_DRAIN_TIMEOUT_MS: "9000" },
    })

    expect(loaded.app.listen).toHaveBeenCalledWith(4321, expect.any(Function))
    expect(loaded.resolveWebhookDrainTimeout).toHaveBeenCalledWith(9000, 20000)
    expect(loaded.createShutdownHandler).toHaveBeenCalledWith(
      expect.objectContaining({ shutdownTimeoutMs: 20000, webhookDrainTimeoutMs: 9000 }),
    )
  })

  it("logs a fatal error and exits when environment validation fails", async () => {
    const loaded = await loadIndex({ validateError: new Error("bad env") })

    expect(loaded.importError).toBe(loaded.exitError)
    expect(loaded.logger.fatal).toHaveBeenCalledWith(
      { errorName: "Error" },
      "Environment validation failed",
    )
    expect(loaded.exitSpy).toHaveBeenCalledWith(1)
    expect(loaded.createApp).not.toHaveBeenCalled()
    expect(loaded.app.listen).not.toHaveBeenCalled()
  })

  it("reports an unknown error name when validation throws a non-Error", async () => {
    const loaded = await loadIndex({ validateError: "not-an-error" })

    expect(loaded.logger.fatal).toHaveBeenCalledWith(
      { errorName: "UnknownError" },
      "Environment validation failed",
    )
    expect(loaded.exitSpy).toHaveBeenCalledWith(1)
  })

  it("logs Mongo startup failures without stopping the server", async () => {
    const loaded = await loadIndex({ connectError: new Error("mongo down") })

    expect(loaded.logger.error).toHaveBeenCalledWith(
      { errorName: "Error" },
      "MongoDB startup/index initialization failed",
    )
    expect(loaded.ensureIndexes).not.toHaveBeenCalled()
    expect(loaded.app.listen).toHaveBeenCalled()
  })

  it("logs failures to resume persisted webhook deliveries", async () => {
    const loaded = await loadIndex({ resumeError: new Error("resume failed") })

    expect(loaded.logger.error).toHaveBeenCalledWith(
      { errorName: "Error" },
      "Could not resume persisted webhook deliveries",
    )
    expect(loaded.app.listen).toHaveBeenCalled()
  })
})
