<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A value the client refuses before it sends anything: one no parameter tag carries, one outside its type's range, a
 * conversion that would lose what the value holds, or text that is not strict UTF-8.
 */
final class ValueException extends \InvalidArgumentException implements MnemicException {}
