<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Telemetry;

use Mnemic\Internal\Socket;
use Mnemic\Mql\Scanner;

/**
 * One measured operation by the conventions' attributes.
 */
final readonly class Operation
{
    public function __construct(
        /**
         * `db.operation.name`: the statement's leading keyword as the statement writes it, the run of ASCII letters and
         * `_` its first word begins with past comments and the white space MQL skips, such as `FROM` or `insert`; for a
         * batch of two or more `BATCH` and the keyword they all begin with, or `BATCH` alone, and `BATCH` for an empty
         * batch; null for a statement that begins with no word, as one does that begins with a digit or a no-break
         * space.
         */
        public ?string $name,
        /** `db.namespace`, the bound database; null on a server-level connection. */
        public ?string $namespace,
        /** `server.address`, the host as the URL writes it, an IPv6 address without its brackets. */
        public string $address,
        /** `server.port`. */
        public int $port,
        /**
         * The statement's text, which an implementation records as `db.query.text` only when the application opts
         * in: a batch's is the text all its statements have, or their texts joined by `; `, and an empty batch has
         * none. It holds parameter names, never values.
         */
        public ?string $text,
        /** `db.operation.batch.size` of a batch of two or more statements or of none, recorded on the span alone. */
        public ?int $batchSize = null,
    ) {}

    /**
     * The operation of one statement.
     *
     * @internal
     */
    public static function statement(?string $namespace, string $address, int $port, string $text): self
    {
        return new self(self::nameOf($text), $namespace, $address, $port, $text);
    }

    /**
     * The operation of a batch: `BATCH`, with the keyword all of two or more statements begin with, and a batch of one
     * as its statement.
     *
     * @internal
     *
     * @param list<string> $texts
     */
    public static function batch(?string $namespace, string $address, int $port, array $texts): self
    {
        if ($texts === []) {
            return new self('BATCH', $namespace, $address, $port, null, 0);
        }
        if (\count($texts) === 1) {
            return self::statement($namespace, $address, $port, $texts[0]);
        }
        $keyword = self::nameOf($texts[0]);
        $shared = $keyword !== null;
        foreach ($texts as $text) {
            $shared = $shared && self::nameOf($text) === $keyword;
        }
        $same = \count(array_unique($texts)) === 1;
        return new self(
            $shared ? 'BATCH ' . $keyword : 'BATCH',
            $namespace,
            $address,
            $port,
            $same ? $texts[0] : implode('; ', $texts),
            \count($texts),
        );
    }

    /**
     * The leading keyword of a statement as it writes it: the run of ASCII letters and `_` its first word begins
     * with, or null when it begins with no word.
     */
    public static function nameOf(string $text): ?string
    {
        $word = Scanner::leadingWord($text);
        if ($word === null) {
            return null;
        }
        $length = strcspn($word, '0123456789');
        return substr($word, 0, $length);
    }

    /**
     * The span's name, `{db.operation.name} {target}`, the target being `db.namespace` or, on a server-level
     * connection, the server as a URL's authority writes it, an IPv6 address in brackets; the target alone for an
     * operation without a leading keyword.
     */
    public function spanName(): string
    {
        $target = $this->namespace ?? Socket::authority($this->address, $this->port);
        return $this->name === null ? $target : $this->name . ' ' . $target;
    }
}
