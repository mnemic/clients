<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\UrlException;
use Mnemic\Exception\UrlRule;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\CertificateFingerprint;
use Mnemic\Internal\Group\Reads;
use Mnemic\Internal\Group\Staleness;
use Mnemic\Internal\HoldsSecret;
use Mnemic\Protocol\Text;

/**
 * Where a connection goes, as whom, and the certificate it trusts: a connection URL read by the connection page's
 * grammar, `scheme://[user[:password]@]host[:port][,host[:port]]...[/[database]]` and a query of `fingerprint=`,
 * `reads=`, `staleness=`, `direct=`, `group=` and `set.<name>=<value>` parameters.
 *
 * The scheme is `tcps` for TLS or `tcp` for plain TCP, in any case; the user name, never empty, the password after the
 * user's first `:`, and the one database segment are percent-decoded into strict UTF-8; the addresses, 1 to 64 servers
 * that hold the same data, each have a host, a name, an IPv4 address or an IPv6 address in brackets in any RFC 4291 text
 * form, without a zone, and a port, 5150 when the URL names none. The query holds, on a `tcps` URL alone, one
 * `fingerprint` parameter, whose percent-decoded value is the server certificate's fingerprint, 64 hexadecimal digits in
 * either case with an optional `:` between two pairs, or, beside several addresses, up to 64 of them separated by
 * commas; which server a declared read goes to, how old its data may be, whether the client stays on its one address and
 * the only server group it accepts; and up to 64 parameters `set.<name>=<value>`, each a required session parameter the
 * session starts with, its name and value percent-decoded. Anything else is refused with a `UrlException` naming the rule
 * it breaks, before any connection opens.
 *
 * @property-read ?string $password the password, `''` when the user information ends with its `:`, or null when it has
 *                                  no `:`; no dump, export or serialization of the object shows it
 */
final readonly class ConnectionUrl
{
    use HoldsSecret;

    public const int DEFAULT_PORT = 5150;
    /** The most addresses one URL names, and the most fingerprints. */
    public const int MAX_ADDRESSES = 64;

    /** The host name or address of the first server as the URL writes it, an IPv6 address without its brackets. */
    public string $host;
    /** The port of that server. */
    public int $port;
    /** @var non-empty-list<ServerAddress> every address, in the URL's order */
    public array $addresses;
    /**
     * The fingerprint of the certificate the connection trusts the server by, in its canonical text, 64 hexadecimal
     * digits in upper case, or null when the URL names none; the first of several.
     */
    public ?string $fingerprint;
    /** @var list<string> every fingerprint, one of which the server's certificate must match, each in its canonical text */
    public array $fingerprints;
    /** Which server a declared read goes to, by the URL's own word for it, or null when the URL does not say. */
    public ?string $reads;
    /** @var list<SessionParameter> the session parameters the URL's `set.` parameters give, in the order of their names */
    public array $sessionParameters;
    private const string SECRET = 'password';
    private const string READS = 'The reads of a client are writable, prefer-writable, read-only, prefer-read-only or nearest.';

    /**
     * @param array<array-key, SessionParameter> $sessionParameters
     * @param array<array-key, ServerAddress>    $furtherAddresses
     * @param string|list<string>|null           $fingerprint
     */
    public function __construct(
        /** Whether the connection runs inside TLS, `tcps://`. */
        public bool $tls,
        string $host,
        int $port = self::DEFAULT_PORT,
        /** The user name, or null when the URL has no user information. */
        public ?string $user = null,
        #[\SensitiveParameter]
        ?string $password = null,
        /** The database the connection binds; empty, or only white space, for a server-level connection. */
        public string $database = '',
        /** The server certificate's fingerprint, in any spelling the grammar reads, on a `tcps://` URL alone, or several beside several addresses. */
        string|array|null $fingerprint = null,
        /** The session parameters the session starts with, as its `set.` parameters give them. */
        array $sessionParameters = [],
        /** The servers after the first that hold the same data. */
        array $furtherAddresses = [],
        /** `writable`, `prefer-writable`, `read-only`, `prefer-read-only` or `nearest`. */
        ?string $reads = null,
        /** Seconds the data of a declared read may be behind, 0.001 to 3600 in whole milliseconds; null for current data. */
        public ?float $staleness = null,
        /** Whether the client stays on its one address whatever that server tells of a group, or null when the URL does not say. */
        public ?bool $direct = null,
        /** The only server group the client accepts. */
        public ?Uuid $group = null,
    ) {
        $first = new ServerAddress($host, $port);
        $this->host = $host;
        $this->port = $port;
        $this->addresses = self::distinct([$first, ...array_values($furtherAddresses)]);
        if ($user === '') {
            throw new UrlException(UrlRule::User, 'A user name is never empty.');
        }
        foreach ([$user, $password, $database] as $text) {
            if ($text !== null && !Text::isUtf8($text)) {
                throw new UrlException(UrlRule::Utf8, 'A user name, a password and a database are strict UTF-8.');
            }
        }
        $this->secret = self::hidden($password);
        $this->fingerprints = self::canonicalFingerprints($fingerprint === null ? [] : (array) $fingerprint, $tls, \count($this->addresses));
        $this->fingerprint = $this->fingerprints[0] ?? null;
        $this->reads = $reads === null ? null : (Reads::tryFrom($reads) ?? throw new UrlException(UrlRule::Reads, self::READS))->value;
        if ($staleness !== null && Staleness::milliseconds($staleness) === null) {
            throw new UrlException(UrlRule::Staleness, 'The age of a declared read is 0.001 to 3600 seconds, in whole milliseconds.');
        }
        if ($direct === true && $furtherAddresses !== []) {
            throw new UrlException(UrlRule::Direct, 'A client stays on one address, so direct is given with one alone.');
        }
        if ($group?->isNil() === true) {
            throw new UrlException(UrlRule::Group, 'A server group is never the all-zero GUID.');
        }
        try {
            $this->sessionParameters = SessionParameter::ordered($sessionParameters);
        } catch (ValueException $error) {
            throw new UrlException(UrlRule::Set, $error->getMessage());
        }
    }

    /**
     * Read a connection URL, refusing, before any connection opens, a URL the grammar does not define: another scheme,
     * a query parameter it does not know, one named twice or with a value it does not allow, a fingerprint on a `tcp://`
     * URL, a session parameter without a value, given twice or that no server takes, more than 64 of them, an address
     * given twice, more than 64 of them, a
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
        $addresses = array_map(static function (#[\SensitiveParameter] string $text): ServerAddress {
            [$host, $port] = self::hostAndPort($text);
            return new ServerAddress($host, $port);
        }, explode(',', $hostAndPort));
        $user = $userText === null ? null : self::decode($userText, 'user name');
        $password = $passwordText === null ? null : self::decode($passwordText, 'password');
        $database = self::decode($path, 'database');
        [$given, $sessionParameters] = $query === null ? [[], []] : self::queryOf($query);
        $direct = $given['direct'] ?? null;
        if ($direct !== null && $direct !== 'true' && $direct !== 'false') {
            throw new UrlException(UrlRule::Direct, "A connection URL's direct is true or false.");
        }
        return new self(
            $tls,
            $addresses[0]->host,
            $addresses[0]->port,
            $user,
            $password,
            $database,
            isset($given['fingerprint']) ? explode(',', self::decode($given['fingerprint'], 'fingerprint')) : null,
            $sessionParameters,
            \array_slice($addresses, 1),
            $given['reads'] ?? null,
            isset($given['staleness']) ? self::staleness($given['staleness']) : null,
            $direct === null ? null : $direct === 'true',
            isset($given['group']) ? self::groupOf($given['group']) : null,
        );
    }

    /**
     * What a URL's query, its text after the `?`, gives: the text of each parameter it may name once, by its name, as
     * written, and the session parameters its `set.` parameters give.
     *
     * @return array{array<string, string>, list<SessionParameter>}
     */
    private static function queryOf(#[\SensitiveParameter] string $query): array
    {
        $given = [];
        $sessionParameters = [];
        foreach (explode('&', $query) as $parameter) {
            $equals = strpos($parameter, '=');
            if (str_starts_with($parameter, 'set.')) {
                $sessionParameters[] = self::sessionParameter($parameter, $equals);
                continue;
            }
            $name = $equals === false ? $parameter : substr($parameter, 0, $equals);
            if (!\in_array($name, ['fingerprint', 'reads', 'staleness', 'direct', 'group'], true)) {
                throw new UrlException(UrlRule::Query, "A connection URL's query holds only fingerprint, reads, staleness, direct, group and set.<name> parameters, named in lower case; percent-encode a ? in credentials as %3F.");
            }
            if (isset($given[$name])) {
                throw new UrlException(UrlRule::Duplicate, \sprintf('A connection URL names its %s once.', $name));
            }
            $given[$name] = $equals === false ? '' : substr($parameter, $equals + 1);
        }
        return [$given, $sessionParameters];
    }

    /** The seconds a `staleness` names: 1 to 9 ASCII digits and `ms`, `s`, `m` or `h`. */
    private static function staleness(string $text): float
    {
        if (preg_match('/\A([0-9]{1,9})(ms|s|m|h)\z/', $text, $match) !== 1) {
            throw new UrlException(UrlRule::Staleness, "A connection URL's staleness is 1 to 9 ASCII digits and ms, s, m or h, from 1ms to 1h.");
        }
        return (int) $match[1] * ['ms' => 1, 's' => 1000, 'm' => 60_000, 'h' => 3_600_000][$match[2]] / 1000;
    }

    private static function groupOf(string $text): Uuid
    {
        if (preg_match('/\A[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}\z/', $text) !== 1) {
            throw new UrlException(UrlRule::Group, "A connection URL's group is a GUID of 32 hexadecimal digits written 8-4-4-4-12.");
        }
        return Uuid::parse($text);
    }

    /**
     * @param non-empty-list<ServerAddress> $addresses
     *
     * @return non-empty-list<ServerAddress>
     */
    private static function distinct(array $addresses): array
    {
        if (\count($addresses) > self::MAX_ADDRESSES) {
            throw new UrlException(UrlRule::Address, \sprintf('%d addresses are more than the %d a connection URL names.', \count($addresses), self::MAX_ADDRESSES));
        }
        $keys = [];
        foreach ($addresses as $address) {
            if (isset($keys[$address->key()])) {
                throw new UrlException(UrlRule::Address, "A connection URL names each server's address once.");
            }
            $keys[$address->key()] = true;
        }
        return $addresses;
    }

    /**
     * @param array<array-key, string> $fingerprints
     *
     * @return list<string>
     */
    private static function canonicalFingerprints(array $fingerprints, bool $tls, int $addresses): array
    {
        if ($fingerprints !== [] && !$tls) {
            throw new UrlException(UrlRule::Tls, 'A tcp:// URL names no fingerprint, since it has no TLS to check one; use tcps://.');
        }
        $canonical = [];
        foreach ($fingerprints as $fingerprint) {
            $bytes = CertificateFingerprint::parse($fingerprint)
                ?? throw new UrlException(UrlRule::Fingerprint, "A connection URL's fingerprint is 64 hexadecimal digits, with an optional : between two pairs.");
            $canonical[] = CertificateFingerprint::canonical($bytes);
        }
        if (\count(array_unique($canonical)) !== \count($canonical) || \count($canonical) > ($addresses === 1 ? 1 : self::MAX_ADDRESSES)) {
            throw new UrlException(UrlRule::Fingerprint, 'A connection URL names one fingerprint for one address, and up to 64 different ones for several.');
        }
        return $canonical;
    }

    /** The session parameter a `set.<name>=<value>` of the query gives, its name and value percent-decoded. */
    private static function sessionParameter(#[\SensitiveParameter] string $parameter, int|false $equals): SessionParameter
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

    /**
     * The URL of one of the servers this one leads to, at `$address`, with what else it says of a session. It names no
     * fingerprint, since this one's are those of all its servers together.
     *
     * @internal
     */
    public function at(ServerAddress $address): self
    {
        if (\count($this->addresses) === 1 && $address->key() === $this->addresses[0]->key()) {
            return $this;
        }
        return new self($this->tls, $address->host, $address->port, $this->user, $this->password, $this->database, null, $this->sessionParameters);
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
            'addresses' => array_map(strval(...), $this->addresses),
            'user' => $this->user,
            'password' => $this->secret === null ? null : '********',
            'database' => $this->database,
            'fingerprint' => $this->fingerprint,
            'fingerprints' => $this->fingerprints,
            'reads' => $this->reads,
            'staleness' => $this->staleness,
            'direct' => $this->direct,
            'group' => $this->group?->toString(),
            'sessionParameters' => $this->sessionParameters,
        ];
    }

    /**
     * @return array{string, int}
     */
    private static function hostAndPort(#[\SensitiveParameter] string $text): array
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
                throw new UrlException(UrlRule::Ipv6, "A connection URL's bracketed host is no IPv6 address.");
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
            throw new UrlException(UrlRule::Host, "A connection URL's host holds a character a host cannot hold.");
        }
        if (!Text::isUtf8($host)) {
            throw new UrlException(UrlRule::Utf8, "A connection URL's host is not strict UTF-8.");
        }
        return [$host, $colon === false ? self::DEFAULT_PORT : self::port(substr($text, $colon + 1))];
    }

    private static function port(#[\SensitiveParameter] string $text): int
    {
        if (preg_match('/\A[0-9]{1,5}\z/', $text) !== 1 || (int) $text < 1 || (int) $text > 65535) {
            // The text is never quoted: a password whose / or ? is not percent-encoded is read as one.
            throw new UrlException(UrlRule::Port, "A connection URL's port is 1 to 5 ASCII digits naming 1 to 65535.");
        }
        return (int) $text;
    }

    /** Percent-decode: `%` and two hexadecimal digits are one byte, every other character its own UTF-8. */
    private static function decode(#[\SensitiveParameter] string $text, string $what): string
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
