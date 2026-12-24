<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * The rule of the connection URL grammar a refused URL breaks, by the name the conformance kit's `urls.json` gives it.
 */
enum UrlRule: string
{
    /** Another scheme than `tcp` or `tcps`, or no `://` after it. */
    case Scheme = 'scheme';
    /**
     * A query that holds anything but `fingerprint` and `set.` parameters: a `?` with nothing after it, an empty
     * parameter, or one whose name, as written, neither is `fingerprint` nor begins with `set.` in lower case.
     */
    case Query = 'query';
    /** A `#`. */
    case Fragment = 'fragment';
    /** More than one path segment, a `/` after the database included. */
    case Path = 'path';
    /** A second `@`. */
    case At = 'at';
    /** User information whose user name is empty. */
    case User = 'user';
    /** A `%` that two hexadecimal digits do not follow. */
    case Percent = 'percent';
    /** Text, or percent-decoded bytes, that is not strict UTF-8. */
    case Utf8 = 'utf8';
    /** An empty host, a host holding `[`, `]`, `%` or `@` outside brackets, or a bracketed host followed by no port. */
    case Host = 'host';
    /** A bracketed host that is no IPv6 address, an unclosed `[` included, or that names a zone. */
    case Ipv6 = 'ipv6';
    /** A `:` after the host followed by no port, by anything but 1 to 5 ASCII digits, or by a number outside 1 to 65535. */
    case Port = 'port';
    /**
     * A `fingerprint` parameter whose value, percent-decoded, is not 64 hexadecimal digits with an optional `:` between
     * two pairs, an empty value and a parameter without `=` included.
     */
    case Fingerprint = 'fingerprint';
    /** The `fingerprint` parameter named more than once. */
    case Duplicate = 'duplicate';
    /** A `tcp` URL, its scheme in any case, with a `fingerprint` parameter, which only TLS checks. */
    case Tls = 'tls';
    /**
     * A `set.` parameter without `=`, one whose name, percent-decoded, is not 1 to 127 ASCII letters, digits, `_` and
     * `.` or whose value is over 4,096 bytes, a name another gives too without regard to case, or more than 64 of them.
     */
    case Set = 'set';
}
