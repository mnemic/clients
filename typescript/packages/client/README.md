# @mnemic/client

The TypeScript client for [Mnemic](https://mnemic.io): it sends MQL to a Mnemic server over Mnemic's wire protocol from Node.js 22.12 or later, Bun, Deno and Cloudflare Workers, and reads the answers as exact JavaScript values. It has no dependencies.

```shell
npm install @mnemic/client
```

Deno can also take it from JSR as `@mnemic/client`, and a Cloudflare Workers bundle picks the build that connects through Workers' own sockets.

```ts
import { createClient, mql } from '@mnemic/client';

await using shop = createClient('tcps://app:app-password@db.example.com:5150/shop');

await shop.execute(mql`INSERT INTO [Shop].[Products] ([Sku]: ${'HOM-3001'}, [Name]: ${'Pour-over coffee set'}, [Price]: 540, [Stock]: 8)`);

for await (const product of shop.query('FROM [Shop].[Products] WHERE [Price] < @limit ORDER BY [Name]', { limit: 3000 })) {
  console.log(`${String(product['Sku'])}: ${String(product['Name'])}, ${String(product['Price'])}`);
}
```

The [TypeScript guide](https://github.com/mnemic/docs/blob/main/Clients/TypeScript/README.md) in the Mnemic manual covers connecting, queries, reading rows into types of the application's own with `rowDecoder` ([your own types](https://github.com/mnemic/docs/blob/main/Clients/TypeScript/types.md)), values, transactions and batches, temporal collections, the pool, several servers that hold the same data ([several servers](https://github.com/mnemic/docs/blob/main/Clients/TypeScript/several-servers.md)), cancellation, subscriptions and telemetry, and [`@mnemic/codegen`](https://www.npmjs.com/package/@mnemic/codegen), an optional tool that writes the same types from a database's catalog.

The source is in [mnemic/clients](https://github.com/mnemic/clients), under the Apache License 2.0.
