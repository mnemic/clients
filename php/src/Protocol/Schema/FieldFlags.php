<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * The bits of a result-schema field's flags word; every bit is defined.
 */
final class FieldFlags
{
    /** The field may be NULL; presence itself comes from the row's null bitmap. An array's element never sets it. */
    public const int NULLABLE = 0x0001;
    public const int PRIMARY_KEY = 0x0002;
    /** An `OBJECT` value is an envelope; on an `ARRAY`, its elements are. */
    public const int POLYMORPHIC = 0x0004;
    /** The field declares a foreign key; the reference section follows. */
    public const int REFERENCE = 0x0008;
    /** The discriminator section follows. */
    public const int DISCRIMINATOR = 0x0010;
    /** The subtypes section follows. */
    public const int SUBTYPES = 0x0020;
    /** The values are members of an enum; the enum identity follows. */
    public const int ENUM = 0x0040;
    public const int AUTO_INCREMENT = 0x0080;
    /** The engine filled the field, such as `Meta` or `Envelope`. */
    public const int ENGINE_MANAGED = 0x0100;
    /** Each value is a pinned reference, a key and a revision, which changes the field's width. */
    public const int PINNED = 0x0200;
    /** The default text follows. */
    public const int DEFAULT = 0x0400;
    /** The field is a computed column; its expression follows. */
    public const int COMPUTED = 0x0800;
    /** The key is a generated UUIDv7. */
    public const int SEQUENTIAL = 0x1000;
    public const int MATCH_FULL = 0x2000;
    /** The shape comes from a named composite type; the type identity follows. */
    public const int NAMED_TYPE = 0x4000;
    /** The `OBJECT` carries `CHECK` constraints from its named type; they follow. */
    public const int OBJECT_CHECKS = 0x8000;

    private function __construct() {}
}
