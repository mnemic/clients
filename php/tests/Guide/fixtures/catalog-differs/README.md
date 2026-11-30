# A guide whose database is not the sample

The README's collections program makes a collection the sample database's script does not, so the catalog comparison fails at the collections section, after the program printed what its block shows.

## Install

```shell
composer require mnemic/client
```

In an empty folder, create the project first:

```shell
composer init \
  --no-interaction \
  --name example/fixture
composer require mnemic/client
```

## The examples' collections

```php title="collections.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;

require __DIR__ . '/vendor/autoload.php';

$statements = [
    'BEGIN MIGRATION 0',
    <<<'MQL'
        CREATE COLLECTION [Fixture].[Notes] WITH SCHEMA (
          [Id] INT32 PRIMARY KEY,
          [Text] STRING NOT NULL
        )
        MQL,
    'CREATE COLLECTION [Fixture].[Extra] WITH SCHEMA ([Id] INT32 PRIMARY KEY)',
    'COMMIT MIGRATION',
    <<<'MQL'
        INSERT INTO [Fixture].[Notes] (
          ([Id]: 1, [Text]: 'first'),
          ([Id]: 2, [Text]: 'second')
        )
        MQL,
];

$fixture = Connection::connect((string) getenv('MNEMIC_URL'));
foreach ($statements as $statement) {
    $fixture->execute($statement);
}
echo count($fixture->query('FROM [Fixture].[Notes] SELECT [Id]')->toList()), " notes\n";
$fixture->close();
```

```shell
php collections.php
```

It prints:

```text
2 notes
```

## A first program

```php title="first.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "never reached\n";
```

```shell
php first.php
```

It prints:

```text
never reached
```

## Pages
