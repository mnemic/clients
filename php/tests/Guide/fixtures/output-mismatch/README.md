# A guide whose output block is wrong

The program prints what its output block does not show, so the page fails.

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

echo "ELE-2001: Aurora headphones\n";
echo "CMP-1102: Ergonomic mouse\n";
```

```shell
php app.php
```

It prints:

```text
ELE-2001: Aurora headphones
CMP-1101: Ergonomic mouse
```

## Pages
