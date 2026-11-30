# A guide whose page's first program shows no output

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

echo "shown\n";
```

```shell
php app.php
```

It prints:

```text
shown
```

## Pages

- [Listed](listed.md): a page whose first program shows nothing it prints.
