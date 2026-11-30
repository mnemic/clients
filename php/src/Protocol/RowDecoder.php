<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Exception\ProtocolException;
use Mnemic\Internal\Binary;
use Mnemic\Protocol\Internal\Level;
use Mnemic\Protocol\Schema\ResultSchema;

/**
 * Decodes the row documents of one result by its schema, compiled once, into `Row` values, refusing every row the rows
 * page calls malformed: values come out exactly, `DECIMAL` with its scale, `DATETIME` with its ticks and offset,
 * `FLOAT32` and `VECTOR` components with their 32-bit values.
 *
 * A polymorphic collection's row is read from its own columns, the discriminator among them, and its subtype's fields
 * from its `Envelope`, whose base document must repeat the row's own columns byte for byte.
 */
final class RowDecoder
{
    private readonly Level $level;
    /** @var list<string> */
    private readonly array $names;
    /** @var array<array-key, int> */
    private readonly array $index;
    /** The position of the `Envelope` column, its discriminator's, and the envelope's layout, for a polymorphic row. */
    private readonly ?int $envelopeIndex;
    private readonly int $discriminatorIndex;
    private readonly ?Level $base;
    private readonly int $baseDiscriminator;
    /** @var array<string, Level> */
    private readonly array $extensions;
    /** @var list<int> the positions of the columns the envelope's base document repeats */
    private readonly array $baseIndices;

    public function __construct(
        public readonly ResultSchema $schema,
    ) {
        $this->level = new Level($schema->fields);
        $names = [];
        $index = [];
        $baseFields = [];
        $baseIndices = [];
        $envelopeIndex = null;
        foreach ($schema->fields as $position => $field) {
            $names[] = $field->name;
            $index[$field->name] = $position;
            if (!$field->isEngineManaged()) {
                $baseFields[] = $field;
                $baseIndices[] = $position;
            }
            if ($envelopeIndex === null && $field->isEnvelope()) {
                $envelopeIndex = $position;
            }
        }
        $this->names = $names;
        $this->index = $index;
        $this->baseIndices = $baseIndices;
        $mapping = $schema->polymorphic;
        if ($mapping === null || $envelopeIndex === null) {
            $this->envelopeIndex = null;
            $this->discriminatorIndex = -1;
            $this->base = null;
            $this->baseDiscriminator = -1;
            $this->extensions = [];
            return;
        }
        $this->envelopeIndex = $envelopeIndex;
        $this->discriminatorIndex = Level::indexOf($schema->fields, $mapping->discriminator);
        $this->base = new Level($baseFields);
        $this->baseDiscriminator = Level::indexOf($baseFields, $mapping->discriminator);
        $this->extensions = Level::extensions($mapping->subtypes);
    }

    /** Decode the row document from `$start` to the end of `$data`. */
    public function decode(string $data, int $start = 0): Row
    {
        $end = \strlen($data);
        $values = $this->level->decode($data, $start, $end);
        $extension = null;
        $base = $this->base;
        if ($this->envelopeIndex !== null && $base !== null) {
            $stored = $values[$this->envelopeIndex];
            if ($stored === null) {
                throw new ProtocolException("A row: a polymorphic collection's row has a NULL Envelope.");
            }
            \assert($stored instanceof \Mnemic\Bytes);
            $discriminator = $values[$this->discriminatorIndex];
            if ($discriminator === null) {
                throw new ProtocolException("A row: a polymorphic collection's row has a NULL discriminator.");
            }
            $envelope = $stored->bytes;
            [, $extension] = Level::envelope(
                $envelope,
                0,
                \strlen($envelope),
                $base,
                $this->baseDiscriminator,
                $this->extensions,
                $discriminator,
            );
            $columns = $this->level->raw($data, $start, $end);
            $own = [];
            foreach ($this->baseIndices as $position) {
                $own[] = $columns[$position];
            }
            if ($own !== $base->raw($envelope, 4, 4 + Binary::i32($envelope, 0))) {
                throw new ProtocolException("A row: a polymorphic row's envelope disagrees with its own columns.");
            }
        }
        return new Row($values, $this->names, $this->index, $extension);
    }
}
