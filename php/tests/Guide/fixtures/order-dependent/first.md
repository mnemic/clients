# A page that prints what a later page changes

```php title="first.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo is_file('second.txt') ? "the second page ran\n" : "the second page has not run\n";
```

```shell
php first.php
```

It prints:

```text
the second page has not run
```
