import { defineConfig } from 'vitest/config';
import { fileURLToPath, URL } from 'node:url';

function stub(path: string): string {
  return fileURLToPath(new URL(path, import.meta.url));
}

export default defineConfig({
  resolve: {
    alias: {
      // NestJS/TypeORM and the native-backed entities are not installed in the
      // legacy TypeScript workspace, so unit tests resolve lightweight stubs.
      '@nestjs/common': stub('./test/stubs/nestjs-common.ts'),
      '@nestjs/typeorm': stub('./test/stubs/nestjs-typeorm.ts'),
      typeorm: stub('./test/stubs/typeorm.ts'),
      '../entities/notification.entity': stub('./test/stubs/notification.entity.ts'),
      '../entities/dead-letter-notification.entity': stub('./test/stubs/dead-letter-notification.entity.ts'),
      './webhook.service': stub('./test/stubs/webhook.service.ts'),
    },
  },
  test: {
    environment: 'node',
    globals: true,
    include: ['src/**/*.test.ts'],
  },
});
