# A listed page

Its program renames the second note and leaves it renamed, which the guide test refuses:

```php title="listed.php"
<?php

declare(strict_types=1);

use Mnemic\Connection;

require __DIR__ . '/vendor/autoload.php';

$fixture = Connection::connect((string) getenv('MNEMIC_URL'));
$fixture->execute("UPDATE [Fixture].[Notes] SET ([Text]: 'renamed') WHERE [Id] = 2");
echo "renamed\n";
$fixture->close();
```

```shell
php listed.php
```

It prints:

```text
renamed
```
