/** Plain stand-in for the DeadLetterNotification entity. */
export class DeadLetterNotification {
  id = '';
  notificationId = '';
  merchantId = '';
  payload: unknown = {};
  attempts = 0;
  errorMessage = '';
  errorStack?: string;
  status = 'dead';
  createdAt = new Date();
}
