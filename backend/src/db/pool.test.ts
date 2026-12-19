import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PoolClient } from 'pg';
import {
  PoolExhaustedError,
  getClient,
  getPoolMetrics,
  isPoolExhaustedError,
  pool,
  query,
} from './pool';

describe('backend/src/db/pool', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('constructs PoolExhaustedError with 503 status and POOL_EXHAUSTED code', () => {
    const err = new PoolExhaustedError('pool busy');
    expect(err.name).toBe('PoolExhaustedError');
    expect(err.code).toBe('POOL_EXHAUSTED');
    expect(err.statusCode).toBe(503);
    expect(isPoolExhaustedError(err)).toBe(true);
    expect(isPoolExhaustedError(new Error('other'))).toBe(false);
  });

  it('translates pool.connect failures into PoolExhaustedError and records metrics', async () => {
    const before = getPoolMetrics();
    vi.spyOn(pool, 'connect').mockRejectedValueOnce(new Error('connection timed out'));

    await expect(getClient()).rejects.toBeInstanceOf(PoolExhaustedError);

    const after = getPoolMetrics();
    expect(after.acquireFailures).toBe(before.acquireFailures + 1);
    expect(after.acquireTimeouts).toBe(before.acquireTimeouts + 1);
    expect(after.lastAcquireFailureAt).not.toBeNull();
  });

  it('releases pooled client after query succeeds or throws', async () => {
    const release = vi.fn();
    const mockClient = {
      query: vi.fn().mockResolvedValueOnce({ rows: [{ id: 1 }], rowCount: 1 }),
      release,
    } as unknown as PoolClient;

    vi.spyOn(pool, 'connect').mockResolvedValueOnce(mockClient);

    const res = await query<{ id: number }>('SELECT 1 AS id');
    expect(res.rows).toEqual([{ id: 1 }]);
    expect(release).toHaveBeenCalledTimes(1);

    const releaseOnErr = vi.fn();
    const failingClient = {
      query: vi.fn().mockRejectedValueOnce(new Error('syntax error')),
      release: releaseOnErr,
    } as unknown as PoolClient;
    vi.spyOn(pool, 'connect').mockResolvedValueOnce(failingClient);

    await expect(query('BAD SQL')).rejects.toThrow('syntax error');
    expect(releaseOnErr).toHaveBeenCalledTimes(1);
  });
});
