<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\UrlException;
use Mnemic\Exception\UrlRule;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\CertificateFingerprint;
use Mnemic\Protocol\Text;

/**
 * Where a connection goes, as whom, and the certificate it trusts: a connection URL read by the connection page's
 * grammar, `scheme://[user[:password]@]host[:port][/[database]]` and a query of
 * `fingerprint=<fingerprint>` and `set.<name>=<value>` parameters.
 *
 * The scheme is `tcps` for TLS or `tcp` for plain TCP, in any case; the user name, never empty, the password after the
 * user's first `:`, and the one database segment are percent-decoded into strict UTF-8; the host is a name, an IPv4
 * address or an IPv6 address in brackets in any RFC 4291 text form, without a zone; the port is 5150 when the URL
 * names none; and the query holds, on a `tcps` URL alone, one `fingerprint` parameter, named in lower case, whose
 * percent-decoded value is the server certificate's fingerprint, 64 hexadecimal digits in either case with an optional
 * `:` between two pairs, and up to 64 parameters `set.<name>=<value>`, each a required session parameter the session
 * starts with, its name and value percent-decoded. Anything else is refused with a `UrlException` naming the rule it
 * breaks, before any connection opens.
 */
final readonly class ConnectionUrl
{
    public const int DEFAULT_PORT = 5150;

    /**
     * The fingerprint of the certificate the connection trusts the server by, in its canonical text, 64 hexadecimal
     * digits in upper case, or null when the URL names none.
     */
    public ?string $fingerprint;
    /** @var list<SessionParameter> the session parameters the URL's `set.` parameters give, in the order of their names */
    public array $sessionParameters;

    /**
     * @param array<array-key, SessionParameter> $sessionParameters
     */
    public function __construct(
        /** Whether the connection runs inside TLS, `tcps://`. */
        public bool $tls,
        /** The host name or address as the URL writes it, an IPv6 address without its brackets. */
        public string $host,
        public int $port = self::DEFAULT_PORT,
        /** The user name, or null when the URL has no user information. */
        public ?string $user = null,
        /** The password, `''` when the user information ends with its `:`, or null when it has no `:`. */
        #[\SensitiveParameter]
        public ?string $password = null,
        /** The database the connection binds; empty, or only white space, for a server-level connection. */
        public string $database = '',
        /** The server certificate's fingerprint, in any spelling the grammar reads, on a `tcps://` URL alone. */
        ?string $fingerprint = null,
        /** The session parameters the session starts with, as its `set.` parameters give them. */
        array $sessionParameters = [],
    ) {
        if ($host === '' || !Text::isUtf8($host)) {
            throw new UrlException(UrlRule::Host, 'A connection names a host of strict UTF-8 that is not empty.');
        }
        if ($port < 1 || $port > 65535) {
            throw new UrlException(UrlRule::Port, \sprintf('A port is 1 to 65535, not %d.', $port));
        }
        if ($user === '') {
            throw new UrlException(UrlRule::User, 'A user name is never empty.');
        }
        foreach ([$user, $password, $database] as $text) {
            if ($text !== null && !Text::isUtf8($text)) {
                throw new UrlException(UrlRule::Utf8, 'A user name, a password and a database are strict UTF-8.');
            }
        }
        if ($fingerprint !== null && !$tls) {
            throw new UrlException(UrlRule::Tls, 'A tcp:// URL names no fingerprint, since it has no TLS to check one; use tcps://.');
        }
        $bytes = $fingerprint === null ? null : CertificateFingerprint::parse($fingerprint);
        if ($fingerprint !== null && $bytes === null) {
            throw new UrlException(UrlRule::Fingerprint, "A connection URL's fingerprint is 64 hexadecimal digits, with an optional : between two pairs.");
        }
        $this->fingerprint = $bytes === null ? null : CertificateFingerprint::canonical($bytes);
        try {
            $this->sessionParameters = SessionParameter::ordered($sessionParameters);
        } catch (ValueException $error) {
            throw new UrlException(UrlRule::Set, $error->getMessage());
        }
    }

    /**
     * Read a connection URL, refusing, before any connection opens, a URL the grammar does not define: another scheme,
     * a query parameter that is neither `fingerprint` nor `set.<name>`, a fingerprint named twice, malformed or on a
     * `tcp://` URL, a session parameter without a value, given twice or that no server takes, more than 64 of them, a
     * fragment, a second path segment, a second `@`, an empty user name, a malformed `%`, decoded text that is not
     * strict UTF-8, an empty or malformed host, a bracketed host that is no IPv6 address or names a zone, and an empty or
     * out-of-range port.
     */
    public static function parse(#[\SensitiveParameter] string $url): self
    {
        if (preg_match('/\A([A-Za-z][A-Za-z0-9+.\-]*):\/\//', $url, $match) !== 1
            || !\in_array(strtolower($match[1]), ['tcp', 'tcps'], true)) {
            throw new UrlException(UrlRule::Scheme, "A connection URL's scheme is tcp or tcps, followed by ://.");
        }
        $tls = strtolower($match[1]) === 'tcps';
        $rest = substr($url, \strlen($match[0]));
        if (str_contains($rest, '#')) {
            throw new UrlException(UrlRule::Fragment, 'A connection URL has no fragment; percent-encode a # in credentials as %23.');
        }
        $question = strpos($rest, '?');
        $query = $question === false ? null : substr($rest, $question + 1);
        if ($question !== false) {
            $rest = substr($rest, 0, $question);
        }
        $slash = strpos($rest, '/');
        $authority = $slash === false ? $rest : substr($rest, 0, $slash);
        $path = $slash === false ? '' : substr($rest, $slash + 1);
        if (str_contains($path, '/')) {
            throw new UrlException(UrlRule::Path, 'A connection URL has one database segment; percent-encode a / in its name as %2F.');
        }
        if (substr_count($authority, '@') > 1) {
            throw new UrlException(UrlRule::At, 'A connection URL has one @; percent-encode an @ in credentials as %40.');
        }
        $at = strrpos($authority, '@');
        $userInfo = $at === false ? null : substr($authority, 0, $at);
        $hostAndPort = $at === false ? $authority : substr($authority, $at + 1);
        $userText = null;
        $passwordText = null;
        if ($userInfo !== null) {
            $colon = strpos($userInfo, ':');
            $userText = $colon === false ? $userInfo : substr($userInfo, 0, $colon);
            $passwordText = $colon === false ? null : substr($userInfo, $colon + 1);
            if ($userText === '') {
                throw new UrlException(UrlRule::User, "A connection URL's user information names no user.");
            }
        }
        [$host, $port] = self::hostAndPort($hostAndPort);
        $user = $userText === null ? null : self::decode($userText, 'user name');
        $password = $passwordText === null ? null : self::decode($passwordText, 'password');
        $database = self::decode($path, 'database');
        [$fingerprint, $sessionParameters] = $query === null ? [null, []] : self::queryOf($query, $tls);
        return new self($tls, $host, $port, $user, $password, $database, $fingerprint, $sessionParameters);
    }

    /**
     * What a URL's query, its text after the `?`, names: its one `fingerprint` parameter, named in lower case and on a
     * `tcps` URL, whose value, percent-decoded, is a fingerprint, and the session parameters its `set.` parameters give.
     *
     * @return array{?string, list<SessionParameter>}
     */
    private static function queryOf(string $query, bool $tls): array
    {
        $value = null;
        $sessionParameters = [];
        foreach (explode('&', $query) as $parameter) {
            $equals = strpos($parameter, '=');
            if (str_starts_with($parameter, 'set.')) {
                $sessionParameters[] = self::sessionParameter($parameter, $equals);
                continue;
            }
            if (($equals === false ? $parameter : substr($parameter, 0, $equals)) !== 'fingerprint') {
                throw new UrlException(UrlRule::Query, "A connection URL's query holds only its fingerprint and set.<name> parameters, named in lower case; percent-encode a ? in credentials as %3F.");
            }
            if ($value !== null) {
                throw new UrlException(UrlRule::Duplicate, 'A connection URL names its fingerprint once.');
            }
            $value = $equals === false ? '' : substr($parameter, $equals + 1);
        }
        if ($value === null) {
            return [null, $sessionParameters];
        }
        if (!$tls) {
            throw new UrlException(UrlRule::Tls, 'A tcp:// URL names no fingerprint, since it has no TLS to check one; use tcps://.');
        }
        $bytes = CertificateFingerprint::parse(self::decode($value, 'fingerprint'));
        if ($bytes === null) {
            throw new UrlException(UrlRule::Fingerprint, "A connection URL's fingerprint is 64 hexadecimal digits, with an optional : between two pairs.");
        }
        return [CertificateFingerprint::canonical($bytes), $sessionParameters];
    }

    /** The session parameter a `set.<name>=<value>` of the query gives, its name and value percent-decoded. */
    private static function sessionParameter(string $parameter, int|false $equals): SessionParameter
    {
        if ($equals === false) {
            throw new UrlException(UrlRule::Set, "A connection URL's set. parameter gives its session parameter a value after an =.");
        }
        $name = self::decode(substr($parameter, 4, $equals - 4), "session parameter's name");
        $value = self::decode(substr($parameter, $equals + 1), "session parameter's value");
        try {
            return new SessionParameter($name, $value);
        } catch (ValueException $error) {
            throw new UrlException(UrlRule::Set, $error->getMessage());
        }
    }

    /** `tcps` for TLS, `tcp` for plain TCP. */
    public function scheme(): string
    {
        return $this->tls ? 'tcps' : 'tcp';
    }

    /** Whether the URL opens a server-level connection: its database is empty or only white space. */
    public function isServerLevel(): bool
    {
        return Text::isBlank($this->database);
    }

    /**
     * The 4 bytes of a host that is an IPv4 address in dotted-quad form or the 16 of an IPv6 address in a text form of
     * RFC 4291, read by the client's own rules as the URL grammar reads them, or null for a host name. TLS sends no
     * server name for an address, and checks it against the certificate's addresses.
     */
    public static function addressBytes(string $host): ?string
    {
        if (self::isIpv4($host)) {
            return pack('C4', ...array_map(intval(...), explode('.', $host)));
        }
        if (!self::isIpv6($host)) {
            return null;
        }
        $tail = '';
        if (str_contains($host, '.')) {
            $lastColon = (int) strrpos($host, ':');
            $tail = pack('C4', ...array_map(intval(...), explode('.', substr($host, $lastColon + 1))));
            $host = substr($host, 0, $lastColon + 1) . '0:0';
        }
        $halves = explode('::', $host);
        $head = $halves[0] === '' ? [] : explode(':', $halves[0]);
        $rest = \count($halves) === 2 && $halves[1] !== '' ? explode(':', $halves[1]) : [];
        $groups = \count($halves) === 2 ? [...$head, ...array_fill(0, 8 - \count($head) - \count($rest), '0'), ...$rest] : $head;
        $bytes = pack('n8', ...array_map(hexdec(...), $groups));
        return $tail === '' ? $bytes : substr($bytes, 0, 12) . $tail;
    }

    /**
     * The URL's parts with the password left out, so dumping it does not show the password.
     *
     * @return array<string, mixed>
     */
    public function __debugInfo(): array
    {
        return [
            'tls' => $this->tls,
            'host' => $this->host,
            'port' => $this->port,
            'user' => $this->user,
            'password' => $this->password === null ? null : '********',
            'database' => $this->database,
            'fingerprint' => $this->fingerprint,
            'sessionParameters' => $this->sessionParameters,
        ];
    }

    /**
     * @return array{string, int}
     */
    private static function hostAndPort(string $text): array
    {
        if (str_starts_with($text, '[')) {
            $close = strpos($text, ']');
            if ($close === false) {
                throw new UrlException(UrlRule::Ipv6, "A connection URL's bracketed host has no closing ].");
            }
            $host = substr($text, 1, $close - 1);
            $rest = substr($text, $close + 1);
            if (str_contains($host, '%')) {
                throw new UrlException(UrlRule::Ipv6, "A connection URL's bracketed host names a zone, which no host may.");
            }
            if (!self::isIpv6($host)) {
                throw new UrlException(UrlRule::Ipv6, \sprintf("A connection URL's bracketed host \"%s\" is no IPv6 address.", $host));
            }
            if ($rest === '') {
                return [$host, self::DEFAULT_PORT];
            }
            if ($rest[0] !== ':') {
                throw new UrlException(UrlRule::Host, "A connection URL's bracketed host is followed by something other than its port.");
            }
            return [$host, self::port(substr($rest, 1))];
        }
        $colon = strpos($text, ':');
        $host = $colon === false ? $text : substr($text, 0, $colon);
        if ($host === '') {
            throw new UrlException(UrlRule::Host, 'A connection URL names no host.');
        }
        if (strpbrk($host, '[]%@') !== false) {
            throw new UrlException(UrlRule::Host, \sprintf("A connection URL's host \"%s\" holds a character a host cannot hold.", $host));
        }
        if (!Text::isUtf8($host)) {
            throw new UrlException(UrlRule::Utf8, "A connection URL's host is not strict UTF-8.");
        }
        return [$host, $colon === false ? self::DEFAULT_PORT : self::port(substr($text, $colon + 1))];
    }

    private static function port(string $text): int
    {
        if (preg_match('/\A[0-9]{1,5}\z/', $text) !== 1 || (int) $text < 1 || (int) $text > 65535) {
            throw new UrlException(UrlRule::Port, \sprintf(
                "A connection URL's port is 1 to 5 ASCII digits naming 1 to 65535, not \"%s\".",
                $text,
            ));
        }
        return (int) $text;
    }

    /** Percent-decode: `%` and two hexadecimal digits are one byte, every other character its own UTF-8. */
    private static function decode(string $text, string $what): string
    {
        if (preg_match('/%(?![0-9A-Fa-f]{2})/', $text) === 1) {
            throw new UrlException(UrlRule::Percent, \sprintf("The URL's %s has a %% that two hexadecimal digits do not follow.", $what));
        }
        $decoded = rawurldecode($text);
        if (!Text::isUtf8($decoded)) {
            throw new UrlException(UrlRule::Utf8, \sprintf("The URL's %s holds or percent-encodes bytes that are not strict UTF-8.", $what));
        }
        return $decoded;
    }

    /**
     * Whether text is an IPv6 address in a text form of RFC 4291 section 2.2: eight groups of one to four hexadecimal
     * digits, groups compressed with one `::` that stands for at least one, or six groups and an embedded IPv4 address.
     */
    private static function isIpv6(string $text): bool
    {
        if (str_contains($text, '.')) {
            $lastColon = strrpos($text, ':');
            if ($lastColon === false || !self::isIpv4(substr($text, $lastColon + 1))) {
                return false;
            }
            $text = substr($text, 0, $lastColon + 1) . '0:0';
        }
        $halves = explode('::', $text);
        if (\count($halves) > 2) {
            return false;
        }
        if (\count($halves) === 2) {
            $groups = array_merge(
                $halves[0] === '' ? [] : explode(':', $halves[0]),
                $halves[1] === '' ? [] : explode(':', $halves[1]),
            );
            if (\count($groups) > 7) {
                return false;
            }
        } else {
            $groups = explode(':', $text);
            if (\count($groups) !== 8) {
                return false;
            }
        }
        foreach ($groups as $group) {
            if (preg_match('/\A[0-9A-Fa-f]{1,4}\z/', $group) !== 1) {
                return false;
            }
        }
        return true;
    }

    /** Whether text is a dotted-quad IPv4 address: four decimal parts of 0 to 255, without leading zeros. */
    private static function isIpv4(string $text): bool
    {
        $parts = explode('.', $text);
        if (\count($parts) !== 4) {
            return false;
        }
        foreach ($parts as $part) {
            if (preg_match('/\A(?:0|[1-9][0-9]{0,2})\z/', $part) !== 1 || (int) $part > 255) {
                return false;
            }
        }
        return true;
    }
}
