# A listed page

Its first section migrates the README's database, which only a page's closing section, the last that holds a program, may.

## A migration

```php title="migrates.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;

require __DIR__ . '/vendor/autoload.php';

$fixture = Connection::connect((string) getenv('MNEMIC_URL'));
$fixture->execute('BEGIN MIGRATION 1');
$fixture->execute('ALTER COLLECTION [Fixture].[Notes] ADD FIELD [Mood] STRING');
$fixture->execute('COMMIT MIGRATION');
echo "migrated\n";
$fixture->close();
```

```shell
php migrates.php
```

It prints:

```text
migrated
```

## The closing section

```php title="closing.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;

require __DIR__ . '/vendor/autoload.php';

$fixture = Connection::connect((string) getenv('MNEMIC_URL'));
foreach ($fixture->query('FROM [Fixture].[Notes] ORDER BY [Id] SELECT [Id]') as $note) {
    echo $note['Id'], "\n";
}
$fixture->close();
```

```shell
php closing.php
```

It prints:

```text
1
2
```
