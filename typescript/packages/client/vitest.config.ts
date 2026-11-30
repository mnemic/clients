// SPDX-License-Identifier: Apache-2.0
import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    setupFiles: ['test/support/deno-worker.ts'],
    include: ['test/unit/**/*.test.ts', 'test/kit/**/*.test.ts', 'test/fuzz/**/*.test.ts'],
    testTimeout: 60_000,
  },
});
