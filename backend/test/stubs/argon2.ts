/**
 * Deterministic Argon2id stand-in used by unit tests.
 *
 * The real `argon2` package is a native dependency. Tests only need to observe
 * how `apiKeys.ts` calls it, so this stub keeps hashes reversible and stable
 * while still enforcing the algorithm option and surfacing malformed hashes.
 */
export const argon2id = 2 as const;

const PREFIX = 'stub-argon2id$';

function encode(value: string): string {
  return Buffer.from(value, 'utf8').toString('hex');
}

export async function hash(key: string, options?: { type?: number }): Promise<string> {
  if (options?.type !== argon2id) {
    throw new Error(`Expected argon2id (${argon2id}), received ${String(options?.type)}`);
  }
  return `${PREFIX}${encode(key)}`;
}

export async function verify(hashed: string, key: string): Promise<boolean> {
  if (!hashed.startsWith(PREFIX)) {
    throw new Error('Malformed argon2 hash');
  }
  return hashed.slice(PREFIX.length) === encode(key);
}

export default { argon2id, hash, verify };
