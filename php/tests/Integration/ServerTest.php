<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Integration;

use Mnemic\Bytes;
use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\CertificateException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\UserException;
use Mnemic\TimeOnly;
use Mnemic\TlsOptions;
use Mnemic\Typed;
use Mnemic\Uuid;
use Mnemic\Vector;

/**
 * The client against a live server: refused credentials and databases, a TLS connection trusted by the fingerprint the
 * server logs, given in the options or the URL, and the fingerprints it refuses, a value of every scalar type through a
 * parameter and back, and cancellation by a timeout, a handle and before sending.
 */
final class ServerTest extends IntegrationTestCase
{
    public function testAWrongPasswordIsRefused(): void
    {
        $url = self::url('');
        try {
            Connection::connect($url, new ConnectionOptions(password: ($url->password ?? '') . '-wrong'));
            self::fail('A wrong password connected.');
        } catch (UserException $error) {
            self::assertSame('AUTHENTICATION_FAILED', $error->errorCode);
        }
    }

    public function testAnotherUsersConnectToADatabaseThatDoesNotExistIsRefused(): void
    {
        $server = $this->connect();
        $user = self::unique('php_user');
        $password = 'Php-user-password-' . self::unique('p');
        $server->execute('CREATE USER [' . $user . '] WITH PASSWORD @password', ['password' => $password]);
        try {
            Connection::connect(self::url(self::unique('php_missing')), new ConnectionOptions(user: $user, password: $password));
            self::fail('A user who is not the administrator created a database.');
        } catch (UserException $error) {
            self::assertSame('INSUFFICIENT_PRIVILEGE', $error->errorCode);
        } finally {
            $server->execute('DROP USER [' . $user . ']');
        }
    }

    public function testATlsServerIsTrustedByTheFingerprintItLogsInTheOptionsOrTheUrl(): void
    {
        $connection = Connection::connect(self::tlsUrl(), new ConnectionOptions(tls: new TlsOptions(fingerprint: self::fingerprint())));
        self::assertGreaterThan(0.0, $connection->ping(5.0));
        self::assertSame(\Mnemic\OutcomeKind::Rows, $connection->execute('LIST DATABASE')->kind);
        $connection->close();

        $url = rtrim(self::environment('MNEMIC_TEST_TLS_URL'), '/') . '/?fingerprint=' . implode(':', str_split(strtolower(self::fingerprint()), 2));
        $connection = Connection::connect($url);
        self::assertGreaterThan(0.0, $connection->ping(5.0));
        $connection->close();
    }

    public function testAnotherFingerprintIsRefusedAndSoIsTheHashOfTheWholeCertificate(): void
    {
        $fingerprint = self::fingerprint();
        $wrong = ($fingerprint[0] === '0' ? '1' : '0') . substr($fingerprint, 1);
        try {
            Connection::connect(self::tlsUrl(), new ConnectionOptions(tls: new TlsOptions(fingerprint: $wrong)));
            self::fail('Another fingerprint was accepted.');
        } catch (CertificateException $error) {
            self::assertStringContainsString('the connection trusts', $error->getMessage());
        }
        self::assertTrue(openssl_x509_export(self::tlsCertificate(), $pem));
        self::assertIsString($pem);
        $whole = hash('sha256', (string) base64_decode((string) preg_replace('/-----[A-Z ]+-----|[\t\n\x0B\f\r ]+/', '', $pem), true));
        try {
            Connection::connect(self::tlsUrl(), new ConnectionOptions(tls: new TlsOptions(fingerprint: $whole)));
            self::fail("The hash of the whole certificate was accepted as its public key's fingerprint.");
        } catch (CertificateException $error) {
            self::assertStringContainsString('fingerprint is ' . $fingerprint, $error->getMessage());
        }
        $this->expectException(ConnectionFailedException::class);
        Connection::connect(self::tlsUrl());
    }

    public function testAValueOfEveryScalarTypeTravelsAsAParameterAndBackExactly(): void
    {
        $connection = $this->prepared('php_values', [
            'BEGIN MIGRATION 0',
            'CREATE COLLECTION [App].[Items] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Price] DECIMAL, [At] DATETIME, [Day] DATEONLY, [Time] TIMEONLY, [Uid] GUID, [Vec] VECTOR(2), [Data] BYTES, [F32] FLOAT32, [Text] STRING)',
            'COMMIT MIGRATION',
        ]);
        $values = [
            'id' => 9_007_199_254_740_993,
            'price' => Decimal::parse('-0.00'),
            'at' => DateTime::parse('2024-06-15T10:30:45.1234567-08:30'),
            'day' => DateOnly::of(2024, 2, 29),
            'time' => TimeOnly::parse('12:34:56.7890123'),
            'uid' => Uuid::parse('0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13'),
            'vec' => new Vector([0.25, -1.0]),
            'data' => new Bytes("\x00\xFF"),
            'f32' => Typed::float32(0.1, nearest: true),
            'text' => "Grüße \u{1F600}",
        ];
        $outcome = $connection->execute('INSERT INTO [App].[Items] ([Id]: @id, [Price]: @price, [At]: @at, [Day]: @day, [Time]: @time, [Uid]: @uid, [Vec]: @vec, [Data]: @data, [F32]: @f32, [Text]: @text)', $values);
        self::assertSame(1, $outcome->affectedCount);
        $rows = $connection->query('FROM [App].[Items] WHERE [Id] = @id SELECT [Id], [Price], [At], [Day], [Time], [Uid], [Vec], [Data], [F32], [Text]', ['id' => $values['id']])->toList();
        self::assertCount(1, $rows);
        $row = $rows[0];
        self::assertSame($values['id'], $row['Id']);
        $price = $row['Price'];
        self::assertInstanceOf(Decimal::class, $price);
        self::assertSame('-0.00', $price->toString());
        $at = $row['At'];
        self::assertInstanceOf(DateTime::class, $at);
        self::assertTrue($values['at']->equals($at));
        $day = $row['Day'];
        self::assertInstanceOf(DateOnly::class, $day);
        self::assertTrue($values['day']->equals($day));
        $time = $row['Time'];
        self::assertInstanceOf(TimeOnly::class, $time);
        self::assertTrue($values['time']->equals($time));
        $uid = $row['Uid'];
        self::assertInstanceOf(Uuid::class, $uid);
        self::assertTrue($values['uid']->equals($uid));
        $vector = $row['Vec'];
        self::assertInstanceOf(Vector::class, $vector);
        self::assertTrue($values['vec']->equals($vector));
        $data = $row['Data'];
        self::assertInstanceOf(Bytes::class, $data);
        self::assertTrue($values['data']->equals($data));
        self::assertSame(\Mnemic\Internal\Float32::nearest(0.1), $row['F32']);
        self::assertSame($values['text'], $row['Text']);
        try {
            $connection->execute('FROM [App].[Missing]');
            self::fail('A missing collection was read.');
        } catch (UserException $error) {
            self::assertSame('COLLECTION_NOT_FOUND', $error->errorCode);
        }
    }

    public function testATimeoutAHandleAndAHandleCancelledBeforehandCancelAStatement(): void
    {
        $connection = $this->connect($this->database('php_cancel'));
        $slow = 'FROM SERIES 0 TO 2000000000 [s] WHERE [Value] < 0 SELECT COUNT(*) AS [Count]';
        try {
            $connection->execute($slow, timeout: 0.2);
            self::fail('A statement past its timeout returned.');
        } catch (RequestTimeoutException $error) {
            self::assertTrue($error->written);
            self::assertSame('CANCELLED', $error->server?->errorCode);
        }
        $cancel = new CancelHandle();
        $cancel->cancel();
        try {
            $connection->execute('INSERT INTO [App].[Items] ([Id]: 2)', cancel: $cancel);
            self::fail('A statement given a cancelled handle was sent.');
        } catch (CancelledException $error) {
            self::assertFalse($error->written);
        }
        self::assertGreaterThan(0.0, $connection->ping(5.0));
    }

    /**
     * The values at the ends of their types' ranges travel as parameters and back as they were sent, bit for bit:
     * decimals at the largest magnitude and at scale 28, a negative zero among them, instants and dates at the ends of
     * years 1 to 9999 with the widest offsets, every integer type's least and largest value, the floats' signed zeros,
     * NaN, infinities and the least binary32 subnormal, empty text and bytes, text holding NUL and a vector of one
     * component; and arrays empty at every level, never NULL.
     */
    public function testValuesAtTheEndsOfTheirRangesTravelAsParametersAndBackExactly(): void
    {
        $connection = $this->prepared('php_extremes', [
            'BEGIN MIGRATION 0',
            'CREATE COLLECTION [App].[Lists] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Nested] ARRAY ARRAY INT32, [Texts] ARRAY STRING)',
            'COMMIT MIGRATION',
        ]);
        $values = [
            Decimal::parse('79228162514264337593543950335'),
            Decimal::parse('-79228162514264337593543950335'),
            Decimal::parse('7.9228162514264337593543950335'),
            Decimal::parse('0.0000000000000000000000000001'),
            Decimal::parse('-0.0000000000000000000000000000'),
            new DateTime(0, 0),
            DateTime::parse('9999-12-31T23:59:59.9999999Z'),
            DateTime::parse('0001-01-01T14:00:00+14:00'),
            DateTime::parse('9999-12-31T09:59:59.9999999-14:00'),
            DateOnly::of(1, 1, 1),
            DateOnly::of(9999, 12, 31),
            TimeOnly::parse('23:59:59.9999999'),
            Typed::int8(-128), Typed::int8(127), Typed::int16(-32768), Typed::int16(32767),
            Typed::int32(-2147483648), Typed::int32(2147483647), \PHP_INT_MIN, \PHP_INT_MAX,
            -0.0, \NAN, \INF, -\INF,
            Typed::float32(-0.0), Typed::float32(\NAN), Typed::float32(1.401298464324817e-45), Typed::float32(3.4028234663852886e38),
            '', new Bytes(''), "a\0b", new Vector([-0.0]), Uuid::nil(), false,
        ];
        $form = static fn(mixed $value): string => match (true) {
            \is_float($value) => 'float ' . bin2hex(pack('E', $value)),
            $value instanceof Bytes => 'bytes ' . $value->toHex(),
            $value instanceof Vector => 'vector ' . bin2hex($value->toBytes()),
            $value instanceof \Stringable => $value::class . ' ' . $value,
            default => get_debug_type($value) . ' ' . var_export($value, true),
        };
        foreach ($values as $value) {
            $sent = $value instanceof Typed ? $value->value : $value;
            $rows = $connection->query('FROM SERIES 1 TO 2 [s] SELECT @v AS [V]', ['v' => $value])->toList();
            self::assertCount(1, $rows);
            self::assertSame($form($sent), $form($rows[0]['V']));
        }
        $connection->execute("INSERT INTO [App].[Lists] (([Id]: 1, [Nested]: [], [Texts]: []), ([Id]: 2, [Nested]: [[]], [Texts]: ['']), ([Id]: 3, [Nested]: [[], [1, 2], []]), ([Id]: 4))");
        $lists = array_map(static fn($row): array => $row->toArray(), $connection->query('FROM [App].[Lists] ORDER BY [Id] SELECT [Nested], [Texts]')->toList());
        self::assertSame([
            ['Nested' => [], 'Texts' => []],
            ['Nested' => [[]], 'Texts' => ['']],
            ['Nested' => [[], [1, 2], []], 'Texts' => null],
            ['Nested' => null, 'Texts' => null],
        ], $lists);
    }
}
