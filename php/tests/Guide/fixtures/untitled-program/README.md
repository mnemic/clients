# A guide with a program that names no file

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

## A program

A reader saves a program under a name and runs it by that name, so a program without one fails:

```php
<?php

echo "untitled\n";
```

## Pages
