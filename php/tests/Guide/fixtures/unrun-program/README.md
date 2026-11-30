# A guide with a program no command runs

The README shows a second program, but no shell line runs it, so it would never run in the guide test, and the guide fails before anything runs.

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

echo "run\n";
```

```shell
php app.php
```

It prints:

```text
run
```

```php title="unrun.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "never run\n";
```

## Pages
