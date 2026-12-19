import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PoolClient } from 'pg';
import {
  PoolExhaustedError,
  getClient,
  getPoolMetrics,
  pool,
  query,
  withTransaction,
} from './index';

describe('backend/src/db/index', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('translates pool timeout errors into PoolExhaustedError and increments timeout metrics', async () => {
    const before = getPoolMetrics();
    vi.spyOn(pool, 'connect').mockRejectedValueOnce(
      Object.assign(new Error('timeout exceeded when trying to connect'), { code: 'ETIMEDOUT' }),
    );

    await expect(getClient()).rejects.toBeInstanceOf(PoolExhaustedError);

    const after = getPoolMetrics();
    expect(after.acquireTimeouts).toBe(before.acquireTimeouts + 1);
    expect(after.acquireFailures).toBe(before.acquireFailures + 1);
  });

  it('executes query and releases client cleanly', async () => {
    const release = vi.fn();
    const mockClient = {
      query: vi.fn().mockResolvedValueOnce({ rows: [{ ok: true }], rowCount: 1 }),
      release,
    } as unknown as PoolClient;
    vi.spyOn(pool, 'connect').mockResolvedValueOnce(mockClient);

    const result = await query<{ ok: boolean }>('SELECT true AS ok');
    expect(result).toEqual({ rows: [{ ok: true }], rowCount: 1 });
    expect(release).toHaveBeenCalledTimes(1);
  });

  it('commits on success and rolls back on failure in withTransaction', async () => {
    const queries: string[] = [];
    const release = vi.fn();
    const mockClient = {
      query: vi.fn(async (sql: string) => {
        queries.push(sql);
        return { rows: [], rowCount: 0 };
      }),
      release,
    } as unknown as PoolClient;

    vi.spyOn(pool, 'connect').mockResolvedValueOnce(mockClient);
    const value = await withTransaction(async () => 'done');
    expect(value).toBe('done');
    expect(queries).toEqual(['BEGIN', 'COMMIT']);
    expect(release).toHaveBeenCalledTimes(1);

    const rollbackQueries: string[] = [];
    const release2 = vi.fn();
    const failingClient = {
      query: vi.fn(async (sql: string) => {
        rollbackQueries.push(sql);
        return { rows: [], rowCount: 0 };
      }),
      release: release2,
    } as unknown as PoolClient;

    vi.spyOn(pool, 'connect').mockResolvedValueOnce(failingClient);
    await expect(
      withTransaction(async () => {
        throw new Error('boom');
      }),
    ).rejects.toThrow('boom');
    expect(rollbackQueries).toEqual(['BEGIN', 'ROLLBACK']);
    expect(release2).toHaveBeenCalledTimes(1);
  });
});
