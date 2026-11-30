# @mnemic/codegen

Generates TypeScript types and row decoders for a [Mnemic](https://mnemic.io) database's collections, enums and named types from its catalog, so the rows [`@mnemic/client`](https://www.npmjs.com/package/@mnemic/client) reads are typed by the schema that holds them. They are the same types an application usually writes itself with the client's `rowDecoder` ([your own types](https://github.com/mnemic/docs/blob/main/Clients/TypeScript/types.md)); the generator is for an application that would rather generate them.

```shell
npm install --save-dev @mnemic/codegen
npx mnemic-codegen --url tcps://app:app-password@db.example.com:5150/shop --out src/db.ts --collection [Shop].[Products]
```

It reads the catalog through MQL and writes one file, the same bytes for the same catalog, meant to be committed; `mnemic-codegen --check` exits with 1 when the file is missing or stale, so CI finds a migration the types have not caught up with. The generator also runs as functions: `readCatalog`, `generate` and `generateFromServer`.

[Code generation](https://github.com/mnemic/docs/blob/main/Clients/TypeScript/codegen.md) in the Mnemic manual's TypeScript guide covers what it writes and how to choose and keep it current.

The source is in [mnemic/clients](https://github.com/mnemic/clients), under the Apache License 2.0.
