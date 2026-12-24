<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\ConnectionUrl;
use Mnemic\Exception\UrlException;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Every URL of the kit's `urls.json`: each accepted one read to its parts, its certificate fingerprint among them, and
 * each refused one refused before any connection, naming the rule it breaks.
 */
final class UrlsKitTest extends TestCase
{
    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function accepted(): array
    {
        return Kit::cases('urls.json', 'accepted');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function refused(): array
    {
        return Kit::cases('urls.json', 'refused');
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('accepted')]
    public function testAnAcceptedUrlReadsToItsParts(array $entry): void
    {
        $url = ConnectionUrl::parse(Kit::string($entry['url']));
        self::assertSame($entry['scheme'], $url->scheme());
        self::assertSame($entry['scheme'] === 'tcps', $url->tls);
        self::assertSame($entry['user'], $url->user);
        self::assertSame($entry['password'], $url->password);
        self::assertSame($entry['host'], $url->host);
        self::assertSame($entry['port'], $url->port);
        self::assertSame($entry['database'], $url->database);
        self::assertSame($entry['serverLevel'], $url->isServerLevel());
        // The client keeps a fingerprint as the kit writes it, its 64 digits in upper case, so equal texts are equal bytes.
        self::assertSame($entry['fingerprint'], $url->fingerprint);
        self::assertEquals(
            array_map(static fn(array $given): array => $given + ['optional' => false], array_map(Kit::object(...), Kit::list($entry['sessionParameters'] ?? []))),
            array_map(get_object_vars(...), $url->sessionParameters),
        );
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('refused')]
    public function testARefusedUrlNamesTheRuleItBreaks(array $entry): void
    {
        try {
            ConnectionUrl::parse(Kit::string($entry['url']));
        } catch (UrlException $refused) {
            self::assertSame($entry['rule'], $refused->rule->value);
            return;
        }
        self::fail('The URL was accepted.');
    }
}
