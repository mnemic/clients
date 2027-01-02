<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

// Refuses a vendor/ folder that holds a package Composer unpacked from an archive: `php scripts/check-sources.php [installed.json]`,
// which Composer runs after each install and update (composer.json). The archives composer.lock names have no checksum, and
// Composer falls back to one, with a warning alone, when a package's repository cannot be cloned; a clone is checked by git,
// against the hash of the locked commit. PHPStan has no repository on Packagist: AGENTS.md says how its archive is checked.

$path = $argv[1] ?? dirname(__DIR__) . '/vendor/composer/installed.json';
if (!is_file($path)) {
    // Nothing is installed, as after `composer update --no-install`.
    exit(0);
}
/** @var array{packages: list<array{name: string, installation-source?: string}>} $installed */
$installed = json_decode((string) file_get_contents($path), true, 64, JSON_THROW_ON_ERROR);
$unchecked = [];
foreach ($installed['packages'] as $package) {
    if (($package['installation-source'] ?? null) !== 'source' && $package['name'] !== 'phpstan/phpstan') {
        $unchecked[] = $package['name'];
    }
}
if ($unchecked !== []) {
    fwrite(STDERR, 'Installed from an archive nothing checked, not from its repository: ' . implode(', ', $unchecked) . ".\nDelete vendor/ and install again with `composer install`, which takes each package from its repository.\n");
    exit(1);
}
