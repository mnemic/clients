# A guide whose output block is wrong

The program prints what its output block does not show, so the page fails.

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
console.log('ELE-2001: Aurora headphones');
console.log('CMP-1102: Ergonomic mouse');
```

It prints:

```text
ELE-2001: Aurora headphones
CMP-1101: Ergonomic mouse
```

## Pages
