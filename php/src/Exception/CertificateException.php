<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * The server's certificate was refused after the handshake, before the client sent its password: its fingerprint is not
 * the one the connection trusts, it lies outside its validity period, or it names no address of a host that is an IP
 * address.
 */
final class CertificateException extends ConnectionFailedException {}
