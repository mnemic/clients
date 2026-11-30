<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * The server sent bytes the protocol forbids: a malformed frame, or one out of place. It faults the connection, which
 * fails every request still awaiting its answer and is never used again.
 */
final class ProtocolException extends \RuntimeException implements MnemicException {}
