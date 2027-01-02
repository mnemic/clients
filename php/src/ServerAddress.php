<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\UrlException;
use Mnemic\Exception\UrlRule;
use Mnemic\Internal\Socket;
use Mnemic\Protocol\Text;

/**
 * Where one server is reached: a host name, an IPv4 address or an IPv6 address without its brackets, and a port.
 */
final readonly class ServerAddress implements \Stringable
{
    public function __construct(
        public string $host,
        public int $port = ConnectionUrl::DEFAULT_PORT,
    ) {
        if ($host === '' || !Text::isUtf8($host)) {
            throw new UrlException(UrlRule::Host, 'A connection names a host of strict UTF-8 that is not empty.');
        }
        if ($port < 1 || $port > 65535) {
            throw new UrlException(UrlRule::Port, \sprintf('A port is 1 to 65535, not %d.', $port));
        }
    }

    /** Read `host` or `host:port`, an IPv6 address in brackets, as a URL's authority has it. */
    public static function parse(string $text): self
    {
        if (strpbrk($text, '@/?#,') !== false) {
            throw new UrlException(UrlRule::Host, 'An address is a host and its port alone.');
        }
        return ConnectionUrl::parse('tcp://' . $text)->addresses[0];
    }

    /**
     * What two addresses share when they are the same: one port, and hosts equal without regard to ASCII case or that are
     * one IPv6 address.
     *
     * @internal
     */
    public function key(): string
    {
        return self::hostKey($this->host) . ':' . $this->port;
    }

    /** The address as a URL's authority writes it: `host:port`, an IPv6 address in brackets. */
    public function __toString(): string
    {
        return Socket::authority($this->host, $this->port);
    }

    private static function hostKey(string $host): string
    {
        $bytes = str_contains($host, ':') ? ConnectionUrl::addressBytes($host) : null;
        return $bytes === null ? strtolower($host) : '[' . bin2hex($bytes) . ']';
    }
}
