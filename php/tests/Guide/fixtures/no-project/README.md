# A guide whose Install section creates no project

## Install

```shell
composer require mnemic/client
```

## A program

```php title="app.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "in no project\n";
```

```shell
php app.php
```

It prints:

```text
in no project
```

## Pages
