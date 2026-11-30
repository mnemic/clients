# A page whose first program shows no output

```php title="first.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "unshown\n";
```

```shell
php first.php
```

A later program's output is no lead example's:

```php title="second.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "shown\n";
```

```shell
php second.php
```

It prints:

```text
shown
```
