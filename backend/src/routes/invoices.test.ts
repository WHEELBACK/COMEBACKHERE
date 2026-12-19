import { describe, it, expect, vi, beforeEach } from 'vitest';
import express, { type NextFunction, type Request, type Response } from 'express';
import request from 'supertest';

const mocks = vi.hoisted(() => ({
  createInvoice: vi.fn(),
  updateInvoice: vi.fn(),
  authenticate: vi.fn(),
}));

// `../services/invoice.service` does not exist in this tree and
// `../middleware/auth` pulls in Redis/config modules at import time, so both
// are replaced with deterministic test doubles.
vi.mock('../services/invoice.service', () => ({
  invoiceService: {
    createInvoice: mocks.createInvoice,
    updateInvoice: mocks.updateInvoice,
  },
}));

vi.mock('../middleware/auth', () => ({
  authenticate: mocks.authenticate,
}));

import invoicesRouter from './invoices';

const MERCHANT_ID = 'merchant-1';
const CUSTOMER_ID = 'customer-1';

function validCreateBody(overrides: Record<string, unknown> = {}) {
  return {
    merchantId: MERCHANT_ID,
    customerId: CUSTOMER_ID,
    currency: 'usd',
    dueDate: '2026-12-31',
    lineItems: [{ description: 'Consulting', quantity: 2, unitPrice: 50 }],
    ...overrides,
  };
}

function createTestApp() {
  const app = express();
  app.use(express.json());
  app.use('/invoices', invoicesRouter);
  app.use((err: Error, _req: Request, res: Response, _next: NextFunction) => {
    res.status(500).json({ error: 'Internal Server Error', message: err.message });
  });
  return app;
}

describe('invoices router', () => {
  const app = createTestApp();

  beforeEach(() => {
    vi.clearAllMocks();
    mocks.authenticate.mockImplementation((_req: Request, _res: Response, next: NextFunction) =>
      next(),
    );
    mocks.createInvoice.mockImplementation(async (payload: unknown) => ({
      id: 'inv-created',
      ...(payload as Record<string, unknown>),
    }));
    mocks.updateInvoice.mockImplementation(async (id: string, payload: unknown) => ({
      id,
      ...(payload as Record<string, unknown>),
    }));
  });

  describe('POST /invoices', () => {
    it('creates an invoice and returns 201 with the service result', async () => {
      const body = validCreateBody({ notes: 'Thanks', metadata: { po: 'PO-1' } });

      const res = await request(app).post('/invoices').send(body);

      expect(res.status).toBe(201);
      expect(res.body).toEqual({
        id: 'inv-created',
        merchantId: MERCHANT_ID,
        customerId: CUSTOMER_ID,
        currency: 'usd',
        dueDate: '2026-12-31',
        lineItems: [{ description: 'Consulting', quantity: 2, unitPrice: 50 }],
        notes: 'Thanks',
        metadata: { po: 'PO-1' },
      });
      expect(mocks.authenticate).toHaveBeenCalledTimes(1);
      expect(mocks.createInvoice).toHaveBeenCalledTimes(1);
      expect(mocks.createInvoice).toHaveBeenCalledWith(body);
    });

    it('accepts a single line item with a boundary tax rate and an offset datetime', async () => {
      const body = validCreateBody({
        dueDate: '2026-12-31T23:59:59+02:00',
        lineItems: [
          { description: 'Hosting', quantity: 1, unitPrice: 0, taxRate: 0 },
          { description: 'Support', quantity: 3, unitPrice: 10.5, taxRate: 100 },
        ],
      });

      const res = await request(app).post('/invoices').send(body);

      expect(res.status).toBe(201);
      expect(mocks.createInvoice).toHaveBeenCalledWith(body);
    });

    it('strips unknown fields before calling the service', async () => {
      const res = await request(app)
        .post('/invoices')
        .send({ ...validCreateBody(), injected: 'ignored' });

      expect(res.status).toBe(201);
      expect(mocks.createInvoice).toHaveBeenCalledTimes(1);
      expect(mocks.createInvoice.mock.calls[0][0]).not.toHaveProperty('injected');
    });

    it('rejects an empty body with a 400 envelope listing every missing field', async () => {
      const res = await request(app).post('/invoices').send({});

      expect(res.status).toBe(400);
      expect(res.body.error).toBe('Bad Request');
      expect(res.body.message).toBe('Invoice payload validation failed');
      const paths = res.body.details.map((detail: { path: string }) => detail.path);
      expect(paths).toEqual(
        expect.arrayContaining([
          'merchantId',
          'customerId',
          'currency',
          'dueDate',
          'lineItems',
        ]),
      );
      for (const detail of res.body.details) {
        expect(detail).toEqual({
          path: expect.any(String),
          message: expect.any(String),
          code: expect.any(String),
        });
      }
      expect(mocks.createInvoice).not.toHaveBeenCalled();
    });

    it.each([
      ['empty merchantId', { merchantId: '' }],
      ['empty customerId', { customerId: '' }],
      ['short currency', { currency: 'us' }],
      ['long currency', { currency: 'usdd' }],
      ['non-letter currency', { currency: '1$A' }],
      ['invalid dueDate', { dueDate: 'not-a-date' }],
      ['empty lineItems', { lineItems: [] }],
      ['blank line item description', { lineItems: [{ description: '', quantity: 1, unitPrice: 1 }] }],
      ['zero quantity', { lineItems: [{ description: 'x', quantity: 0, unitPrice: 1 }] }],
      ['fractional quantity', { lineItems: [{ description: 'x', quantity: 1.5, unitPrice: 1 }] }],
      ['negative unitPrice', { lineItems: [{ description: 'x', quantity: 1, unitPrice: -1 }] }],
      ['taxRate above 100', { lineItems: [{ description: 'x', quantity: 1, unitPrice: 1, taxRate: 101 }] }],
      ['notes over 2000 chars', { notes: 'n'.repeat(2001) }],
    ])('rejects %s with 400', async (_label, overrides) => {
      const res = await request(app)
        .post('/invoices')
        .send(validCreateBody(overrides));

      expect(res.status).toBe(400);
      expect(res.body.message).toBe('Invoice payload validation failed');
      expect(res.body.details.length).toBeGreaterThan(0);
      expect(mocks.createInvoice).not.toHaveBeenCalled();
    });

    it('rejects non-object JSON bodies', async () => {
      const res = await request(app)
        .post('/invoices')
        .set('Content-Type', 'application/json')
        .send('[]');

      expect(res.status).toBe(400);
      expect(res.body.details[0].path).toBe('');
    });

    it('forwards service failures to the error handler', async () => {
      mocks.createInvoice.mockRejectedValueOnce(new Error('database unavailable'));

      const res = await request(app).post('/invoices').send(validCreateBody());

      expect(res.status).toBe(500);
      expect(res.body).toEqual({ error: 'Internal Server Error', message: 'database unavailable' });
    });

    it('does not validate or create when authentication fails', async () => {
      mocks.authenticate.mockImplementationOnce((_req: Request, res: Response) => {
        res.status(401).json({ error: 'Unauthorized' });
      });

      const res = await request(app).post('/invoices').send({});

      expect(res.status).toBe(401);
      expect(mocks.createInvoice).not.toHaveBeenCalled();
    });
  });

  describe('PATCH /invoices/:id', () => {
    it('updates an invoice with a partial payload and returns the service result', async () => {
      const body = { status: 'sent', notes: 'Updated note' };

      const res = await request(app).patch('/invoices/inv-123').send(body);

      expect(res.status).toBe(200);
      expect(res.body).toEqual({ id: 'inv-123', status: 'sent', notes: 'Updated note' });
      expect(mocks.authenticate).toHaveBeenCalledTimes(1);
      expect(mocks.updateInvoice).toHaveBeenCalledWith('inv-123', body);
    });

    it('accepts every allowed status value', async () => {
      for (const status of ['draft', 'sent', 'paid', 'void']) {
        mocks.updateInvoice.mockClear();
        const res = await request(app).patch('/invoices/inv-1').send({ status });
        expect(res.status, status).toBe(200);
        expect(mocks.updateInvoice).toHaveBeenCalledWith('inv-1', { status });
      }
    });

    it('accepts a partial lineItems update', async () => {
      const body = {
        lineItems: [{ description: 'Setup', quantity: 1, unitPrice: 25, taxRate: 10 }],
      };

      const res = await request(app).patch('/invoices/inv-123').send(body);

      expect(res.status).toBe(200);
      expect(mocks.updateInvoice).toHaveBeenCalledWith('inv-123', body);
    });

    it('rejects an empty update payload with the refine message', async () => {
      const res = await request(app).patch('/invoices/inv-123').send({});

      expect(res.status).toBe(400);
      expect(res.body.details).toEqual([
        expect.objectContaining({ message: 'at least one field must be provided for update' }),
      ]);
      expect(mocks.updateInvoice).not.toHaveBeenCalled();
    });

    it('rejects a payload containing only unknown fields', async () => {
      const res = await request(app).patch('/invoices/inv-123').send({ unknown: true });

      expect(res.status).toBe(400);
      expect(mocks.updateInvoice).not.toHaveBeenCalled();
    });

    it('rejects an unsupported status', async () => {
      const res = await request(app).patch('/invoices/inv-123').send({ status: 'pending' });

      expect(res.status).toBe(400);
      expect(res.body.details[0].path).toBe('status');
      expect(mocks.updateInvoice).not.toHaveBeenCalled();
    });

    it.each([
      ['empty customerId', { customerId: '' }],
      ['short currency', { currency: 'eu' }],
      ['non-letter currency', { currency: '1$A' }],
      ['invalid dueDate', { dueDate: 'tomorrow' }],
      ['empty lineItems', { lineItems: [] }],
      ['negative unitPrice', { lineItems: [{ description: 'x', quantity: 1, unitPrice: -5 }] }],
      ['notes over 2000 chars', { notes: 'n'.repeat(2001) }],
    ])('rejects %s with 400', async (_label, body) => {
      const res = await request(app).patch('/invoices/inv-123').send(body);

      expect(res.status).toBe(400);
      expect(res.body.message).toBe('Invoice payload validation failed');
      expect(mocks.updateInvoice).not.toHaveBeenCalled();
    });

    it('forwards service failures to the error handler', async () => {
      mocks.updateInvoice.mockRejectedValueOnce(new Error('invoice not found'));

      const res = await request(app).patch('/invoices/missing').send({ status: 'paid' });

      expect(res.status).toBe(500);
      expect(res.body).toEqual({ error: 'Internal Server Error', message: 'invoice not found' });
    });

    it('does not validate or update when authentication fails', async () => {
      mocks.authenticate.mockImplementationOnce((_req: Request, res: Response) => {
        res.status(401).json({ error: 'Unauthorized' });
      });

      const res = await request(app).patch('/invoices/inv-123').send({});

      expect(res.status).toBe(401);
      expect(mocks.updateInvoice).not.toHaveBeenCalled();
    });
  });
});
