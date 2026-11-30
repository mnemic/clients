# A guide whose program connects with a literal URL

A program reads its connection from `MNEMIC_URL`, so one that writes its URL fails the page before anything runs.

## Install

```shell
npm install @mnemic/client
```

```shell
npm init -y
npm pkg set type=module
npm install @mnemic/client
```

## A first program

```ts
import { connect } from '@mnemic/client';

console.log('connecting');
await using db = await connect(
  'tcps://app:app-password@db.example.com:5150/shop',
);
```

It prints:

```text
connecting
```

## Pages
