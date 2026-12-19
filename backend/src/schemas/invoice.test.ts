import { describe, expect, it } from 'vitest';
import {
  createInvoiceSchema,
  updateInvoiceSchema,
  validateCreateInvoice,
  validateUpdateInvoice,
} from './invoice';

const validLineItem = {
  description: 'Consulting hours',
  quantity: 2,
  unitPrice: 150,
};

const validInvoice = {
  merchantId: 'merchant-1',
  currency: 'usd',
  dueDate: '2026-01-15T00:00:00.000Z',
  lineItems: [validLineItem],
};

describe('createInvoiceSchema', () => {
  it('accepts a minimal valid payload and uppercases the currency', () => {
    const parsed = createInvoiceSchema.parse(validInvoice);

    expect(parsed.currency).toBe('USD');
    expect(parsed.lineItems).toHaveLength(1);
  });

  it('accepts optional fields (customerId, amount, notes, metadata)', () => {
    const parsed = createInvoiceSchema.parse({
      ...validInvoice,
      customerId: 'customer-1',
      lineItems: [{ ...validLineItem, amount: 300 }],
      notes: 'Thank you',
      metadata: { orderId: '42', nested: { a: true } },
    });

    expect(parsed.customerId).toBe('customer-1');
    expect(parsed.lineItems[0].amount).toBe(300);
    expect(parsed.metadata).toEqual({ orderId: '42', nested: { a: true } });
  });

  it('accepts a date-only due date', () => {
    const parsed = createInvoiceSchema.parse({ ...validInvoice, dueDate: '2026-01-15' });
    expect(parsed.dueDate).toBe('2026-01-15');
  });

  it.each([
    ['merchantId', { merchantId: '' }, 'merchantId is required'],
    ['currency length', { currency: 'US' }, 'currency must be a 3-letter ISO code'],
    ['currency non-letters', { currency: '1$A' }, 'currency must contain only letters'],
    ['lineItems empty', { lineItems: [] }, 'At least one line item is required'],
    ['dueDate invalid', { dueDate: 'not-a-date' }, undefined],
    ['notes too long', { notes: 'x'.repeat(2001) }, 'notes must be 2000 characters or fewer'],
  ])('rejects invalid %s', (_label, override, message) => {
    const result = createInvoiceSchema.safeParse({ ...validInvoice, ...override });

    expect(result.success).toBe(false);
    if (!result.success) {
      if (message) {
        expect(result.error.issues.map((issue) => issue.message)).toContain(message);
      }
    }
  });

  it('rejects unknown fields because the schema is strict', () => {
    const result = createInvoiceSchema.safeParse({ ...validInvoice, surprise: true });

    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error.issues[0].code).toBe('unrecognized_keys');
    }
  });

  it('rejects invalid line items', () => {
    const result = createInvoiceSchema.safeParse({
      ...validInvoice,
      lineItems: [
        { description: '', quantity: 1, unitPrice: 1 },
        { description: 'ok', quantity: 0, unitPrice: 1 },
        { description: 'ok', quantity: 1.5, unitPrice: 1 },
        { description: 'ok', quantity: 1, unitPrice: -1 },
      ],
    });

    expect(result.success).toBe(false);
    if (!result.success) {
      const messages = result.error.issues.map((issue) => issue.message);
      expect(messages).toContain('Line item description is required');
      expect(messages).toContain('Quantity must be a positive integer');
      expect(messages).toContain('Expected integer, received float');
      expect(messages).toContain('Unit price must be non-negative');
    }
  });
});

describe('updateInvoiceSchema', () => {
  it('accepts a partial payload', () => {
    const parsed = updateInvoiceSchema.parse({ notes: 'updated' });
    expect(parsed).toEqual({ notes: 'updated' });
  });

  it.each(['draft', 'open', 'paid', 'void', 'overdue'])('accepts status %s', (status) => {
    expect(updateInvoiceSchema.parse({ status }).status).toBe(status);
  });

  it('rejects an unknown status', () => {
    expect(updateInvoiceSchema.safeParse({ status: 'cancelled' }).success).toBe(false);
  });

  it('rejects an empty object', () => {
    const result = updateInvoiceSchema.safeParse({});

    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error.issues.map((issue) => issue.message)).toContain(
        'At least one field must be provided for update',
      );
    }
  });

  it('rejects unknown fields because the schema is strict', () => {
    expect(updateInvoiceSchema.safeParse({ merchantId: 'm', extra: 1 }).success).toBe(false);
  });

  it('still validates provided fields', () => {
    expect(updateInvoiceSchema.safeParse({ currency: 'US' }).success).toBe(false);
    expect(updateInvoiceSchema.safeParse({ currency: '1$A' }).success).toBe(false);
    expect(updateInvoiceSchema.safeParse({ lineItems: [] }).success).toBe(false);
  });
});

describe('validateCreateInvoice', () => {
  it('returns the parsed data on success', () => {
    const result = validateCreateInvoice(validInvoice);

    expect(result).toEqual({
      success: true,
      data: expect.objectContaining({ merchantId: 'merchant-1', currency: 'USD' }),
    });
  });

  it('returns a 400 envelope with formatted details on failure', () => {
    const result = validateCreateInvoice({ merchantId: '', currency: 'US' });

    expect(result.success).toBe(false);
    if (result.success) return;

    expect(result.status).toBe(400);
    expect(result.body.error).toBe('Bad Request');
    expect(result.body.message).toBe('Invoice payload validation failed');
    expect(result.body.details.length).toBeGreaterThan(0);
    expect(result.body.details).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ path: 'merchantId', message: 'merchantId is required' }),
        expect.objectContaining({ path: 'currency', message: 'currency must be a 3-letter ISO code' }),
      ]),
    );
    for (const detail of result.body.details) {
      expect(detail).toEqual({
        path: expect.any(String),
        message: expect.any(String),
        code: expect.any(String),
      });
    }
  });

  it('uses "(root)" for errors without a path', () => {
    const result = validateCreateInvoice({ ...validInvoice, unexpected: true });

    expect(result.success).toBe(false);
    if (result.success) return;

    expect(result.body.details.some((detail) => detail.path === '(root)')).toBe(true);
  });

  it('handles non-object payloads', () => {
    for (const payload of [null, undefined, 'invoice', 42, []]) {
      const result = validateCreateInvoice(payload);
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.status).toBe(400);
      }
    }
  });
});

describe('validateUpdateInvoice', () => {
  it('returns the parsed data on success', () => {
    const result = validateUpdateInvoice({ status: 'paid' });

    expect(result).toEqual({ success: true, data: { status: 'paid' } });
  });

  it('returns a 400 envelope when nothing is provided', () => {
    const result = validateUpdateInvoice({});

    expect(result.success).toBe(false);
    if (result.success) return;

    expect(result.status).toBe(400);
    expect(result.body.details.map((detail) => detail.message)).toContain(
      'At least one field must be provided for update',
    );
  });
});
