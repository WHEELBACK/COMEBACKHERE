import { describe, it, expect, vi } from 'vitest';

// `pg` is a type-only import at runtime, but register a mock so the suite
// never tries to resolve or connect to a real PostgreSQL driver.
vi.mock('pg', () => ({ Pool: class {} }));

import { MerchantTransactionRepository } from './merchant_transaction_repository';
import type { MerchantTransaction, MerchantTransactionQuery } from './merchant_transaction_repository';

type QueryFn = (sql: string, params: unknown[]) => Promise<{ rows: MerchantTransaction[] }>;

function createRepository(rows: MerchantTransaction[] = []) {
  const query = vi.fn<QueryFn>(async () => ({ rows }));
  const pool = { query };
  const repository = new MerchantTransactionRepository(pool as never);
  return { repository, query, pool };
}

function normalize(sql: string): string {
  return sql.replace(/\s+/g, ' ').trim();
}

const MERCHANT_ID = 'merchant-123';
const ROW: MerchantTransaction = {
  id: 'tx-1',
  merchant_id: MERCHANT_ID,
  amount: 150.5,
  currency: 'USD',
  status: 'paid',
  created_at: new Date('2026-01-02T03:04:05.000Z'),
};

describe('MerchantTransactionRepository.findByMerchantAndRange', () => {
  it('queries by merchant with default limit and offset', async () => {
    const { repository, query } = createRepository([ROW]);

    const rows = await repository.findByMerchantAndRange({ merchantId: MERCHANT_ID });

    expect(rows).toEqual([ROW]);
    expect(query).toHaveBeenCalledTimes(1);
    const [sql, params] = query.mock.calls[0];
    expect(normalize(sql)).toBe(
      'SELECT id, merchant_id, amount, currency, status, created_at ' +
        'FROM merchant_transactions ' +
        'WHERE merchant_id = $1 ' +
        'ORDER BY created_at DESC ' +
        'LIMIT $2 OFFSET $3',
    );
    expect(params).toEqual([MERCHANT_ID, 100, 0]);
  });

  it('adds a created_at >= predicate when `from` is provided', async () => {
    const { repository, query } = createRepository();
    const from = new Date('2026-01-01T00:00:00.000Z');

    await repository.findByMerchantAndRange({ merchantId: MERCHANT_ID, from, limit: 25, offset: 10 });

    const [sql, params] = query.mock.calls[0];
    expect(normalize(sql)).toContain(
      'WHERE merchant_id = $1 AND created_at >= $2 ORDER BY created_at DESC LIMIT $3 OFFSET $4',
    );
    expect(params).toEqual([MERCHANT_ID, from, 25, 10]);
    expect(params[1]).toBe(from);
  });

  it('adds a created_at <= predicate when `to` is provided', async () => {
    const { repository, query } = createRepository();
    const to = new Date('2026-02-01T00:00:00.000Z');

    await repository.findByMerchantAndRange({ merchantId: MERCHANT_ID, to, limit: 5, offset: 0 });

    const [sql, params] = query.mock.calls[0];
    expect(normalize(sql)).toContain(
      'WHERE merchant_id = $1 AND created_at <= $2 ORDER BY created_at DESC LIMIT $3 OFFSET $4',
    );
    expect(params).toEqual([MERCHANT_ID, to, 5, 0]);
  });

  it('adds both range predicates in parameter order when from and to are provided', async () => {
    const { repository, query } = createRepository();
    const from = new Date('2026-01-01T00:00:00.000Z');
    const to = new Date('2026-02-01T00:00:00.000Z');

    await repository.findByMerchantAndRange({
      merchantId: MERCHANT_ID,
      from,
      to,
      limit: 50,
      offset: 100,
    });

    const [sql, params] = query.mock.calls[0];
    expect(normalize(sql)).toBe(
      'SELECT id, merchant_id, amount, currency, status, created_at ' +
        'FROM merchant_transactions ' +
        'WHERE merchant_id = $1 AND created_at >= $2 AND created_at <= $3 ' +
        'ORDER BY created_at DESC ' +
        'LIMIT $4 OFFSET $5',
    );
    expect(params).toEqual([MERCHANT_ID, from, to, 50, 100]);
  });

  it('short-circuits an inverted date range without querying the pool', async () => {
    const { repository, query } = createRepository();

    const rows = await repository.findByMerchantAndRange({
      merchantId: MERCHANT_ID,
      from: new Date('2026-02-01T00:00:00.000Z'),
      to: new Date('2026-01-01T00:00:00.000Z'),
    });

    expect(rows).toEqual([]);
    expect(query).not.toHaveBeenCalled();
  });

  it('still queries when the range bounds are equal', async () => {
    const { repository, query } = createRepository();
    const at = new Date('2026-01-01T00:00:00.000Z');

    await repository.findByMerchantAndRange({ merchantId: MERCHANT_ID, from: at, to: at });

    expect(query).toHaveBeenCalledTimes(1);
  });

  it('returns an empty array when the query yields no rows', async () => {
    const { repository, query } = createRepository([]);

    await expect(repository.findByMerchantAndRange({ merchantId: MERCHANT_ID })).resolves.toEqual(
      [],
    );
    expect(query).toHaveBeenCalledTimes(1);
  });

  it('returns every row from the pool result unchanged', async () => {
    const rows = [ROW, { ...ROW, id: 'tx-2', amount: 0, status: 'pending' }];
    const { repository } = createRepository(rows);

    await expect(repository.findByMerchantAndRange({ merchantId: MERCHANT_ID })).resolves.toBe(
      rows,
    );
  });

  it('propagates pool query failures to the caller', async () => {
    const query = vi.fn<QueryFn>(async () => {
      throw new Error('connection refused');
    });
    const repository = new MerchantTransactionRepository({ query } as never);

    await expect(
      repository.findByMerchantAndRange({ merchantId: MERCHANT_ID }),
    ).rejects.toThrow('connection refused');
    expect(query).toHaveBeenCalledTimes(1);
  });

  it('forwards edge-case merchant ids and pagination values without rewriting them', async () => {
    const { repository, query } = createRepository();

    await repository.findByMerchantAndRange({ merchantId: '', limit: 0, offset: -1 });

    const [, params] = query.mock.calls[0];
    expect(params).toEqual(['', 0, -1]);
  });

  it('treats explicit undefined limit/offset as defaults', async () => {
    const { repository, query } = createRepository();
    const queryInput: MerchantTransactionQuery = {
      merchantId: MERCHANT_ID,
      from: undefined,
      to: undefined,
      limit: undefined,
      offset: undefined,
    };

    await repository.findByMerchantAndRange(queryInput);

    const [, params] = query.mock.calls[0];
    expect(params).toEqual([MERCHANT_ID, 100, 0]);
  });

  it('does not mutate the caller-supplied query object', async () => {
    const { repository } = createRepository();
    const input: MerchantTransactionQuery = {
      merchantId: MERCHANT_ID,
      limit: 10,
      offset: 2,
    };
    const snapshot = { ...input };

    await repository.findByMerchantAndRange(input);

    expect(input).toEqual(snapshot);
  });
});
