/** Plain stand-in for the Notification entity. */
export class Notification {
  id = '';
  merchantId = '';
  payload: unknown = {};
  status = 'pending';
  attempts = 0;
  lastError: string | null = null;
}
