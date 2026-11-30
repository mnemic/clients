<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model;

use Mnemic\Exception\ShapeException;
use Mnemic\Model\Internal\Shape;
use Mnemic\Model\Internal\Spec;
use Mnemic\Protocol\Row;
use Mnemic\Protocol\Text;

/**
 * Turns rows, and `OBJECT` values, into a model's instances, refusing any of another shape with a `ShapeException`
 * that names where it differs: a column or field missing or extra, a value of another type, NULL in a field that is not
 * nullable or in an array's element, an enum value no member names, or a discriminator that names no subtype.
 *
 * A model is a class whose constructor's parameters are its fields, each holding the column, or the field of an
 * `OBJECT`, its `#[Field]` names, or its own name names, matched exactly and else without regard to case as MQL
 * compares names, so the columns' order is not checked. A polymorphic model is an interface carrying `#[Variants]`,
 * whose rows and values decode into the class of the subtype their discriminator names: the column of exactly its
 * name, or else the first of its name by MQL's comparison. A row is refused at the first difference the conventions
 * order: its discriminator, then a column no field takes or one a field took already, then a field no column fills,
 * then a value. A decoder reads its model once and is kept for the process, and reads with it every model its fields'
 * values and elements are and every subtype's class, so a model no row could fill, or one holding such a model or
 * listing such a class, is refused with a `\LogicException` when its decoder is made, before it decodes anything.
 * Values are held to their types by their PHP values, since a `Row` carries no schema and PHP decodes every integer
 * type to `int` and both float types to `float`. An enum backed by text holds a `GUID` enum's members by their
 * canonical text, which a decoded `Uuid` is looked up by.
 *
 * @template-covariant T of object
 */
final class Decoder
{
    /** @var array<class-string, self<object>> */
    private static array $decoders = [];

    /**
     * @param class-string<T>                    $class
     * @param array<string, class-string>        $variants each subtype's class, by its folded name
     */
    private function __construct(
        public readonly string $class,
        private readonly ?Shape $shape,
        private readonly string $short,
        private readonly string $discriminator,
        private readonly array $variants,
    ) {}

    /**
     * The decoder of a model.
     *
     * @template M of object
     *
     * @param class-string<M> $class
     *
     * @return self<M>
     */
    public static function of(string $class): self
    {
        /** @var self<M>|null $decoder */
        $decoder = self::$decoders[$class] ?? null;
        if ($decoder !== null) {
            return $decoder;
        }
        $read = [];
        $decoder = self::read($class, $read);
        self::$decoders += $read;
        return $decoder;
    }

    /**
     * A row decoded into the model: its columns, and a polymorphic collection's row's extension, exactly the model's
     * fields.
     *
     * @return T
     *
     * @throws ShapeException
     */
    public function fromRow(Row $row): object
    {
        if ($this->shape !== null) {
            /** @var T */
            return $this->shape->row($row);
        }
        $at = Shape::discriminatorAt($row->names(), $this->discriminator);
        $class = $this->variant($at === null ? null : [$row->values()[$at]], $this->short);
        /** @var T */
        return self::of($class)->fromRow($row);
    }

    /**
     * An `OBJECT` value decoded into the model: its fields, a polymorphic value's subtype fields among them, exactly
     * the model's.
     *
     * @param array<array-key, mixed> $value
     *
     * @return T
     *
     * @throws ShapeException
     */
    public function fromArray(array $value): object
    {
        return $this->object($value, $this->short);
    }

    /**
     * `fromArray` for a value at `$path` of an enclosing row or value.
     *
     * @internal
     *
     * @param array<array-key, mixed> $value
     *
     * @return T
     */
    public function object(array $value, string $path): object
    {
        if ($this->shape !== null) {
            /** @var T */
            return $this->shape->object($value, $path);
        }
        $keys = array_keys($value);
        $at = Shape::discriminatorAt(array_map(strval(...), $keys), $this->discriminator);
        /** @var T */
        return self::of($this->variant($at === null ? null : [$value[$keys[$at]]], $path))->object($value, $path);
    }

    /**
     * The class of the subtype a discriminator's value names, `[value]`, or null when the discriminator is missing.
     *
     * @param array{mixed}|null $found
     *
     * @return class-string
     */
    private function variant(?array $found, string $path): string
    {
        $at = $path . '.' . $this->discriminator;
        if ($found === null) {
            throw new ShapeException($at, 'is missing.');
        }
        $value = $found[0];
        if (!\is_string($value)) {
            throw new ShapeException($at, \sprintf("is %s, not a subtype's name.", Spec::describe($value)));
        }
        $class = $this->variants[Text::foldName($value)] ?? null;
        if ($class === null) {
            throw new ShapeException($at, \sprintf("is '%s', which names no subtype of %s.", $value, $this->short));
        }
        return $class;
    }

    /**
     * The decoder of a model, read into `$read` with the decoder of every model it holds and of every subtype's class
     * that no decoder kept or read already is: a model is refused when one it holds is, so none of them is kept until
     * all are read, and a model that holds itself is read once.
     *
     * @template M of object
     *
     * @param class-string<M>                   $class
     * @param array<class-string, self<object>> $read
     *
     * @return self<M>
     */
    private static function read(string $class, array &$read): self
    {
        $decoder = self::make($class);
        $read[$class] = $decoder;
        foreach ($decoder->held() as $held) {
            if (!isset(self::$decoders[$held]) && !isset($read[$held])) {
                self::read($held, $read);
            }
        }
        return $decoder;
    }

    /**
     * The models the model's fields' values and elements are, or each subtype's class of a polymorphic model.
     *
     * @return list<class-string>
     */
    private function held(): array
    {
        if ($this->shape === null) {
            return array_values($this->variants);
        }
        $held = [];
        foreach ($this->shape->slots as $slot) {
            if ($slot->spec->kind === Spec::MODEL) {
                \assert($slot->spec->class !== null);
                $held[] = $slot->spec->class;
            }
        }
        return $held;
    }

    /**
     * The decoder of one model, without the models it holds.
     *
     * @template M of object
     *
     * @param class-string<M> $class
     *
     * @return self<M>
     */
    private static function make(string $class): self
    {
        $reflection = new \ReflectionClass($class);
        $short = Spec::shortName($class);
        $variants = $reflection->getAttributes(Variants::class);
        if ($variants === []) {
            return new self($class, Shape::read($reflection), $short, '', []);
        }
        if (!$reflection->isInterface() && !$reflection->isAbstract()) {
            throw new \LogicException(\sprintf('%s carries #[Variants], which an interface or an abstract class does.', $class));
        }
        $discriminator = null;
        $classes = [];
        foreach ($variants[0]->newInstance()->classes as $variant) {
            $subtypes = class_exists($variant) ? (new \ReflectionClass($variant))->getAttributes(Subtype::class) : [];
            if ($subtypes === [] || !is_subclass_of($variant, $class)) {
                throw new \LogicException(\sprintf('%s lists %s, which is no class of it that carries #[Subtype].', $class, $variant));
            }
            $subtype = $subtypes[0]->newInstance();
            if ($discriminator !== null && $discriminator !== $subtype->discriminator) {
                throw new \LogicException(\sprintf('%s lists subtypes of the discriminators %s and %s.', $class, $discriminator, $subtype->discriminator));
            }
            $discriminator = $subtype->discriminator;
            $key = Text::foldName($subtype->name);
            if (isset($classes[$key])) {
                throw new \LogicException(\sprintf('%s lists the subtype %s twice.', $class, $subtype->name));
            }
            $classes[$key] = $variant;
        }
        return new self($class, null, $short, $discriminator ?? '_type', $classes);
    }
}
