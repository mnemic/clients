# A page that writes a file

```php title="first.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

file_put_contents('first.txt', "the first page's\n");
echo "wrote first.txt\n";
```

```shell
php first.php
```

It prints:

```text
wrote first.txt
```
