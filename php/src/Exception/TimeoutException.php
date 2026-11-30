<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A bound of the client's passed: opening the TCP connection, the TLS handshake, the Connect's answer, a cancelled
 * request's grace, a probe or a reset. It is the cause of the failure it bounded, which telemetry names `Timeout`.
 */
final class TimeoutException extends \RuntimeException implements MnemicException {}
