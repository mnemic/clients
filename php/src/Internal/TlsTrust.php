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
     * fingerprints name other keys than the URL's, or that name authorities beside the URL's fingerprint, are refused
     * with a `ValueException`, since each would decide alone which certificate to trust. `$told`, the 32 bytes of the
     * fingerprint a server group names for the server, is trusted too where the application trusts by fingerprint, and
     * is nothing where authorities decide.
     */
    public static function resolve(ConnectionUrl $url, ?TlsOptions $options, ?string $told = null): ?TlsOptions
    {
        if (!$url->tls) {
            if ($options !== null) {
                throw new ValueException('TLS options were given for a tcp:// URL, which sends no TLS; use tcps://.');
            }
            return null;
        }
        $options ??= new TlsOptions();
        $named = array_map(TlsOptions::parseFingerprint(...), $url->fingerprints);
        if ($named !== [] && $options->trusted !== [] && (array_diff($named, $options->trusted) !== [] || array_diff($options->trusted, $named) !== [])) {
            throw new ValueException("The URL's fingerprint and the TLS options' fingerprint name different keys: give the fingerprint once, or the same one in both.");
        }
        if ($named !== [] && ($options->caFile !== null || $options->caPath !== null)) {
            throw new ValueException("The URL's fingerprint replaces the authorities, so its TLS options name no CA file or directory.");
        }
        $trusted = $options->trusted === [] ? $named : $options->trusted;
        if ($trusted === [] || ($trusted === $options->trusted && ($told === null || \in_array($told, $trusted, true)))) {
            return $options;
        }
        if ($told !== null && !\in_array($told, $trusted, true)) {
            $trusted[] = $told;
        }
        return new TlsOptions(
            fingerprint: array_map(CertificateFingerprint::canonical(...), $trusted),
            certificate: $options->certificate,
            privateKey: $options->privateKey,
            passphrase: $options->passphrase,
            serverName: $options->serverName,
        );
    }
}
