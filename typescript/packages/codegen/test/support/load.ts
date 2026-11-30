// SPDX-License-Identifier: Apache-2.0
// Generated code run as an application that imports it would run it, without writing it to a file first.
import ts from 'typescript';

/**
 * Runs generated code as JavaScript, its import of `@mnemic/client` answered by `client`, the client itself or a stand-in, and
 * returns what the module exports.
 */
export function loadGenerated(code: string, client: unknown): Record<string, unknown> {
  const { outputText } = ts.transpileModule(code, { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.CommonJS } });
  const module = { exports: {} as Record<string, unknown> };
  // The test runs the generated module's own code, as an application that imports it would.
  // eslint-disable-next-line @typescript-eslint/no-implied-eval
  const run = new Function('require', 'module', 'exports', outputText) as (require: (name: string) => unknown, ...rest: unknown[]) => void;
  run(
    (name) => {
      if (name !== '@mnemic/client') {
        throw new Error(`The generated module requires ${name}.`);
      }
      return client;
    },
    module,
    module.exports,
  );
  return module.exports;
}
