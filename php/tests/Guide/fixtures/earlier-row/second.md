# A page that reads the row the first page wrote

```php title="second.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;

require __DIR__ . '/vendor/autoload.php';

$fixture = Connection::connect((string) getenv('MNEMIC_URL'));
$note = $fixture->query(
    'FROM [Fixture].[Notes]
    WHERE [Id] = 1
    SELECT [Text]',
)->toList()[0];
echo $note['Text'], "\n";
$fixture->close();
```

```shell
php second.php
```

It prints:

```text
the first page's
```
