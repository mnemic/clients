<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen\Internal;

use Mnemic\Protocol\Text;

/**
 * Hands out names, each once: a name taken already, or one the table reserves, gets the lowest free number from 2.
 *
 * Which names are the same is the table's: class names without regard to case, since PHP compares them without
 * regard to ASCII case and a case-insensitive file system compares the files they live in without regard to any case;
 * properties, constants and enum cases exactly, as PHP compares them.
 *
 * @internal
 */
final class NameTable
{
    /** The words PHP refuses as a class's name, in any case, of PHP 8.3 to 8.6, the soft-reserved types included. */
    public const array PHP_CLASS_WORDS = [
        '__halt_compiler', 'abstract', 'and', 'array', 'as', 'break', 'callable', 'case', 'catch', 'class', 'clone',
        'const', 'continue', 'declare', 'default', 'die', 'do', 'echo', 'else', 'elseif', 'empty', 'enddeclare',
        'endfor', 'endforeach', 'endif', 'endswitch', 'endwhile', 'eval', 'exit', 'extends', 'final', 'finally', 'fn',
        'for', 'foreach', 'function', 'global', 'goto', 'if', 'implements', 'include', 'include_once', 'instanceof',
        'insteadof', 'interface', 'isset', 'list', 'match', 'namespace', 'new', 'or', 'print', 'private', 'protected',
        'public', 'readonly', 'require', 'require_once', 'return', 'static', 'switch', 'throw', 'trait', 'try', 'unset',
        'use', 'var', 'while', 'xor', 'yield', '__class__', '__dir__', '__file__', '__function__', '__line__',
        '__method__', '__namespace__', '__trait__', '__property__', 'bool', 'false', 'float', 'int', 'null', 'parent',
        'self', 'string', 'true', 'void', 'iterable', 'object', 'mixed', 'never', 'resource', 'numeric',
    ];

    /**
     * The classes a generated file names without their namespace, imported by `use`, and the class of every
     * collection, which no generated class may be named.
     */
    public const array GENERATED_CLASSES = [
        'Bytes', 'Collection', 'Collections', 'DateOnly', 'DateTime', 'Decimal', 'Field', 'Meta', 'MqlType',
        'PinnedReference', 'Subtype', 'TimeOnly', 'Uuid', 'Variants', 'Vector',
    ];

    /** The names PHP refuses, in any case, as a class constant's or an enum case's, or deprecates, as 8.6 does `namespace`. */
    public const array PHP_CONSTANT_WORDS = ['class', '__halt_compiler', 'namespace'];

    /** The names PHP refuses as a constructor parameter's, and so as a promoted property's. */
    public const array PHP_PARAMETER_NAMES = ['this', 'GLOBALS', '_SERVER', '_GET', '_POST', '_FILES', '_COOKIE', '_SESSION', '_REQUEST', '_ENV'];

    /** @var array<string, true> */
    private array $taken = [];

    /**
     * @param \Closure(string): string $key     the key two names that are the same share
     * @param \Closure(string): bool   $refused whether PHP refuses or the generated code uses a name
     */
    private function __construct(
        private readonly \Closure $key,
        private readonly \Closure $refused,
    ) {}

    /**
     * A table of names compared exactly, `$reserved` taken already.
     *
     * @param list<string> $reserved
     */
    public static function exact(array $reserved = []): self
    {
        $table = new self(static fn(string $name): string => $name, static fn(string $name): bool => false);
        foreach ($reserved as $name) {
            $table->taken[$name] = true;
        }
        return $table;
    }

    /** A table of class, interface and enum names. */
    public static function classes(): self
    {
        $words = array_fill_keys(self::PHP_CLASS_WORDS, true);
        $generated = [];
        foreach (self::GENERATED_CLASSES as $name) {
            $generated[Text::foldName($name)] = true;
        }
        return new self(
            static fn(string $name): string => Text::foldName($name),
            static fn(string $name): bool => isset($words[strtolower($name)]) || isset($generated[Text::foldName($name)]),
        );
    }

    /** A table of one class's constants, or one enum's cases. */
    public static function constants(): self
    {
        $words = array_fill_keys(self::PHP_CONSTANT_WORDS, true);
        return new self(static fn(string $name): string => $name, static fn(string $name): bool => isset($words[strtolower($name)]));
    }

    /** A table of one class's properties. */
    public static function properties(): self
    {
        $names = array_fill_keys(self::PHP_PARAMETER_NAMES, true);
        return new self(static fn(string $name): string => $name, static fn(string $name): bool => isset($names[$name]));
    }

    /** A copy of the table, which takes names apart from it from now on, for the subtypes that share a base's names. */
    public function copy(): self
    {
        return clone $this;
    }

    /** The name, or it and the lowest number from 2 that makes it free, taken from now on. */
    public function take(string $wanted): string
    {
        $candidate = $wanted;
        for ($number = 2; isset($this->taken[($this->key)($candidate)]) || ($this->refused)($candidate); $number++) {
            $candidate = $wanted . $number;
        }
        $this->taken[($this->key)($candidate)] = true;
        return $candidate;
    }

    /** Whether the table holds a name the same as `$name`, taken or refused. */
    public function holds(string $name): bool
    {
        return isset($this->taken[($this->key)($name)]) || ($this->refused)($name);
    }
}
