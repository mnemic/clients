# A guide whose page prints what a later page changes

Every page prints what its blocks show when the guide runs once, in its order. Its first page prints whether the second page ran, so the page prints otherwise when it runs again after every page ran, and the guide fails there.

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

- [First](first.md): a page that prints whether the second page ran.
- [Second](second.md): a page that leaves a file behind.
