import { describe, it, expect, vi } from 'vitest';
import type { Request, Response, NextFunction } from 'express';
import {
  createInvoiceSchema,
  updateInvoiceSchema,
  validateBody,
  validateCreateInvoice,
  validateUpdateInvoice,
} from './validation';

const MERCHANT_ID = '11111111-1111-4111-8111-111111111111';
const CUSTOMER_ID = '22222222-2222-4222-8222-222222222222';

function validCreatePayload(overrides: Record<string, unknown> = {}) {
  return {
    merchantId: MERCHANT_ID,
    invoiceNumber: 'INV-0001',
    currency: 'usd',
    dueDate: '2026-12-31',
    lineItems: [{ description: 'Consulting', quantity: 2, unitPrice: 50 }],
    ...overrides,
  };
}

function mockResponse() {
  const res = {
    statusCode: 200,
    body: undefined as unknown,
    status: vi.fn((code: number) => {
      res.statusCode = code;
      return res;
    }),
    json: vi.fn((body: unknown) => {
      res.body = body;
      return res;
    }),
  };
  return res;
}

function runValidation(schema: Parameters<typeof validateBody>[0], body: unknown) {
  const req = { body } as unknown as Request;
  const res = mockResponse();
  const next = vi.fn() as unknown as NextFunction;

  validateBody(schema)(req, res as unknown as Response, next);

  return { req, res, next };
}

describe('createInvoiceSchema', () => {
  it('accepts a complete, well-formed payload and uppercases the currency', () => {
    const result = createInvoiceSchema.safeParse(validCreatePayload());

    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.data.currency).toBe('USD');
      expect(result.data.merchantId).toBe(MERCHANT_ID);
      expect(result.data.lineItems).toHaveLength(1);
    }
  });

  it('accepts an optional customer id, notes, metadata and tax rate', () => {
    const result = createInvoiceSchema.safeParse(
      validCreatePayload({
        customerId: CUSTOMER_ID,
        notes: 'Thanks for your business',
        metadata: { purchaseOrder: 'PO-9' },
        lineItems: [{ description: 'Hosting', quantity: 1, unitPrice: 0, taxRate: 20 }],
      }),
    );

    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.data.customerId).toBe(CUSTOMER_ID);
      expect(result.data.metadata).toEqual({ purchaseOrder: 'PO-9' });
      expect(result.data.lineItems[0].taxRate).toBe(20);
    }
  });

  it('accepts both an offset datetime and a plain date for dueDate', () => {
    for (const dueDate of ['2026-12-31', '2026-12-31T23:59:59+02:00', '2026-12-31T23:59:59Z']) {
      expect(createInvoiceSchema.safeParse(validCreatePayload({ dueDate })).success, dueDate).toBe(
        true,
      );
    }
  });

  it('rejects a non-UUID merchantId', () => {
    const result = createInvoiceSchema.safeParse(validCreatePayload({ merchantId: 'not-a-uuid' }));

    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error.issues[0].message).toBe('merchantId must be a valid UUID');
    }
  });

  it('rejects a missing merchantId', () => {
    const payload = validCreatePayload();
    delete (payload as Record<string, unknown>).merchantId;

    expect(createInvoiceSchema.safeParse(payload).success).toBe(false);
  });

  it('rejects a non-UUID customerId when supplied', () => {
    expect(createInvoiceSchema.safeParse(validCreatePayload({ customerId: 'nope' })).success).toBe(
      false,
    );
  });

  it.each([[''], ['x'.repeat(65)]])('rejects an invalid invoiceNumber %#', (invoiceNumber) => {
    expect(createInvoiceSchema.safeParse(validCreatePayload({ invoiceNumber })).success).toBe(
      false,
    );
  });

  it('does not trim invoice numbers (whitespace passes the min-length check)', () => {
    const result = createInvoiceSchema.safeParse(validCreatePayload({ invoiceNumber: '   ' }));

    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.data.invoiceNumber).toBe('   ');
    }
  });

  it('rejects a missing invoiceNumber', () => {
    const payload = validCreatePayload();
    delete (payload as Record<string, unknown>).invoiceNumber;

    expect(createInvoiceSchema.safeParse(payload).success).toBe(false);
  });

  it.each([['us'], ['usdd'], ['12'], ['1$A'], ['U D'], [123]])('rejects an invalid currency %#', (currency) => {
    expect(createInvoiceSchema.safeParse(validCreatePayload({ currency })).success).toBe(false);
  });

  it.each([['not-a-date'], ['2026-13-40'], ['2026-12-31T25:00:00Z']])(
    'rejects an invalid dueDate %#',
    (dueDate) => {
      expect(createInvoiceSchema.safeParse(validCreatePayload({ dueDate })).success).toBe(false);
    },
  );

  it('rejects an empty lineItems array', () => {
    const result = createInvoiceSchema.safeParse(validCreatePayload({ lineItems: [] }));

    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error.issues[0].message).toBe('At least one line item is required');
    }
  });

  it('rejects malformed line items', () => {
    const invalidLineItems = [
      [{ description: '', quantity: 1, unitPrice: 1 }],
      [{ description: 'Item', quantity: 0, unitPrice: 1 }],
      [{ description: 'Item', quantity: -1, unitPrice: 1 }],
      [{ description: 'Item', quantity: 1.5, unitPrice: 1 }],
      [{ description: 'Item', quantity: 1, unitPrice: -0.01 }],
      [{ description: 'Item', quantity: 1, unitPrice: 1, taxRate: -1 }],
      [{ description: 'Item', quantity: 1, unitPrice: 1, taxRate: 101 }],
      [{ quantity: 1, unitPrice: 1 }],
    ];

    for (const lineItems of invalidLineItems) {
      expect(createInvoiceSchema.safeParse(validCreatePayload({ lineItems })).success).toBe(false);
    }
  });

  it('accepts boundary tax rates and a zero unit price', () => {
    for (const taxRate of [0, 100]) {
      const result = createInvoiceSchema.safeParse(
        validCreatePayload({ lineItems: [{ description: 'Item', quantity: 1, unitPrice: 0, taxRate }] }),
      );
      expect(result.success, String(taxRate)).toBe(true);
    }
  });

  it('rejects notes longer than 2000 characters', () => {
    expect(createInvoiceSchema.safeParse(validCreatePayload({ notes: 'n'.repeat(2001) })).success).toBe(
      false,
    );
    expect(createInvoiceSchema.safeParse(validCreatePayload({ notes: 'n'.repeat(2000) })).success).toBe(
      true,
    );
  });

  it('rejects a non-object payload', () => {
    for (const payload of [null, undefined, [], 'payload', 42]) {
      expect(createInvoiceSchema.safeParse(payload).success).toBe(false);
    }
  });
});

describe('updateInvoiceSchema', () => {
  it('accepts an empty object (partial update)', () => {
    expect(updateInvoiceSchema.safeParse({}).success).toBe(true);
  });

  it('accepts each supported status', () => {
    for (const status of ['draft', 'pending', 'paid', 'void', 'overdue']) {
      expect(updateInvoiceSchema.safeParse({ status }).success, status).toBe(true);
    }
  });

  it('rejects an unsupported status', () => {
    expect(updateInvoiceSchema.safeParse({ status: 'sent' }).success).toBe(false);
  });

  it('uppercases the currency when supplied', () => {
    const result = updateInvoiceSchema.safeParse({ currency: 'eur' });

    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.data.currency).toBe('EUR');
    }
  });

  it('rejects invalid partial fields', () => {
    expect(updateInvoiceSchema.safeParse({ customerId: 'bad' }).success).toBe(false);
    expect(updateInvoiceSchema.safeParse({ currency: 'eu' }).success).toBe(false);
    expect(updateInvoiceSchema.safeParse({ currency: '1$A' }).success).toBe(false);
    expect(updateInvoiceSchema.safeParse({ dueDate: 'whenever' }).success).toBe(false);
    expect(updateInvoiceSchema.safeParse({ lineItems: [] }).success).toBe(false);
    expect(updateInvoiceSchema.safeParse({ notes: 'n'.repeat(2001) }).success).toBe(false);
  });

  it('accepts null notes (clearing the field)', () => {
    expect(updateInvoiceSchema.safeParse({ notes: null }).success).toBe(true);
  });
});

describe('validateBody', () => {
  it('replaces req.body with the parsed payload and calls next', () => {
    const { req, res, next } = runValidation(createInvoiceSchema, {
      ...validCreatePayload(),
      unknownField: 'stripped',
    });

    expect(next).toHaveBeenCalledTimes(1);
    expect(res.status).not.toHaveBeenCalled();
    expect(req.body.currency).toBe('USD');
    expect((req.body as Record<string, unknown>).unknownField).toBeUndefined();
  });

  it('responds with a 400 envelope and does not call next for invalid payloads', () => {
    const { res, next } = runValidation(createInvoiceSchema, { merchantId: 'bad' });

    expect(next).not.toHaveBeenCalled();
    expect(res.status).toHaveBeenCalledWith(400);
    expect(res.body).toMatchObject({
      error: 'Bad Request',
      message: 'Invoice payload validation failed',
    });
    expect((res.body as { details: unknown[] }).details.length).toBeGreaterThan(0);
    expect((res.body as { details: Array<{ path: string; code: string }> }).details[0]).toEqual(
      expect.objectContaining({ path: 'merchantId', code: 'invalid_string' }),
    );
  });

  it('reports a "(root)" path when the payload itself is not an object', () => {
    const { res, next } = runValidation(createInvoiceSchema, null);

    expect(next).not.toHaveBeenCalled();
    expect(res.status).toHaveBeenCalledWith(400);
    expect((res.body as { details: Array<{ path: string }> }).details[0].path).toBe('(root)');
  });

  it('reports every validation issue, not just the first one', () => {
    const { res } = runValidation(createInvoiceSchema, {
      merchantId: 'bad',
      invoiceNumber: '',
      currency: 'us',
    });

    const details = (res.body as { details: Array<{ path: string }> }).details;
    expect(details.length).toBeGreaterThanOrEqual(3);
    expect(details.map((detail) => detail.path)).toEqual(
      expect.arrayContaining(['merchantId', 'invoiceNumber', 'currency']),
    );
  });

  it('applies the same contract for update payloads', () => {
    const valid = runValidation(updateInvoiceSchema, { status: 'paid' });
    expect(valid.next).toHaveBeenCalledTimes(1);
    expect(valid.req.body).toEqual({ status: 'paid' });

    const invalid = runValidation(updateInvoiceSchema, { status: 'sent' });
    expect(invalid.next).not.toHaveBeenCalled();
    expect(invalid.res.status).toHaveBeenCalledWith(400);
  });

  it('wraps custom schemas so they can be reused', () => {
    const { req, next } = runValidation(createInvoiceSchema, validCreatePayload());

    expect(next).toHaveBeenCalledTimes(1);
    expect(req.body.lineItems).toEqual([{ description: 'Consulting', quantity: 2, unitPrice: 50 }]);
  });
});

function runMiddleware(
  middleware: (req: Request, res: Response, next: NextFunction) => void,
  body: unknown,
) {
  const req = { body } as unknown as Request;
  const res = mockResponse();
  const next = vi.fn() as unknown as NextFunction;

  middleware(req, res as unknown as Response, next);

  return { req, res, next };
}

describe('prebuilt middleware', () => {
  it('exports validateCreateInvoice wired to the create schema', () => {
    const { req, res, next } = runMiddleware(validateCreateInvoice, validCreatePayload());

    expect(next).toHaveBeenCalledTimes(1);
    expect(res.status).not.toHaveBeenCalled();
    expect(req.body.currency).toBe('USD');
  });

  it('exports validateUpdateInvoice wired to the update schema', () => {
    const { res, next } = runMiddleware(validateUpdateInvoice, {});

    expect(next).toHaveBeenCalledTimes(1);
    expect(res.status).not.toHaveBeenCalled();
  });
});
