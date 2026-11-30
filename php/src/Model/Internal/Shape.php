<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model\Internal;

use Mnemic\Exception\ShapeException;
use Mnemic\Model\Field;
use Mnemic\Model\Subtype;
use Mnemic\MqlType;
use Mnemic\PinnedReference;
use Mnemic\Protocol\Row;
use Mnemic\Protocol\Text;

/**
 * A model class as its decoder reads it: its constructor's parameters, each the field of a column or of an `OBJECT`
 * value, and, for a subtype's class, the subtype and the discriminator that names it.
 *
 * @internal
 */
final class Shape
{
    /** @var array<string, int> each slot's position, by its name */
    private readonly array $exact;
    /** @var array<string, int> each slot's position, by its name folded as MQL compares names */
    private readonly array $folded;
    /** @var list<string>|null the column names of the row matched last, whose matching is `$lastMatch` */
    private ?array $lastNames = null;
    /** @var array<int, int> */
    private array $lastMatch = [];

    /**
     * @param class-string $class
     * @param list<Slot>   $slots
     */
    private function __construct(
        public readonly string $class,
        public readonly string $short,
        public readonly array $slots,
        public readonly ?Subtype $subtype,
    ) {
        $exact = [];
        $folded = [];
        $discriminator = null;
        foreach ($slots as $position => $slot) {
            if (isset($exact[$slot->name]) || isset($folded[Text::foldName($slot->name)])) {
                throw new \LogicException(\sprintf('%s holds the field %s twice.', $class, $slot->name));
            }
            $exact[$slot->name] = $position;
            $folded[Text::foldName($slot->name)] = $position;
            if ($subtype !== null && Text::sameName($slot->name, $subtype->discriminator)) {
                $discriminator = $position;
            }
        }
        if ($subtype !== null && $discriminator === null) {
            throw new \LogicException(\sprintf('%s, the class of the subtype %s, holds no discriminator field %s.', $class, $subtype->name, $subtype->discriminator));
        }
        $this->exact = $exact;
        $this->folded = $folded;
    }

    /**
     * The shape of a model class, read from its constructor; a class no row could fill is refused.
     *
     * @param \ReflectionClass<object> $class
     */
    public static function read(\ReflectionClass $class): self
    {
        if (!$class->isInstantiable()) {
            throw new \LogicException(\sprintf('%s is no class a row can make: it is abstract, an interface without #[Variants] or has no public constructor.', $class->getName()));
        }
        $slots = [];
        foreach ($class->getConstructor()?->getParameters() ?? [] as $parameter) {
            $slots[] = self::slot($class->getName(), $parameter);
        }
        $subtypes = $class->getAttributes(Subtype::class);
        $short = Spec::shortName($class->getName());
        return new self($class->getName(), $short, $slots, $subtypes === [] ? null : $subtypes[0]->newInstance());
    }

    /**
     * The position of a discriminator among names: the name exactly its own, or else the first of its name as MQL
     * compares names; null when none is.
     *
     * @param list<string> $names
     */
    public static function discriminatorAt(array $names, string $discriminator): ?int
    {
        $exact = array_search($discriminator, $names, true);
        if (\is_int($exact)) {
            return $exact;
        }
        foreach ($names as $position => $name) {
            if (Text::sameName($name, $discriminator)) {
                return $position;
            }
        }
        return null;
    }

    /**
     * A row decoded into the model: its columns, and a polymorphic row's extension, exactly the model's fields. A
     * subtype's discriminator is checked first, then every name, the columns' and then the extension's, then every
     * field, and the values last.
     */
    public function row(Row $row): object
    {
        $path = $this->short;
        $names = $row->names();
        $values = $row->values();
        if ($this->subtype !== null) {
            $at = self::discriminatorAt($names, $this->subtype->discriminator);
            $this->checkSubtype($at === null ? null : [$values[$at]], $path);
        }
        if ($names !== $this->lastNames) {
            $this->lastMatch = $this->take($names, false, $path);
            $this->lastNames = $names;
        }
        $positions = $this->lastMatch;
        $extension = $row->extension ?? [];
        $keys = array_map(strval(...), array_keys($extension));
        $own = $this->take($keys, true, $path);
        $this->filled($positions + $own, $path);
        $arguments = [];
        foreach ($this->slots as $index => $slot) {
            $name = $slot->extension ? $keys[$own[$index]] : $names[$positions[$index]];
            $value = $slot->extension ? $extension[$name] : $values[$positions[$index]];
            $arguments[] = $slot->convert($value, $path . '.' . $name);
        }
        return new ($this->class)(...$arguments);
    }

    /**
     * An `OBJECT` value decoded into the model: its fields, a polymorphic value's subtype fields among them, exactly
     * the model's.
     *
     * @param array<array-key, mixed> $value
     */
    public function object(array $value, string $path): object
    {
        $keys = array_keys($value);
        $names = array_map(strval(...), $keys);
        if ($this->subtype !== null) {
            $at = self::discriminatorAt($names, $this->subtype->discriminator);
            $this->checkSubtype($at === null ? null : [$value[$keys[$at]]], $path);
        }
        $positions = $this->take($names, null, $path);
        $this->filled($positions, $path);
        $arguments = [];
        foreach ($this->slots as $index => $slot) {
            $key = $keys[$positions[$index]];
            $arguments[] = $slot->convert($value[$key], $path . '.' . $key);
        }
        return new ($this->class)(...$arguments);
    }

    /**
     * Each slot's position among `$names`, in their order, for the slots a row's columns hold (`$extension` false),
     * those its extension holds (true) or every slot (null): each name takes the slot of exactly its name, or else of
     * its name as MQL compares names, and a name no slot takes, and one whose slot a name before it took, are refused.
     *
     * @param list<string> $names
     *
     * @return array<int, int>
     */
    private function take(array $names, ?bool $extension, string $path): array
    {
        $positions = [];
        foreach ($names as $position => $name) {
            $slot = $this->exact[$name] ?? $this->folded[Text::foldName($name)] ?? null;
            if ($slot === null || ($extension !== null && $this->slots[$slot]->extension !== $extension)) {
                throw new ShapeException($path . '.' . $name, \sprintf('is a column %s does not have.', $this->short));
            }
            if (isset($positions[$slot])) {
                throw new ShapeException($path . '.' . $name, \sprintf('names the field %s names.', $names[$positions[$slot]]));
            }
            $positions[$slot] = $position;
        }
        return $positions;
    }

    /**
     * Refuses the first slot, in the model's order, that no name filled.
     *
     * @param array<int, int> $positions
     */
    private function filled(array $positions, string $path): void
    {
        foreach ($this->slots as $index => $slot) {
            if (!isset($positions[$index])) {
                throw new ShapeException($path . '.' . $slot->name, 'is missing.');
            }
        }
    }

    /**
     * Refuses a discriminator, `[value]` or null when it is missing, that does not name the subtype the class holds.
     *
     * @param array{mixed}|null $found
     */
    private function checkSubtype(?array $found, string $path): void
    {
        $subtype = $this->subtype;
        \assert($subtype !== null);
        if ($found === null) {
            throw new ShapeException($path . '.' . $subtype->discriminator, 'is missing.');
        }
        $discriminator = $found[0];
        if (!\is_string($discriminator) || !Text::sameName($discriminator, $subtype->name)) {
            throw new ShapeException(
                $path . '.' . $subtype->discriminator,
                \sprintf("is %s, not the subtype '%s' that %s holds.", \is_string($discriminator) ? "'" . $discriminator . "'" : Spec::describe($discriminator), $subtype->name, $this->short),
            );
        }
    }

    /**
     * @param class-string $class
     */
    private static function slot(string $class, \ReflectionParameter $parameter): Slot
    {
        $where = \sprintf('%s::__construct(): $%s', $class, $parameter->getName());
        if ($parameter->isVariadic()) {
            throw new \LogicException($where . ' is variadic, which no field is.');
        }
        $attributes = $parameter->getAttributes(Field::class);
        $field = $attributes === [] ? new Field() : $attributes[0]->newInstance();
        $type = $parameter->getType();
        if (!$type instanceof \ReflectionNamedType || $type->getName() === 'mixed' || $type->getName() === 'null') {
            throw new \LogicException($where . ' declares no single type, with or without null, which every field does.');
        }
        if ($field->array < 0) {
            throw new \LogicException($where . ' has a negative number of array levels.');
        }
        $spec = $field->array > 0 ? self::element($where, $type->getName(), $field) : self::value($where, $type->getName(), $field);
        return new Slot($field->name ?? $parameter->getName(), $spec, $type->allowsNull(), $field->extension);
    }

    /** The spec of an `ARRAY` field, which its attribute alone describes. */
    private static function element(string $where, string $native, Field $field): Spec
    {
        if ($native !== 'array') {
            throw new \LogicException(\sprintf('%s holds an ARRAY, which is a PHP array, not a %s.', $where, $native));
        }
        $of = $field->of;
        if ($field->pinned) {
            return new Spec(Spec::PINNED, $field->type, null, $field->array);
        }
        if ($of !== null) {
            return self::classSpec($where, $of, $field, $field->array);
        }
        return match ($field->type) {
            null => throw new \LogicException($where . " holds an ARRAY: its #[Field] names its innermost elements' type or class."),
            MqlType::ARRAY => throw new \LogicException($where . ' gives the type ARRAY, which the levels of its #[Field] count.'),
            MqlType::OBJECT => new Spec(Spec::OBJECT, MqlType::OBJECT, null, $field->array),
            MqlType::VECTOR => new Spec(Spec::VECTOR, MqlType::VECTOR, null, $field->array, $field->dimensions),
            default => new Spec(Spec::SCALAR, $field->type, null, $field->array),
        };
    }

    /** The spec of a field that is no `ARRAY`, from its parameter's type and its attribute. */
    private static function value(string $where, string $native, Field $field): Spec
    {
        if ($field->of !== null && $field->of !== $native) {
            throw new \LogicException(\sprintf('%s is a %s, not the %s its #[Field] names.', $where, $native, $field->of));
        }
        if ($field->pinned || $native === PinnedReference::class) {
            if ($native !== PinnedReference::class) {
                throw new \LogicException(\sprintf('%s holds a pinned reference, which is a Mnemic\PinnedReference, not a %s.', $where, $native));
            }
            return new Spec(Spec::PINNED, $field->type);
        }
        $inferred = match ($native) {
            'bool' => [MqlType::BOOL],
            'int' => [MqlType::INT64, MqlType::INT32, MqlType::INT16, MqlType::INT8],
            'float' => [MqlType::FLOAT64, MqlType::FLOAT32],
            'string' => [MqlType::STRING],
            'array' => [MqlType::OBJECT],
            default => isset(Spec::VALUE_CLASSES[$native]) ? [Spec::VALUE_CLASSES[$native]] : null,
        };
        if ($inferred === null) {
            if (!class_exists($native) && !interface_exists($native) && !enum_exists($native)) {
                throw new \LogicException(\sprintf('%s is a %s, which holds no MQL value.', $where, $native));
            }
            return self::classSpec($where, $native, $field, 0);
        }
        if ($native === 'array' && $field->type !== MqlType::OBJECT) {
            throw new \LogicException($where . ' is a PHP array: an OBJECT kept as its array, given type: MqlType::OBJECT, or an ARRAY, given its levels.');
        }
        $type = $field->type ?? $inferred[0];
        if (!\in_array($type, $inferred, true)) {
            throw new \LogicException(\sprintf('%s is a %s, which holds no %s.', $where, $native, $type->name));
        }
        return match ($type) {
            MqlType::OBJECT => new Spec(Spec::OBJECT, MqlType::OBJECT),
            MqlType::VECTOR => new Spec(Spec::VECTOR, MqlType::VECTOR, null, 0, $field->dimensions),
            default => new Spec(Spec::SCALAR, $type),
        };
    }

    /** The spec of a value that is an enum's member or a model's `OBJECT`. */
    private static function classSpec(string $where, string $class, Field $field, int $levels): Spec
    {
        if (enum_exists($class)) {
            if (!is_subclass_of($class, \BackedEnum::class)) {
                throw new \LogicException(\sprintf('%s holds the enum %s, which a row can name only when it is backed.', $where, $class));
            }
            $backing = (string) (new \ReflectionEnum($class))->getBackingType();
            $type = $field->type ?? ($backing === 'int' ? MqlType::INT64 : MqlType::GUID);
            $fits = $backing === 'int'
                ? \in_array($type, [MqlType::INT8, MqlType::INT16, MqlType::INT32, MqlType::INT64], true)
                : \in_array($type, [MqlType::GUID, MqlType::STRING], true);
            if (!$fits) {
                throw new \LogicException(\sprintf('%s holds the enum %s, whose %s values no %s holds.', $where, $class, $backing, $type->name));
            }
            return new Spec(Spec::ENUM, $type, $class, $levels);
        }
        if (!class_exists($class) && !interface_exists($class)) {
            throw new \LogicException(\sprintf('%s names %s, which is no class.', $where, $class));
        }
        if ($field->type !== null && $field->type !== MqlType::OBJECT) {
            throw new \LogicException(\sprintf('%s holds the model %s, an OBJECT, not a %s.', $where, $class, $field->type->name));
        }
        return new Spec(Spec::MODEL, MqlType::OBJECT, $class, $levels);
    }
}
