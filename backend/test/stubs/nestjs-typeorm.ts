/** Minimal stand-in for `@nestjs/typeorm` decorators. */

export function InjectRepository(_entity: unknown): ParameterDecorator {
  return () => undefined;
}
