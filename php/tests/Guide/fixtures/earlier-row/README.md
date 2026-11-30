# A guide whose page needs a row an earlier page wrote

Every page prints what its blocks show when the guide runs in its order, and again once every page ran. Its second page reads the row the first page's program writes, so it fails on a database the README alone made, and the guide fails there.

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

echo "the same every time\n";
```

```shell
php app.php
```

It prints:

```text
the same every time
```

## Pages

- [First](first.md): a page that writes a row.
- [Second](second.md): a page that reads the row the first page wrote.
