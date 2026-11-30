# A page that reads the file the first page wrote

```php title="second.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo is_file('first.txt') ? (string) file_get_contents('first.txt') : "no first.txt\n";
```

```shell
php second.php
```

It prints:

```text
the first page's
```
