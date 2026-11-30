# A listed page

A page adds a package with Composer, as the reader does:

```shell
composer require psr/log
```

```php title="listed.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo (new Psr\Log\NullLogger()) instanceof Psr\Log\LoggerInterface ? "listed, with psr/log\n" : "listed\n";
echo is_file('app.php') ? "in the README's project\n" : "in a project of its own\n";
```

```shell
php listed.php
```

It prints:

```text
listed, with psr/log
in the README's project
```
