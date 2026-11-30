<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * An error of the class `Cancellation`: the statement was cancelled, by the client, a timeout, an operator, shutdown,
 * or a drop or close of its database.
 */
class CancellationException extends ServerException {}
