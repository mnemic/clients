# A guide whose page cuts a version's validity

The guide test creates the project from the commands of "Install", writes each titled block into it, runs each `php` line's program with `MNEMIC_URL` set, and compares what it printed on standard output, never on standard error, with the output block, where `<n>` stands for a number and a line of `...` for any number of lines. A fence's words after its language, such as `generated`, are read and ignored.

## Install

```shell
composer require mnemic/client
```

In an empty folder, create the project first:

```bash
composer init \
  --no-interaction \
  --name example/fixture
composer require mnemic/client
```

A PowerShell block after a shell block is its twin, which shows the same commands, each line continued with a backtick, and runs in its place:

```powershell
composer init `
  --no-interaction `
  --name example/fixture
composer require mnemic/client
```

## The examples' collections

The program runs the fixtures' sample database, whose catalog the test then compares with the one the sample's script makes in a database of its own:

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
    'CREATE COLLECTION [Fixture].[Rates] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Rate] INT32 NOT NULL)',
    'COMMIT MIGRATION',
    "INSERT INTO [Fixture].[Rates] (([Id]: 1, [Rate]: 5) VALID FROM '2026-01-01T00:00:00Z')",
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
foreach ($fixture->query('FROM [Fixture].[Notes] ORDER BY [Id] SELECT [Text]') as $note) {
    echo $note['Text'], "\n";
}
$fixture->close();
```

```shell
php collections.php
```

It prints:

```text
first
second
```

## A first program

A titled block of another language is written into the project too:

```json title="config/settings.json" generated
{"greeting": "hello"}
```

```php title="app.php"
<?php

declare(strict_types=1);

use Mnemic\ConnectionUrl;

require __DIR__ . '/vendor/autoload.php';

$manifest = json_decode((string) file_get_contents('composer.json'), true, flags: \JSON_THROW_ON_ERROR);
$settings = json_decode((string) file_get_contents('config/settings.json'), true, flags: \JSON_THROW_ON_ERROR);
echo 'name: ', $manifest['name'], ', ', $settings['greeting'], "\n";
$url = ConnectionUrl::parse((string) getenv('MNEMIC_URL'));
printf("MNEMIC_URL: tcps %s, fingerprint %s   \n", var_export($url->tls, true), var_export($url->fingerprint !== null, true));
fwrite(\STDERR, "Standard error is the program's own.\n");
echo 'parsed ', ConnectionUrl::parse('tcps://app:app-password@db.example.com:5150/shop')->host, "\n";
echo "a line the block leaves out\n";
echo "another\n";
echo "done in 3 steps\n";
```

Run it with `php`:

```shell
php app.php
```

It prints:

```text
name: example/fixture, hello
MNEMIC_URL: tcps true, fingerprint true
parsed db.example.com
...
done in <n> steps
```

The code generator's lines run too, and so does a command a block continues over several lines:

```shell
vendor/bin/mnemic-codegen \
  --help
```

It prints:

```text
Usage: mnemic-codegen --url <tcps://user:password@host:port/database> --out <folder> [options]
...
```

A block the reader runs elsewhere is shown and never run:

```shell no-run
mnemic-shell -c "LIST DATABASE"
```

A statement shown, never run:

```sql
FROM [Shop].[Products] SELECT [Sku]
```

## Pages

- [Listed](listed.md): a page whose program calls off a scheduled rate and leaves the current one ending in 2099.
