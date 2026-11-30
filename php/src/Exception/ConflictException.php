<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * An error of the class `Conflict`: a write conflict between transactions; retry the whole transaction.
 */
final class ConflictException extends ServerException {}
