<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Exception\MnemicException;

/**
 * A catalog the generator cannot read or generate from, or a choice of namespaces and collections that names nothing
 * in it.
 */
final class CodegenException extends \RuntimeException implements MnemicException {}
