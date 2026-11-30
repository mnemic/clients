// SPDX-License-Identifier: Apache-2.0
// Deno's node:worker_threads has no MessagePort.removeAllListeners, which Vitest's thread pool calls on a worker it stops, after
// the worker's tests ran: the throw surfaces as an unhandled rejection that fails a green run whenever it is reported before the
// worker ends. A worker that stops keeps no listener worth removing, so under Deno the call removes nothing.
import { parentPort } from 'node:worker_threads';

if ('Deno' in globalThis && parentPort !== null) {
  const port = parentPort;
  port.removeAllListeners = () => port;
}
