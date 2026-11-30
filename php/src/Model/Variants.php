<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model;

/**
 * The classes a polymorphic collection's rows, or a polymorphic `OBJECT`'s values, decode into, on the interface they
 * implement: one per subtype, each naming its subtype with `#[Subtype]`. A row or value decodes into the class whose
 * subtype its discriminator names, without regard to case; one of a subtype no class names is refused.
 *
 * PHP cannot list an interface's implementations, so the interface lists them.
 */
#[\Attribute(\Attribute::TARGET_CLASS)]
final readonly class Variants
{
    /** @var list<class-string> */
    public array $classes;

    /**
     * @param class-string ...$classes
     */
    public function __construct(string ...$classes)
    {
        $this->classes = array_values($classes);
    }
}
