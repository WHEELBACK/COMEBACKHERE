import { describe, expect, it } from 'vitest';
import {
  API_KEY_BYTES,
  API_KEY_HASH_ALGORITHM,
  API_KEY_PREFIX,
  MAX_API_KEY_HASH_LENGTH,
  MAX_API_KEY_LENGTH,
  constantTimeEqual,
  generateApiKey,
  generateHashedApiKey,
  hashApiKey,
  verifyApiKey,
} from './apiKeys';

const KEY_PATTERN = new RegExp(`^${API_KEY_PREFIX}[0-9a-f]{${API_KEY_BYTES * 2}}$`);

describe('API key constants', () => {
  it('expose the merchant prefix, entropy size and hash algorithm', () => {
    expect(API_KEY_PREFIX).toBe('mch_');
    expect(API_KEY_BYTES).toBe(32);
    expect(API_KEY_HASH_ALGORITHM).toBe('argon2id');
  });
});

describe('generateApiKey', () => {
  it('returns a prefixed hex-encoded 256-bit key', () => {
    const key = generateApiKey();

    expect(key.startsWith(API_KEY_PREFIX)).toBe(true);
    expect(key).toMatch(KEY_PATTERN);
    expect(key).toHaveLength(API_KEY_PREFIX.length + API_KEY_BYTES * 2);
  });

  it('generates a different key on every call', () => {
    const keys = new Set(Array.from({ length: 50 }, () => generateApiKey()));
    expect(keys.size).toBe(50);
  });
});

describe('hashApiKey', () => {
  it('hashes with argon2id', async () => {
    const key = generateApiKey();
    const hash = await hashApiKey(key);

    expect(hash).toMatch(/^stub-argon2id\$/);
    expect(hash).not.toBe(key);
  });

  it('is deterministic for the same key and differs for another key', async () => {
    const key = generateApiKey();
    const other = generateApiKey();

    expect(await hashApiKey(key)).toBe(await hashApiKey(key));
    expect(await hashApiKey(key)).not.toBe(await hashApiKey(other));
  });
});

describe('verifyApiKey', () => {
  it('accepts the key that produced the hash', async () => {
    const key = generateApiKey();
    const hash = await hashApiKey(key);

    await expect(verifyApiKey(key, hash)).resolves.toBe(true);
  });

  it('rejects a different key', async () => {
    const key = generateApiKey();
    const hash = await hashApiKey(key);

    await expect(verifyApiKey(generateApiKey(), hash)).resolves.toBe(false);
  });

  it('returns false instead of throwing for a malformed hash', async () => {
    await expect(verifyApiKey(generateApiKey(), 'not-a-valid-hash')).resolves.toBe(false);
  });

  it('rejects empty, non-string and oversized inputs before hashing', async () => {
    const key = generateApiKey();
    const hash = await hashApiKey(key);

    await expect(verifyApiKey('', hash)).resolves.toBe(false);
    await expect(verifyApiKey('a'.repeat(MAX_API_KEY_LENGTH + 1), hash)).resolves.toBe(false);
    await expect(verifyApiKey(key, '')).resolves.toBe(false);
    await expect(verifyApiKey(key, 'x'.repeat(MAX_API_KEY_HASH_LENGTH + 1))).resolves.toBe(false);
    await expect(verifyApiKey(42 as unknown as string, hash)).resolves.toBe(false);
    await expect(verifyApiKey(key, null as unknown as string)).resolves.toBe(false);
  });
});

describe('generateHashedApiKey', () => {
  it('returns the plaintext key, a non-secret prefix and a verifiable hash', async () => {
    const generated = await generateHashedApiKey();

    expect(generated.key).toMatch(KEY_PATTERN);
    expect(generated.prefix).toBe(generated.key.slice(0, API_KEY_PREFIX.length + 8));
    expect(generated.prefix).toHaveLength(API_KEY_PREFIX.length + 8);
    expect(generated.hash).toBe(await hashApiKey(generated.key));
    await expect(verifyApiKey(generated.key, generated.hash)).resolves.toBe(true);
  });

  it('does not leak the full key in the prefix', async () => {
    const { key, prefix } = await generateHashedApiKey();
    expect(prefix).not.toBe(key);
    expect(key.startsWith(prefix)).toBe(true);
  });
});

describe('constantTimeEqual', () => {
  it('returns true for equal strings', () => {
    expect(constantTimeEqual('mch_abc123', 'mch_abc123')).toBe(true);
    expect(constantTimeEqual('', '')).toBe(true);
  });

  it('returns false for different strings of the same length', () => {
    expect(constantTimeEqual('mch_abc123', 'mch_abc124')).toBe(false);
  });

  it('returns false when lengths differ, without comparing content', () => {
    expect(constantTimeEqual('short', 'longer-value')).toBe(false);
    expect(constantTimeEqual('mch_abc123', 'mch_abc1234')).toBe(false);
  });

  it('compares utf8 bytes, not code units', () => {
    expect(constantTimeEqual('café', 'café')).toBe(true);
    expect(constantTimeEqual('café', 'cafe')).toBe(false);
  });
});
