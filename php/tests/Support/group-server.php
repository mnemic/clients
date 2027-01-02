<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

// Plays servers of one group in a process of its own, so that a test can stop it by a signal: `php group-server.php SERVERS`,
// where SERVERS holds them by letter as JSON, as `servers` of a scenario of groups.json does. It prints their ports as JSON.
// To each line of its standard input it answers how many connections are open, and it ends when that ends.

use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\ScriptedGroup;

require \dirname(__DIR__, 2) . '/vendor/autoload.php';

/** @var array{string, string} $argv */
$group = new ScriptedGroup(Kit::load('groups.json'), ['servers' => json_decode($argv[1], true, 16, \JSON_THROW_ON_ERROR)], true);
fwrite(\STDOUT, json_encode(array_map(static fn($server): int => $server->port, $group->servers), \JSON_THROW_ON_ERROR) . "\n");

while (true) {
    $group->tick();
    $read = [\STDIN, ...$group->streams()];
    $write = $except = [];
    if (stream_select($read, $write, $except, 0, 5_000) === 0 || !\in_array(\STDIN, $read, true)) {
        continue;
    }
    if (fgets(\STDIN) === false) {
        $group->close();
        exit(0);
    }
    $group->tick();
    fwrite(\STDOUT, $group->open() . "\n");
}
