/** Type-only stand-in for TypeORM's `Repository`. */

export class Repository<T = unknown> {
  constructor(public readonly entity?: T) {}
}
