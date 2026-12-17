import { defineConfig } from 'vitest/config';
import { fileURLToPath, URL } from 'node:url';

export default defineConfig({
  resolve: {
    alias: {
      // Argon2 is a native dependency that is not needed for unit tests.
      // A deterministic in-memory stand-in keeps the API-key tests hermetic.
      argon2: fileURLToPath(new URL('./test/stubs/argon2.ts', import.meta.url)),
    },
  },
  test: {
    environment: 'node',
    globals: true,
    include: ['src/**/*.test.ts'],
  },
});
