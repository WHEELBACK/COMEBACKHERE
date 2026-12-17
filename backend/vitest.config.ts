import { defineConfig } from 'vitest/config';
import { fileURLToPath, URL } from 'node:url';

export default defineConfig({
  resolve: {
    alias: {
      // Redis is not available in the legacy TypeScript workspace; tests inject
      // an in-memory client through this stub.
      '../db/redis': fileURLToPath(new URL('./test/stubs/redis.ts', import.meta.url)),
    },
  },
  test: {
    environment: 'node',
    globals: true,
    include: ['src/**/*.test.ts'],
  },
});
