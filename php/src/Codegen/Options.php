<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Codegen\Internal\Names;
use Mnemic\Codegen\Internal\NameTable;
use Mnemic\Exception\ValueException;

/**
 * What to generate: the PHP namespace of the classes, and the catalog's namespaces and collections to generate,
 * without which every collection outside `[Mnemic]` is; either way the enums and named types they use come too.
 */
final readonly class Options
{
    /**
     * @param string       $phpNamespace the PHP namespace the classes are declared in, such as `App\Shop`
     * @param list<string> $namespaces   the catalog's namespaces to generate, each with its collections, enums and named types
     * @param list<string> $collections  the collections to generate, each as MQL writes it, `[Namespace].[Name]`
     */
    public function __construct(
        public string $phpNamespace,
        public array $namespaces = [],
        public array $collections = [],
    ) {
        if (!self::isPhpNamespace($phpNamespace)) {
            throw new ValueException(\sprintf('"%s" is no PHP namespace: names of letters, digits and _ joined by \\, none of them a word PHP reserves.', $phpNamespace));
        }
    }

    /** Whether `$name` is a namespace PHP declares: labels joined by `\`, none a word PHP reserves for a class's name. */
    public static function isPhpNamespace(string $name): bool
    {
        foreach (explode('\\', $name) as $segment) {
            if (!Names::isLabel($segment) || \in_array(strtolower($segment), NameTable::PHP_CLASS_WORDS, true)) {
                return false;
            }
        }
        return true;
    }
}
