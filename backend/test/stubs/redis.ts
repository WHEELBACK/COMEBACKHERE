/** In-memory stand-in for the Redis client used by token.service.ts. */

export interface RedisLike {
  get(key: string): Promise<string | null>;
  set(key: string, value: string, mode?: string, ttl?: number): Promise<unknown>;
}

let client: RedisLike | null = null;

export function getRedisClient(): RedisLike {
  if (!client) {
    throw new Error('Redis client is not configured for this test');
  }
  return client;
}

/** Test helper: install (or clear) the fake Redis client. */
export function __setRedisClient(next: RedisLike | null): void {
  client = next;
}
