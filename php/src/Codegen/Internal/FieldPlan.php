<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen\Internal;

/**
 * One field of a generated model: its property, the column it holds, its PHP type, the PHPDoc list type of an
 * array, its `#[Field]`, its doc and the classes its file imports for it.
 *
 * @internal
 */
final readonly class FieldPlan
{
    /**
     * @param list<string> $uses the short names of the classes the field names that its file imports
     */
    public function __construct(
        public string $property,
        public string $column,
        public string $native,
        public ?string $listed,
        public string $attribute,
        public ?string $doc,
        public bool $engineManaged,
        public array $uses,
    ) {}

    /**
     * The field as a promoted constructor parameter, with its doc comment.
     *
     * @return list<string>
     */
    public function lines(): array
    {
        $lines = [];
        if ($this->doc !== null && $this->listed !== null) {
            array_push($lines, '        /**', '         * ' . $this->doc, '         *', '         * @var ' . $this->listed, '         */');
        } elseif ($this->doc !== null) {
            $lines[] = '        /** ' . $this->doc . ' */';
        } elseif ($this->listed !== null) {
            $lines[] = '        /** @var ' . $this->listed . ' */';
        }
        $lines[] = '        ' . $this->attribute;
        $lines[] = '        public ' . $this->native . ' $' . $this->property . ',';
        return $lines;
    }
}
