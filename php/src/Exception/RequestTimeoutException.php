<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A request its timeout cancelled, reported as the cancellation table says, as `CancelledException` is.
 */
final class RequestTimeoutException extends CancelledException {}
