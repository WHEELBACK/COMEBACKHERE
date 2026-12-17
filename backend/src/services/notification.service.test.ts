import { beforeEach, describe, expect, it, vi } from 'vitest';
import { NotFoundException } from '@nestjs/common';
import { NotificationService } from './notification.service';

type AnyRecord = Record<string, any>;

function makeNotification(overrides: AnyRecord = {}): AnyRecord {
  return {
    id: 'notif-1',
    merchantId: 'merchant-1',
    payload: { event: 'invoice.paid' },
    status: 'pending',
    attempts: 0,
    lastError: null,
    ...overrides,
  };
}

function setup() {
  const notificationRepository = {
    save: vi.fn(async (notification: AnyRecord) => ({ ...notification })),
    findOne: vi.fn(),
    find: vi.fn(),
  };
  const deadLetterRepository = {
    create: vi.fn((data: AnyRecord) => ({ id: 'dlq-1', ...data })),
    save: vi.fn(async (deadLetter: AnyRecord) => deadLetter),
    find: vi.fn(async () => [] as AnyRecord[]),
    findOne: vi.fn(),
    remove: vi.fn(async (deadLetter: AnyRecord) => deadLetter),
  };
  const webhookService = { send: vi.fn(async (_notification: AnyRecord) => undefined) };

  const service = new NotificationService(
    notificationRepository as never,
    deadLetterRepository as never,
    webhookService as never,
  );

  return { service, notificationRepository, deadLetterRepository, webhookService };
}

describe('NotificationService.deliver', () => {
  let ctx: ReturnType<typeof setup>;

  beforeEach(() => {
    ctx = setup();
  });

  it('sends the notification, marks it delivered and increments attempts', async () => {
    const notification = makeNotification();

    await ctx.service.deliver(notification as never);

    expect(ctx.webhookService.send).toHaveBeenCalledTimes(1);
    expect(ctx.webhookService.send).toHaveBeenCalledWith(notification);
    expect(notification.status).toBe('delivered');
    expect(notification.attempts).toBe(1);
    expect(ctx.notificationRepository.save).toHaveBeenCalledWith(
      expect.objectContaining({ status: 'delivered', attempts: 1 }),
    );
    expect(ctx.deadLetterRepository.save).not.toHaveBeenCalled();
  });

  it('increments attempts from an existing value', async () => {
    const notification = makeNotification({ attempts: 3 });

    await ctx.service.deliver(notification as never);

    expect(notification.attempts).toBe(4);
  });

  it('treats a missing attempts value as zero', async () => {
    const notification = makeNotification({ attempts: undefined });

    await ctx.service.deliver(notification as never);

    expect(notification.attempts).toBe(1);
  });

  it('marks the notification failed and records the error below the retry limit', async () => {
    const notification = makeNotification({ attempts: 1 });
    ctx.webhookService.send.mockRejectedValueOnce(new Error('webhook down'));

    await ctx.service.deliver(notification as never);

    expect(notification.status).toBe('failed');
    expect(notification.attempts).toBe(2);
    expect(notification.lastError).toBe('webhook down');
    expect(ctx.notificationRepository.save).toHaveBeenCalledWith(
      expect.objectContaining({ status: 'failed', attempts: 2, lastError: 'webhook down' }),
    );
    expect(ctx.deadLetterRepository.save).not.toHaveBeenCalled();
  });

  it('stringifies non-Error rejections', async () => {
    const notification = makeNotification();
    ctx.webhookService.send.mockRejectedValueOnce('plain failure');

    await ctx.service.deliver(notification as never);

    expect(notification.lastError).toBe('plain failure');
    expect(notification.status).toBe('failed');
  });

  it('moves the notification to the dead-letter queue at the retry limit', async () => {
    const notification = makeNotification({ attempts: 4 });
    const error = new Error('still failing');
    ctx.webhookService.send.mockRejectedValueOnce(error);

    await ctx.service.deliver(notification as never);

    expect(notification.attempts).toBe(5);
    expect(notification.status).toBe('dead');
    expect(ctx.deadLetterRepository.create).toHaveBeenCalledWith({
      notificationId: 'notif-1',
      merchantId: 'merchant-1',
      payload: notification.payload,
      attempts: 5,
      errorMessage: 'still failing',
      errorStack: error.stack,
      status: 'dead',
    });
    expect(ctx.deadLetterRepository.save).toHaveBeenCalledTimes(1);
    expect(ctx.notificationRepository.save).toHaveBeenCalledWith(
      expect.objectContaining({ status: 'dead', attempts: 5 }),
    );
  });

  it('keeps dead-lettering past the retry limit', async () => {
    const notification = makeNotification({ attempts: 9 });
    ctx.webhookService.send.mockRejectedValueOnce(new Error('exhausted'));

    await ctx.service.deliver(notification as never);

    expect(notification.attempts).toBe(10);
    expect(ctx.deadLetterRepository.create).toHaveBeenCalledWith(
      expect.objectContaining({ attempts: 10, errorMessage: 'exhausted' }),
    );
  });

  it('omits the stack for non-Error rejections in the dead letter', async () => {
    const notification = makeNotification({ attempts: 4 });
    ctx.webhookService.send.mockRejectedValueOnce('no stack');

    await ctx.service.deliver(notification as never);

    expect(ctx.deadLetterRepository.create).toHaveBeenCalledWith(
      expect.objectContaining({ errorMessage: 'no stack', errorStack: undefined }),
    );
  });
});

describe('NotificationService.listDeadLetters', () => {
  it('queries by merchant, newest first, and returns the rows', async () => {
    const { service, deadLetterRepository } = setup();
    const rows = [{ id: 'dlq-1' }, { id: 'dlq-2' }];
    deadLetterRepository.find.mockResolvedValueOnce(rows);

    await expect(service.listDeadLetters('merchant-1')).resolves.toBe(rows);

    expect(deadLetterRepository.find).toHaveBeenCalledWith({
      where: { merchantId: 'merchant-1' },
      order: { createdAt: 'DESC' },
    });
  });
});

describe('NotificationService.retryDeadLetter', () => {
  let ctx: ReturnType<typeof setup>;

  beforeEach(() => {
    ctx = setup();
  });

  it('throws NotFoundException when the dead letter does not exist', async () => {
    ctx.deadLetterRepository.findOne.mockResolvedValueOnce(null);

    await expect(ctx.service.retryDeadLetter('merchant-1', 'dlq-404')).rejects.toThrow(
      NotFoundException,
    );
    await expect(ctx.service.retryDeadLetter('merchant-1', 'dlq-404')).rejects.toThrow(
      'Dead-letter notification dlq-404 not found',
    );
    expect(ctx.deadLetterRepository.findOne).toHaveBeenCalledWith({
      where: { id: 'dlq-404', merchantId: 'merchant-1' },
    });
  });

  it('throws NotFoundException when the original notification is gone', async () => {
    ctx.deadLetterRepository.findOne.mockResolvedValueOnce({ id: 'dlq-1', notificationId: 'notif-404' });
    ctx.notificationRepository.findOne.mockResolvedValueOnce(null);

    await expect(ctx.service.retryDeadLetter('merchant-1', 'dlq-1')).rejects.toThrow(
      'Notification notif-404 not found',
    );
  });

  it('resets the notification, removes the dead letter and re-delivers it', async () => {
    const deadLetter = { id: 'dlq-1', notificationId: 'notif-1' };
    const notification = makeNotification({ status: 'dead', attempts: 5, lastError: 'boom' });
    ctx.deadLetterRepository.findOne.mockResolvedValueOnce(deadLetter);
    ctx.notificationRepository.findOne.mockResolvedValueOnce(notification);
    let firstSaved: AnyRecord | undefined;
    ctx.notificationRepository.save.mockImplementationOnce(async (saved: AnyRecord) => {
      firstSaved = { ...saved };
      return saved;
    });

    const result = await ctx.service.retryDeadLetter('merchant-1', 'dlq-1');

    expect(firstSaved).toEqual(
      expect.objectContaining({ status: 'pending', attempts: 0, lastError: null }),
    );
    expect(ctx.deadLetterRepository.remove).toHaveBeenCalledWith(deadLetter);
    expect(ctx.webhookService.send).toHaveBeenCalledWith(notification);
    expect(result).toBe(notification);
    expect(result.status).toBe('delivered');
    expect(result.attempts).toBe(1);
  });

  it('leaves the notification failed when re-delivery fails', async () => {
    const deadLetter = { id: 'dlq-1', notificationId: 'notif-1' };
    const notification = makeNotification({ status: 'dead', attempts: 5, lastError: 'boom' });
    ctx.deadLetterRepository.findOne.mockResolvedValueOnce(deadLetter);
    ctx.notificationRepository.findOne.mockResolvedValueOnce(notification);
    ctx.webhookService.send.mockRejectedValueOnce(new Error('still down'));

    const result = await ctx.service.retryDeadLetter('merchant-1', 'dlq-1');

    expect(result.status).toBe('failed');
    expect(result.attempts).toBe(1);
    expect(result.lastError).toBe('still down');
  });
});
