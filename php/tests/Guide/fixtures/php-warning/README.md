# A guide whose program causes a PHP warning

A program may write to standard error, but a warning, a notice or a deprecation PHP reports fails it, as it would fail a reader's.

## Install

```shell
composer require mnemic/client
```

In an empty folder, create the project first:

```shell
composer init \
  --no-interaction \
  --name example/fixture
composer require mnemic/client
```

## A program

```php title="app.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

$products = ['ELE-2001' => 'Aurora headphones'];
echo $products['CMP-1102'] ?? 'none', "\n";
echo $products['HOM-3002'], "\n";
```

```shell
php app.php
```

It prints:

```text
none
```

## Pages
