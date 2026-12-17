/** Stand-in for WebhookService; tests inject their own mock. */
export class WebhookService {
  async send(_notification: unknown): Promise<void> {}
}
