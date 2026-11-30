# A listed page

Its program schedules a rate for 2099 and calls it off without giving the rate before it back its open end, so the current rate now ends in 2099, which the guide test refuses:

```php title="cuts.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;

require __DIR__ . '/vendor/autoload.php';

$fixture = Connection::connect((string) getenv('MNEMIC_URL'));
$fixture->execute(<<<'MQL'
    UPDATE [Fixture].[Rates]
    SET ([Rate]: 6)
    WHERE [Id] = 1
    VALID FROM '2099-01-01T00:00:00Z'
    MQL);
$fixture->execute(<<<'MQL'
    CANCEL VERSION AT '2099-01-01T00:00:00Z' FROM [Fixture].[Rates]
    WHERE [Id] = 1
    MQL);
echo "called off, the rate ending in 2099\n";
$fixture->close();
```

```shell
php cuts.php
```

It prints:

```text
called off, the rate ending in 2099
```
