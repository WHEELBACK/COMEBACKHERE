/** Minimal stand-in for the parts of `@nestjs/common` used by the service. */

export function Injectable(): ClassDecorator {
  return () => undefined;
}

export class Logger {
  constructor(public readonly context?: string) {}

  log(..._args: unknown[]): void {}
  warn(..._args: unknown[]): void {}
  error(..._args: unknown[]): void {}
  debug(..._args: unknown[]): void {}
  verbose(..._args: unknown[]): void {}
}

export class NotFoundException extends Error {
  constructor(message?: string) {
    super(message);
    this.name = 'NotFoundException';
  }
}
