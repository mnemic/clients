# A guide whose PowerShell block is not its shell block's twin

The PowerShell block after the shell block that creates the project names another project, so a reader in PowerShell would run other commands than the page shows in bash, and the guide fails before anything runs.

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

In PowerShell:

```powershell
composer init `
  --no-interaction `
  --name example/other
composer require mnemic/client
```

## A program

```php title="app.php"
<?php

declare(strict_types=1);

require __DIR__ . '/vendor/autoload.php';

echo "never run\n";
```

```shell
php app.php
```

It prints:

```text
never run
```

## Pages
