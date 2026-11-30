# A guide with a command the guide test does not run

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

echo "made\n";
```

```shell
mkdir data
php app.php
```

It prints:

```text
made
```

## Pages
