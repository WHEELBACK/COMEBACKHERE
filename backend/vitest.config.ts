import { defineConfig } from 'vitest/config';
import { fileURLToPath, URL } from 'node:url';

const stub = (path: string) => fileURLToPath(new URL(path, import.meta.url));

export default defineConfig({
  resolve: {
    alias: {
      // Redis is not available in the legacy TypeScript workspace; tests inject
      // an in-memory client through this stub.
      '../db/redis': stub('./test/stubs/redis.ts'),
      '@nestjs/common': stub('./test/stubs/nestjs-common.ts'),
      '@nestjs/typeorm': stub('./test/stubs/nestjs-typeorm.ts'),
      'typeorm': stub('./test/stubs/typeorm.ts'),
      // The service imports these through '../entities/...' and
      // './webhook.service'; the exact specifiers are what the alias matches.
      '../entities/notification.entity': stub('./test/stubs/notification.entity.ts'),
      '../entities/dead-letter-notification.entity': stub('./test/stubs/dead-letter-notification.entity.ts'),
      './webhook.service': stub('./test/stubs/webhook.service.ts'),
      'argon2': stub('./test/stubs/argon2.ts'),
    },
  },
  test: {
    environment: 'node',
    globals: true,
    include: ['src/**/*.test.ts'],
  },
});
