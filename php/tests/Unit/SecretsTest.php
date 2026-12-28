<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\Exception\UrlException;
use Mnemic\Internal\ConnectPlan;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\Internal\ConnectRequest;
use Mnemic\TlsOptions;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * No view of what holds a password shows it: a dump, an export, a serialization, a message or a stack trace.
 */
final class SecretsTest extends TestCase
{
    private const string SECRET = 'kit-hush-hush';

    /** @return array<string, array{\Closure(): object}> */
    public static function holders(): array
    {
        $url = static fn(): ConnectionUrl => ConnectionUrl::parse('tcp://app:' . self::SECRET . '@a.test,b.test/shop');
        return [
            'a URL' => [$url],
            'the options' => [static fn(): object => new ConnectionOptions(password: self::SECRET)],
            'the pool\'s options' => [static fn(): object => new PoolOptions(new ConnectionOptions(password: self::SECRET))],
            'a pool' => [static fn(): object => new Pool($url())],
            'the TLS options' => [static fn(): object => new TlsOptions(certificate: 'client.pem', passphrase: self::SECRET)],
            'what a Connect is planned with' => [static fn(): object => ConnectPlan::resolve($url(), new ConnectionOptions())],
            'what a Connect carries' => [static fn(): object => new ConnectRequest('shop', 'app', self::SECRET, 0, [])],
        ];
    }

    /** @param \Closure(): object $make */
    #[DataProvider('holders')]
    public function testNoViewOfAnObjectShowsItsSecret(\Closure $make): void
    {
        $object = $make();
        ob_start();
        var_dump($object);
        $views = ['var_dump' => (string) ob_get_clean(), 'print_r' => print_r($object, true), 'var_export' => var_export($object, true), 'json' => (string) json_encode($object, \JSON_PARTIAL_OUTPUT_ON_ERROR)];
        try {
            $views['serialize'] = serialize($object);
        } catch (\Exception $refused) {
            $views['serialize'] = $refused->getMessage();
        }
        ob_start();
        var_dump([$object]);
        $views['nested var_dump'] = (string) ob_get_clean();
        foreach ($views as $view => $text) {
            self::assertStringNotContainsString(self::SECRET, $text, $view);
        }
    }

    public function testTheOwnerOfASecretStillReadsIt(): void
    {
        $url = ConnectionUrl::parse('tcp://app:' . self::SECRET . '@a.test/shop');
        self::assertSame(self::SECRET, $url->password);
        self::assertTrue(isset($url->password));
        self::assertFalse(isset(ConnectionUrl::parse('tcp://app@a.test/shop')->password));
        self::assertSame(self::SECRET, (new ConnectionOptions(password: self::SECRET))->password);
        self::assertSame(self::SECRET, (new TlsOptions(certificate: 'client.pem', passphrase: self::SECRET))->passphrase);
    }

    /** @return array<string, array{string}> */
    public static function refusedUrls(): array
    {
        return array_combine($urls = [
            'tcp://app:' . self::SECRET . '/x@a.test/shop',
            'tcp://app:' . self::SECRET . '?x@a.test/shop',
            'tcp://app:' . self::SECRET . '@a.test@b.test/shop',
            'tcp://app:' . self::SECRET . '%zz@a.test/shop',
            'tcp://app:' . self::SECRET . '@a.test:x/shop',
            'tcp://app:1,[' . self::SECRET . '/x@a.test/shop',
            'tcp://app:1,[' . self::SECRET . ']/x@a.test/shop',
            'tcp://app:1,' . self::SECRET . '[/x@a.test/shop',
            'tcp://app:' . self::SECRET . '@a.test,a.test/shop',
            'tcp://app:' . self::SECRET . '@a.test/shop?reads=x',
        ], array_map(static fn(string $url): array => [$url], $urls));
    }

    #[DataProvider('refusedUrls')]
    public function testARefusedUrlNeverQuotesItsPassword(string $url): void
    {
        try {
            ConnectionUrl::parse($url);
        } catch (UrlException $refused) {
            self::assertStringNotContainsString(self::SECRET, $refused->getMessage());
            foreach ($refused->getTrace() as $frame) {
                if (str_starts_with($frame['class'] ?? '', 'Mnemic\\') && $frame['class'] !== self::class) {
                    self::assertStringNotContainsString(self::SECRET, print_r($frame['args'] ?? [], true));
                }
            }
            return;
        }
        self::fail('The URL was accepted.');
    }
}
