<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * An error of the class `ResourcePressure`: a memory, disk or connection budget was exceeded; it may pass under lower load.
 */
final class ResourcePressureException extends ServerException {}
