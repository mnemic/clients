<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionUrl;
use Mnemic\Exception\UrlException;
use Mnemic\Exception\UrlRule;
use PHPUnit\Framework\TestCase;

/**
 * What the kit's `urls.json` cannot hold: text that is not UTF-8 before any decoding, which a PHP string can carry, the
 * password kept out of a dump, and a URL built from its parts, its fingerprint among them, held to the same rules.
 */
final class ConnectionUrlTest extends TestCase
{
    public function testRawBytesThatAreNotUtf8BreakTheUtf8Rule(): void
    {
        $refused = [];
        foreach (["tcp://u:p@h/d\xFF", "tcp://u\xC3:p@h/db", "tcp://u:p\x80@h/db", "tcp://h\xFF/db"] as $url) {
            try {
                ConnectionUrl::parse($url);
            } catch (UrlException $error) {
                $refused[] = $error->rule;
            }
        }
        self::assertSame([UrlRule::Utf8, UrlRule::Utf8, UrlRule::Utf8, UrlRule::Utf8], $refused);
    }

    public function testADumpLeavesThePasswordOut(): void
    {
        $url = ConnectionUrl::parse('tcps://app:s3cret@db.example.com/shop');
        self::assertSame('********', $url->__debugInfo()['password']);
        self::assertStringNotContainsString('s3cret', print_r($url, true));
        self::assertSame('s3cret', $url->password);
    }

    public function testAUrlBuiltFromItsPartsIsHeldToTheSameRules(): void
    {
        self::assertTrue((new ConnectionUrl(false, '::1', 5150, 'sa', '', ' '))->isServerLevel());
        $refused = [];
        foreach ([[true, '', 5150, null], [true, 'h', 0, null], [true, 'h', 65536, null], [true, 'h', 5150, '']] as [$tls, $host, $port, $user]) {
            try {
                new ConnectionUrl($tls, $host, $port, $user);
            } catch (UrlException $error) {
                $refused[] = $error->rule;
            }
        }
        self::assertSame([UrlRule::Host, UrlRule::Port, UrlRule::Port, UrlRule::User], $refused);
    }

    public function testAFingerprintGivenAsAPartIsHeldToTheUrlsGrammarAndKeptInItsCanonicalText(): void
    {
        $spelled = implode(':', str_split(str_repeat('ab', 32), 2));
        $url = new ConnectionUrl(true, 'db.example.com', fingerprint: $spelled);
        self::assertSame(str_repeat('AB', 32), $url->fingerprint);
        self::assertSame(str_repeat('AB', 32), $url->__debugInfo()['fingerprint']);
        self::assertNull((new ConnectionUrl(true, 'db.example.com'))->fingerprint);
        $refused = [];
        foreach ([[false, $spelled], [true, ''], [true, str_repeat('ab', 31)], [true, implode(' ', str_split(str_repeat('ab', 32), 2))]] as [$tls, $fingerprint]) {
            try {
                new ConnectionUrl($tls, 'db.example.com', fingerprint: $fingerprint);
            } catch (UrlException $error) {
                $refused[] = $error->rule;
            }
        }
        self::assertSame([UrlRule::Tls, UrlRule::Fingerprint, UrlRule::Fingerprint, UrlRule::Fingerprint], $refused);
    }

    public function testAFragmentAfterAFingerprintBreaksTheFragmentRule(): void
    {
        try {
            ConnectionUrl::parse('tcps://h/db?fingerprint=' . str_repeat('AB', 32) . '#x');
            self::fail('A URL with a fragment was read.');
        } catch (UrlException $error) {
            self::assertSame(UrlRule::Fragment, $error->rule);
        }
    }

    public function testAHostThatIsAnAddressIsReadToItsBytesByTheUrlsOwnRules(): void
    {
        $cases = [
            '127.0.0.1' => '7f000001',
            '::1' => '00000000000000000000000000000001',
            '2001:db8::1' => '20010db8000000000000000000000001',
            '::ffff:192.0.2.1' => '00000000000000000000ffffc0000201',
            '1:2:3:4:5:6:7:8' => '00010002000300040005000600070008',
            'FE80:0:0:0:0:0:0:1' => 'fe800000000000000000000000000001',
        ];
        foreach ($cases as $host => $hex) {
            self::assertSame($hex, bin2hex((string) ConnectionUrl::addressBytes($host)), $host);
        }
        foreach (['db.example.com', 'localhost', '1.2.3.04', '256.1.1.1', '1.2.3', '::1::', ''] as $name) {
            self::assertNull(ConnectionUrl::addressBytes($name), $name);
        }
    }
}
