# A guide with a program that connects with a literal URL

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

A program reads its URL from `MNEMIC_URL`: a reader's server answers no URL the page writes. Reading one with `ConnectionUrl::parse` is allowed, connecting with one is not:

```php title="app.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;
use Mnemic\ConnectionUrl;

require __DIR__ . '/vendor/autoload.php';

echo ConnectionUrl::parse('tcps://app:app-password@db.example.com:5150/shop')->host, "\n";
$shop = Connection::connect(
    'tcps://app:app-password@db.example.com:5150/shop',
);
```

```shell
php app.php
```

It prints:

```text
db.example.com
```

## Pages
