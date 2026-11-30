<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

use PhpCsFixer\Config;
use PhpCsFixer\Finder;
use PhpCsFixer\Runner\Parallel\ParallelConfigFactory;

// PER Coding Style 3.0, whose control_structure_braces and statement rules put every control-flow body on its own line
// in braces, named again below since the repository's rules require it; and the rules that keep every file strict.
return (new Config())
    ->setRiskyAllowed(true)
    ->setUnsupportedPhpVersionAllowed(true)
    ->setParallelConfig(ParallelConfigFactory::sequential())
    ->setRules([
        '@PER-CS3.0' => true,
        '@PER-CS3.0:risky' => true,
        'control_structure_braces' => true,
        'control_structure_continuation_position' => ['position' => 'same_line'],
        'no_multiple_statements_per_line' => true,
        'no_alternative_syntax' => true,
        'declare_strict_types' => true,
        'strict_comparison' => true,
        'strict_param' => true,
        'no_unused_imports' => true,
        'ordered_imports' => ['imports_order' => ['class', 'function', 'const'], 'sort_algorithm' => 'alpha'],
        'single_quote' => true,
        'no_trailing_whitespace_in_string' => true,
        'void_return' => true,
        'no_superfluous_phpdoc_tags' => ['allow_mixed' => true, 'remove_inheritdoc' => true],
        'phpdoc_trim' => true,
        'no_empty_phpdoc' => true,
        'native_function_invocation' => false,
    ])
    ->setFinder(
        Finder::create()
            ->in([__DIR__ . '/src', __DIR__ . '/tests', __DIR__ . '/scripts'])
            ->append([__FILE__, __DIR__ . '/bin/mnemic-codegen']),
    );
