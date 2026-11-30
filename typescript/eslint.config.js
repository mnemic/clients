// SPDX-License-Identifier: Apache-2.0
import js from '@eslint/js';
import globals from 'globals';
import tseslint from 'typescript-eslint';

const SPDX = '// SPDX-License-Identifier: Apache-2.0';

/** A local rule: every source file starts with the repository's SPDX licence line. */
const spdxHeader = {
  meta: {
    type: 'problem',
    docs: { description: `Require "${SPDX}" as the first line.` },
    messages: { missing: `The file must start with "${SPDX}".` },
    schema: [],
  },
  create(context) {
    return {
      Program() {
        const text = context.sourceCode.getText();
        const firstLine = text.replace(/^#!.*\r?\n/u, '').split(/\r?\n/u, 1)[0];
        if (firstLine !== SPDX) {
          context.report({ loc: { line: 1, column: 0 }, messageId: 'missing' });
        }
      },
    };
  },
};

export default tseslint.config(
  {
    ignores: ['**/dist/**', '**/node_modules/**', '**/coverage/**', 'packages/codegen/test/golden/**'],
  },
  js.configs.recommended,
  ...tseslint.configs.strictTypeChecked,
  ...tseslint.configs.stylisticTypeChecked,
  {
    languageOptions: {
      parserOptions: {
        projectService: { allowDefaultProject: ['eslint.config.js'] },
        tsconfigRootDir: import.meta.dirname,
      },
    },
    plugins: { local: { rules: { 'spdx-header': spdxHeader } } },
    rules: {
      curly: ['error', 'all'],
      eqeqeq: ['error', 'always'],
      'local/spdx-header': 'error',
      'no-console': 'error',
      '@typescript-eslint/explicit-module-boundary-types': 'error',
      '@typescript-eslint/consistent-type-imports': 'error',
      '@typescript-eslint/switch-exhaustiveness-check': ['error', { considerDefaultExhaustiveForUnions: true }],
      '@typescript-eslint/restrict-template-expressions': ['error', { allowNumber: true }],
      '@typescript-eslint/no-unnecessary-condition': ['error', { allowConstantLoopConditions: true }],
    },
  },
  {
    // The protocol core and the value types perform no I/O, own no timers and read no process state.
    files: ['packages/*/src/protocol/**/*.ts', 'packages/*/src/values/**/*.ts'],
    rules: {
      'no-restricted-imports': [
        'error',
        { patterns: [{ group: ['node:*', '../transport/*', '../client/*'], message: 'The protocol core and the values perform no I/O.' }] },
      ],
      'no-restricted-globals': [
        'error',
        ...[
          'setTimeout',
          'setInterval',
          'setImmediate',
          'clearTimeout',
          'clearInterval',
          'queueMicrotask',
          'process',
          'Buffer',
          'performance',
          'fetch',
          'console',
        ].map((name) => ({
          name,
          message: 'The protocol core and the values perform no I/O and own no timers.',
        })),
      ],
      'no-restricted-properties': [
        'error',
        { object: 'Date', property: 'now', message: 'The protocol core reads no clock.' },
        { object: 'Math', property: 'random', message: 'The protocol core is deterministic.' },
      ],
    },
  },
  {
    // MQL text has one scanner, src/client/brackets.ts, which every reader of it goes through, the code generator's included: a
    // second one that finds comments itself is the shape of the bug that ends a line comment at LF alone or nests block comments
    // differently.
    files: ['packages/client/src/**/*.ts', 'packages/client/test/support/**/*.ts', 'packages/codegen/src/**/*.ts'],
    ignores: ['packages/client/src/client/brackets.ts'],
    rules: {
      'no-restricted-syntax': [
        'error',
        ...[
          "LogicalExpression[operator='&&'][left.right.value='-'][right.right.value='-']",
          "LogicalExpression[operator='&&'][left.right.value='/'][right.right.value='*']",
          "LogicalExpression[operator='&&'][left.right.value='*'][right.right.value='/']",
          'Literal[value=/^(--|\\/\\*|\\*\\/)$/]',
          'Literal[regex.pattern=/--|\\\\\\/\\\\\\*|\\\\\\*\\\\\\//]',
        ].map((selector) => ({
          selector,
          message:
            'Read MQL text through the scanner of src/client/brackets.ts (tokensOf, scanTokens, leadingWord), never one of your own.',
        })),
      ],
    },
  },
  {
    files: ['**/*.js'],
    ...tseslint.configs.disableTypeChecked,
  },
  {
    // The Worker that runs the Workers entry inside workerd for the tests.
    files: ['packages/*/test/workers/**/*.js'],
    languageOptions: { globals: globals.serviceworker },
    rules: { '@typescript-eslint/explicit-module-boundary-types': 'off' },
  },
  {
    files: ['packages/*/test/**/*.ts'],
    rules: {
      '@typescript-eslint/no-non-null-assertion': 'off',
    },
  },
  {
    // Development scripts, run with Node.js, report what they wrote.
    files: ['packages/*/scripts/**/*.ts'],
    rules: { 'no-console': 'off' },
  },
);
