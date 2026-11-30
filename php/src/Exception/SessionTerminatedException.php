<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * `Cancellation / SESSION_TERMINATED`: the server ended the session, which fails every request still awaiting its
 * answer and every request sent after it. A request it fails never ran, so a transaction it ends committed nothing.
 */
final class SessionTerminatedException extends CancellationException {}
