<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\ConnectionUrl;
use Mnemic\Exception\ValueException;
use Mnemic\TlsOptions;

/**
 * The one owner of how a URL and the options given with it decide whom a connection trusts, which a connection, a pool
 * and the code generator ask before a socket opens.
 *
 * @internal
 */
final class TlsTrust
{
    private function __construct() {}

    /**
     * The TLS options a connection to `$url` uses: none for a `tcp://` URL, which refuses any; for a `tcps://` URL the
     * options given, or the defaults, with the URL's fingerprint applied to options that give none. Options whose
     * fingerprint names another key than the URL's, or that name authorities beside the URL's fingerprint, are refused
     * with a `ValueException`, since each would decide alone which certificate to trust.
     */
    public static function resolve(ConnectionUrl $url, ?TlsOptions $options): ?TlsOptions
    {
        if (!$url->tls) {
            if ($options !== null) {
                throw new ValueException('TLS options were given for a tcp:// URL, which sends no TLS; use tcps://.');
            }
            return null;
        }
        $options ??= new TlsOptions();
        if ($url->fingerprint === null) {
            return $options;
        }
        if ($options->fingerprintBytes !== null) {
            if (!hash_equals(TlsOptions::parseFingerprint($url->fingerprint), $options->fingerprintBytes)) {
                throw new ValueException("The URL's fingerprint and the TLS options' fingerprint name different keys: give the fingerprint once, or the same one in both.");
            }
            return $options;
        }
        if ($options->caFile !== null || $options->caPath !== null) {
            throw new ValueException("The URL's fingerprint replaces the authorities, so its TLS options name no CA file or directory.");
        }
        return new TlsOptions(
            fingerprint: $url->fingerprint,
            certificate: $options->certificate,
            privateKey: $options->privateKey,
            passphrase: $options->passphrase,
            serverName: $options->serverName,
        );
    }
}
