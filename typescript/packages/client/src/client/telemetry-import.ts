// SPDX-License-Identifier: Apache-2.0
// Finding @opentelemetry/api where it is installed. Only the entry for Node.js, Bun and Deno uses it: a Workers module graph
// takes no import its name is computed for, so the Workers entry takes the API from the options alone.

/** Imports the API package by a name no bundler resolves, so a bundle without it builds and runs without telemetry. */
export function importOpenTelemetryApi(): Promise<unknown> {
  const specifier = ['@opentelemetry', 'api'].join('/');
  return import(/* @vite-ignore */ specifier);
}
