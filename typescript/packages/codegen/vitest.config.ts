// SPDX-License-Identifier: Apache-2.0
import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    // Deno's worker threads lack a call Vitest makes when it stops a worker; the client's setup file stands in for it.
    setupFiles: ['../client/test/support/deno-worker.ts'],
    include: ['test/unit/**/*.test.ts'],
    testTimeout: 60_000,
  },
});
