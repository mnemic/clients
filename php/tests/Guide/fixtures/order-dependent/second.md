# A page that leaves a file behind

```php title="second.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

file_put_contents('second.txt', "written\n");
echo "wrote second.txt\n";
```

```shell
php second.php
```

It prints:

```text
wrote second.txt
```
