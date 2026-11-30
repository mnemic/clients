<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model;

/**
 * A collection as code knows it, on the model of its rows: its name as MQL writes it, `[Namespace].[Name]` with each
 * `]` of a name doubled, its primary key's and its discriminator's plain names, which name a row's columns, and
 * whether it is temporal.
 *
 * `Collection::of(Model::class)` reads it from the model; `from` writes the statement a row of the model comes from.
 */
#[\Attribute(\Attribute::TARGET_CLASS)]
final class Collection
{
    /** @var array<class-string, self> */
    private static array $read = [];

    public function __construct(
        /** The collection's name as MQL writes it. */
        public readonly string $name,
        /** The primary key's plain name. */
        public readonly string $primaryKey,
        public readonly bool $temporal = false,
        /** The discriminator's plain name, for a polymorphic collection. */
        public readonly ?string $discriminator = null,
    ) {}

    /**
     * The collection a model's rows come from, as its `#[Collection]` names it; a class without one is refused.
     *
     * @param class-string $model
     */
    public static function of(string $model): self
    {
        if (isset(self::$read[$model])) {
            return self::$read[$model];
        }
        $attributes = (new \ReflectionClass($model))->getAttributes(self::class);
        if ($attributes === []) {
            throw new \LogicException(\sprintf('%s names no collection: it carries no #[Collection].', $model));
        }
        return self::$read[$model] = $attributes[0]->newInstance();
    }

    /**
     * `FROM` the collection and the clauses after it, such as `WHERE [Price] < @limit ORDER BY [Sku]`, trimmed of
     * the white space MQL skips: the statement whose rows the model decodes. Values stay parameters.
     */
    public function from(string $clauses = ''): string
    {
        $clauses = trim($clauses, " \t\n\v\f\r");
        return $clauses === '' ? 'FROM ' . $this->name : 'FROM ' . $this->name . ' ' . $clauses;
    }
}
