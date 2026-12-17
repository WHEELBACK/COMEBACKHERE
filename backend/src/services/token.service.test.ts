import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import jwt from 'jsonwebtoken';
import { __setRedisClient } from '../db/redis';
import {
  isTokenRevoked,
  issueTokenPair,
  revokeToken,
  rotateRefreshToken,
  verifyAccessToken,
  verifyRefreshToken,
  type TokenPayload,
} from './token.service';

const JWT_SECRET = 'unit-test-access-secret';
const REFRESH_SECRET = 'unit-test-refresh-secret';

interface DecodedToken extends TokenPayload {
  iat: number;
  exp: number;
}

function decode(token: string): DecodedToken {
  return jwt.decode(token) as DecodedToken;
}

function makeRedis() {
  return {
    get: vi.fn(async (_key: string): Promise<string | null> => null),
    set: vi.fn(async (_key: string, _value: string, _mode?: string, _ttl?: number) => 'OK'),
  };
}

describe('token.service', () => {
  const originalEnv = { JWT_SECRET: process.env.JWT_SECRET, JWT_REFRESH_SECRET: process.env.JWT_REFRESH_SECRET };
  let redis: ReturnType<typeof makeRedis>;

  beforeEach(() => {
    process.env.JWT_SECRET = JWT_SECRET;
    process.env.JWT_REFRESH_SECRET = REFRESH_SECRET;
    redis = makeRedis();
    __setRedisClient(redis);
  });

  afterEach(() => {
    __setRedisClient(null);
    vi.useRealTimers();
    for (const [key, value] of Object.entries(originalEnv)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  });

  describe('issueTokenPair', () => {
    it('issues an access token with a 15 minute TTL', () => {
      const { accessToken } = issueTokenPair('user-1');
      const decoded = decode(accessToken);

      expect(decoded.sub).toBe('user-1');
      expect(decoded.type).toBe('access');
      expect(decoded.jti).toMatch(/^[0-9a-f-]{36}$/);
      expect(decoded.exp - decoded.iat).toBe(15 * 60);
    });

    it('issues a refresh token with a 7 day TTL', () => {
      const { refreshToken } = issueTokenPair('user-1');
      const decoded = decode(refreshToken);

      expect(decoded.sub).toBe('user-1');
      expect(decoded.type).toBe('refresh');
      expect(decoded.exp - decoded.iat).toBe(7 * 24 * 60 * 60);
    });

    it('uses a unique jti per token', () => {
      const first = issueTokenPair('user-1');
      const second = issueTokenPair('user-1');

      expect(decode(first.accessToken).jti).not.toBe(decode(second.accessToken).jti);
      expect(decode(first.refreshToken).jti).not.toBe(decode(second.refreshToken).jti);
    });

    it('throws when JWT_SECRET is missing', () => {
      delete process.env.JWT_SECRET;

      expect(() => issueTokenPair('user-1')).toThrow('JWT_SECRET is not configured');
    });

    it('falls back to JWT_SECRET for refresh tokens when JWT_REFRESH_SECRET is unset', () => {
      delete process.env.JWT_REFRESH_SECRET;
      const { refreshToken } = issueTokenPair('user-1');

      expect(verifyRefreshToken(refreshToken).sub).toBe('user-1');
      expect(() => jwt.verify(refreshToken, REFRESH_SECRET)).toThrow();
    });
  });

  describe('verifyAccessToken', () => {
    it('returns the payload of a valid access token', () => {
      const { accessToken } = issueTokenPair('user-1');
      const payload = verifyAccessToken(accessToken);

      expect(payload).toEqual(expect.objectContaining({ sub: 'user-1', type: 'access' }));
    });

    it('rejects a refresh token', () => {
      const token = jwt.sign({ sub: 'user-1', jti: 'x', type: 'refresh' }, JWT_SECRET);

      expect(() => verifyAccessToken(token)).toThrow('Invalid token type');
    });

    it('rejects a token signed with another secret', () => {
      const token = jwt.sign({ sub: 'user-1', jti: 'x', type: 'access' }, 'wrong-secret');

      expect(() => verifyAccessToken(token)).toThrow();
    });

    it('rejects an expired token', () => {
      const token = jwt.sign({ sub: 'user-1', jti: 'x', type: 'access' }, JWT_SECRET, { expiresIn: -1 });

      expect(() => verifyAccessToken(token)).toThrow(/jwt expired/);
    });
  });

  describe('verifyRefreshToken', () => {
    it('returns the payload of a valid refresh token', () => {
      const { refreshToken } = issueTokenPair('user-1');
      const payload = verifyRefreshToken(refreshToken);

      expect(payload).toEqual(expect.objectContaining({ sub: 'user-1', type: 'refresh' }));
    });

    it('rejects an access token', () => {
      const token = jwt.sign({ sub: 'user-1', jti: 'x', type: 'access' }, REFRESH_SECRET);

      expect(() => verifyRefreshToken(token)).toThrow('Invalid token type');
    });

    it('rejects a token signed with the access secret when a refresh secret exists', () => {
      const token = jwt.sign({ sub: 'user-1', jti: 'x', type: 'refresh' }, JWT_SECRET);

      expect(() => verifyRefreshToken(token)).toThrow();
    });
  });

  describe('revokeToken', () => {
    const payload = (exp: number | undefined, jti = 'jti-1'): TokenPayload => ({ sub: 'user-1', jti, type: 'access', exp });

    it('stores the jti until the token expires', async () => {
      vi.useFakeTimers();
      vi.setSystemTime(new Date('2026-01-01T00:00:00.000Z'));
      const nowSeconds = Math.floor(Date.now() / 1000);

      await revokeToken(payload(nowSeconds + 120));

      expect(redis.set).toHaveBeenCalledWith('jwt:revoked:jti-1', '1', 'EX', 120);
    });

    it('does nothing for an already expired token', async () => {
      const nowSeconds = Math.floor(Date.now() / 1000);

      await revokeToken(payload(nowSeconds - 1));

      expect(redis.set).not.toHaveBeenCalled();
    });

    it('does nothing when the token has no expiry', async () => {
      await revokeToken(payload(undefined));

      expect(redis.set).not.toHaveBeenCalled();
    });

    it('does nothing when Redis is not configured and the token is expired', async () => {
      __setRedisClient(null);
      const nowSeconds = Math.floor(Date.now() / 1000);

      await expect(revokeToken(payload(nowSeconds))).resolves.toBeUndefined();
    });
  });

  describe('isTokenRevoked', () => {
    it('returns true when the jti is present in Redis', async () => {
      redis.get.mockResolvedValueOnce('1');

      await expect(isTokenRevoked('jti-1')).resolves.toBe(true);
      expect(redis.get).toHaveBeenCalledWith('jwt:revoked:jti-1');
    });

    it('returns false when the jti is absent', async () => {
      redis.get.mockResolvedValueOnce(null);

      await expect(isTokenRevoked('jti-1')).resolves.toBe(false);
    });
  });

  describe('rotateRefreshToken', () => {
    it('revokes the presented refresh token and issues a new pair', async () => {
      const { refreshToken } = issueTokenPair('user-1');
      const oldPayload = decode(refreshToken);

      const pair = await rotateRefreshToken(refreshToken);

      expect(redis.set).toHaveBeenCalledWith(
        `jwt:revoked:${oldPayload.jti}`,
        '1',
        'EX',
        expect.any(Number),
      );
      expect(decode(pair.accessToken).sub).toBe('user-1');
      expect(decode(pair.refreshToken).sub).toBe('user-1');
      expect(decode(pair.refreshToken).jti).not.toBe(oldPayload.jti);
    });

    it('rejects an already revoked refresh token without issuing a new pair', async () => {
      const { refreshToken } = issueTokenPair('user-1');
      redis.get.mockResolvedValueOnce('1');

      await expect(rotateRefreshToken(refreshToken)).rejects.toThrow('Refresh token has been revoked');
      expect(redis.set).not.toHaveBeenCalled();
    });

    it('rejects an invalid refresh token', async () => {
      await expect(rotateRefreshToken('not-a-jwt')).rejects.toThrow();
      expect(redis.get).not.toHaveBeenCalled();
    });
  });
});
