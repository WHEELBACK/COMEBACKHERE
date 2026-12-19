import { describe, expect, it, vi } from 'vitest';
import type { NextFunction, Request, Response } from 'express';
import type { Pool } from 'pg';
import {
  errorHandler,
  getPoolHealthMetrics,
  isPoolExhaustionError,
} from './errorHandler';

function createMockResponse(headersSent = false) {
  const json = vi.fn();
  const status = vi.fn(() => ({ json }));
  return {
    res: { headersSent, status, json } as unknown as Response,
    status,
    json,
  };
}

describe('backend/src/middleware/errorHandler', () => {
  it('detects PostgreSQL pool exhaustion by code and message', () => {
    expect(isPoolExhaustionError({ code: '53300' })).toBe(true);
    expect(isPoolExhaustionError({ code: 'ETIMEDOUT' })).toBe(true);
    expect(isPoolExhaustionError(new Error('Remaining connection slots are reserved'))).toBe(true);
    expect(isPoolExhaustionError(new Error('unrelated validation failure'))).toBe(false);
    expect(isPoolExhaustionError(null)).toBe(false);
  });

  it('snapshots pool health metrics', () => {
    const fakePool = { totalCount: 10, idleCount: 6, waitingCount: 1 } as unknown as Pool;
    expect(getPoolHealthMetrics(fakePool)).toEqual({
      totalCount: 10,
      idleCount: 6,
      waitingCount: 1,
    });
  });

  it('returns 503 for pool exhaustion and 500 for generic errors', () => {
    const req = {} as Request;
    const next = vi.fn() as unknown as NextFunction;

    const r503 = createMockResponse();
    errorHandler({ code: '53300', message: 'too many clients' }, req, r503.res, next);
    expect(r503.status).toHaveBeenCalledWith(503);
    expect(r503.json).toHaveBeenCalledWith(
      expect.objectContaining({ code: 'DB_POOL_EXHAUSTED' }),
    );

    const r500 = createMockResponse();
    errorHandler(new Error('boom'), req, r500.res, next);
    expect(r500.status).toHaveBeenCalledWith(500);
    expect(r500.json).toHaveBeenCalledWith(
      expect.objectContaining({ error: 'Internal Server Error', message: 'boom' }),
    );
  });

  it('does not write a response when headers were already sent', () => {
    const req = {} as Request;
    const next = vi.fn() as unknown as NextFunction;
    const sent = createMockResponse(true);

    errorHandler(new Error('late error'), req, sent.res, next);
    expect(sent.status).not.toHaveBeenCalled();
  });
});
