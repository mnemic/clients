# A guide whose two programs share a file

The listed page writes a program into the file the README's program is, with other content, so in the reader's one project it would replace the README's, and the guide fails before anything runs.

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

echo "the README's\n";
```

```shell
php app.php
```

It prints:

```text
the README's
```

## Pages

- [Listed](listed.md): a page whose program is in the README's program's file.
