<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen\Internal;

/**
 * The PHP namespace Composer's PSR-4 autoloading gives a folder: the nearest composer.json in the folder or above it,
 * and the longest of its `autoload` and `autoload-dev` PSR-4 folders the folder lies in, whose namespace prefix and the
 * folders below it, joined by `\`, are the namespace.
 *
 * @internal
 */
final class Psr4
{
    private function __construct() {}

    /** The namespace of a folder, which need not exist yet, or null when no PSR-4 folder holds it. */
    public static function namespaceOf(string $folder): ?string
    {
        $target = self::normalized(self::absolute($folder));
        for ($directory = $target; $directory !== null; $directory = self::parent($directory)) {
            $manifest = rtrim($directory, '/') . '/composer.json';
            if (is_file($manifest)) {
                return self::fromManifest($manifest, $directory, $target);
            }
        }
        return null;
    }

    /** The folder a normalized path lies in, or null for a root. */
    private static function parent(string $path): ?string
    {
        $at = strrpos($path, '/');
        if ($at === false || $at === \strlen($path) - 1) {
            return null;
        }
        $parent = substr($path, 0, $at);
        return $parent === '' || str_ends_with($parent, ':') ? $parent . '/' : $parent;
    }

    private static function fromManifest(string $manifest, string $root, string $target): ?string
    {
        $text = @file_get_contents($manifest);
        $data = \is_string($text) ? json_decode($text, true) : null;
        if (!\is_array($data)) {
            return null;
        }
        $best = null;
        $bestLength = -1;
        foreach (['autoload', 'autoload-dev'] as $section) {
            $autoload = $data[$section] ?? null;
            $psr4 = \is_array($autoload) ? ($autoload['psr-4'] ?? null) : null;
            if (!\is_array($psr4)) {
                continue;
            }
            foreach ($psr4 as $prefix => $paths) {
                foreach (\is_array($paths) ? $paths : [$paths] as $path) {
                    if (!\is_string($path)) {
                        continue;
                    }
                    $base = rtrim(self::normalized($root . '/' . $path), '/');
                    $relative = self::below($target, $base);
                    if ($relative === null || \strlen($base) <= $bestLength) {
                        continue;
                    }
                    $segments = array_filter([rtrim((string) $prefix, '\\'), ...($relative === '' ? [] : explode('/', $relative))], static fn(string $segment): bool => $segment !== '');
                    $best = implode('\\', $segments);
                    $bestLength = \strlen($base);
                }
            }
        }
        return $best;
    }

    /** The path of `$target` below `$base`, empty for `$base` itself, or null when it lies elsewhere. */
    private static function below(string $target, string $base): ?string
    {
        $windows = \PHP_OS_FAMILY === 'Windows';
        $same = static fn(string $left, string $right): bool => $windows ? strtolower($left) === strtolower($right) : $left === $right;
        if ($same($target, $base)) {
            return '';
        }
        $prefix = $base . '/';
        if (\strlen($target) > \strlen($prefix) && $same(substr($target, 0, \strlen($prefix)), $prefix)) {
            return substr($target, \strlen($prefix));
        }
        return null;
    }

    private static function absolute(string $path): string
    {
        $path = str_replace('\\', '/', $path);
        if (str_starts_with($path, '/') || preg_match('#\A[A-Za-z]:/#', $path) === 1) {
            return $path;
        }
        $working = getcwd();
        return str_replace('\\', '/', $working === false ? '.' : $working) . '/' . $path;
    }

    /** A path with `/` separators and its `.` and `..` segments resolved by their text. */
    private static function normalized(string $path): string
    {
        $path = str_replace('\\', '/', $path);
        $root = '';
        if (preg_match('#\A(?:[A-Za-z]:)?/#', $path, $match) === 1) {
            $root = $match[0];
            $path = substr($path, \strlen($root));
        }
        $segments = [];
        foreach (explode('/', $path) as $segment) {
            if ($segment === '' || $segment === '.') {
                continue;
            }
            if ($segment === '..') {
                array_pop($segments);
                continue;
            }
            $segments[] = $segment;
        }
        return $root . implode('/', $segments);
    }
}
