# A guide whose collections come after its first program

The README's collections section stands below its first program's, whose program would then run before the collections exist, and the guide fails before anything runs.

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

## A first program

```php title="first.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "first\n";
```

```shell
php first.php
```

It prints:

```text
first
```

## The examples' collections

```php title="collections.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "collections\n";
```

```shell
php collections.php
```

It prints:

```text
collections
```

## Pages
