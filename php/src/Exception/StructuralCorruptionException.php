<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * An error of the class `StructuralCorruption`: proven corruption of stored data; the database refuses ordinary statements until it is repaired.
 */
final class StructuralCorruptionException extends ServerException {}
