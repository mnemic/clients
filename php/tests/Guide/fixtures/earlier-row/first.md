# A page that writes a row

The program makes its collection on a database that has none, so it runs again on the same one.

```php title="first.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;

require __DIR__ . '/vendor/autoload.php';

$fixture = Connection::connect((string) getenv('MNEMIC_URL'));
if ($fixture->schemaLevel() === 0) {
    $fixture->execute('BEGIN MIGRATION 0');
    $fixture->execute(
        'CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA (
          [Id] INT32 PRIMARY KEY,
          [Text] STRING NOT NULL
        )',
    );
    $fixture->execute('COMMIT MIGRATION');
}
$fixture->execute(
    "INSERT INTO [Fixture].[Notes] ([Id]: 1, [Text]: 'the first page''s')
    ON CONFLICT DO NOTHING",
);
echo "wrote a note\n";
$fixture->close();
```

```shell
php first.php
```

It prints:

```text
wrote a note
```
