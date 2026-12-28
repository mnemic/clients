<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\Exception\ProtocolException;
use Mnemic\Internal\Binary;
use Mnemic\Protocol\ClientFrames;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\Event\RequestFailed;
use Mnemic\Protocol\Feature;
use Mnemic\Protocol\Opcode;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Tests\Support\Harness;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\KitFrames;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Every frame of the kit's `frames.json`: client frames build to their bytes, server frames parse to their fields, and
 * every malformed payload is refused by its parser.
 */
final class FramesKitTest extends TestCase
{
    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function clientFrames(): array
    {
        return array_filter(Kit::cases('frames.json', 'frames'), static fn(array $case): bool => $case[0]['direction'] === 'client');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function serverFrames(): array
    {
        return array_filter(Kit::cases('frames.json', 'frames'), static fn(array $case): bool => $case[0]['direction'] === 'server');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function malformed(): array
    {
        return Kit::cases('frames.json', 'malformed');
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('clientFrames')]
    public function testClientFrameBuildsToItsBytes(array $entry): void
    {
        $opcode = Kit::int($entry['opcode']);
        $fields = Kit::object($entry['fields']);
        $body = match (Opcode::from($opcode)) {
            Opcode::Connect => ClientFrames::connect(
                Kit::int($fields['requestId']),
                Kit::string($fields['dbName']),
                Kit::string($fields['user']),
                Kit::string($fields['password']),
                Kit::int($fields['features'] ?? 0),
            ),
            Opcode::ConnectWithSessionParameters => ClientFrames::connectWithSessionParameters(
                Kit::int($fields['requestId']),
                Kit::string($fields['dbName']),
                Kit::string($fields['user']),
                Kit::string($fields['password']),
                KitFrames::sessionParameters($fields),
                Kit::int($fields['features']),
            ),
            Opcode::ResetSession => ClientFrames::resetSession(Kit::int($fields['requestId'])),
            Opcode::CancelRequest => ClientFrames::cancelRequest(Kit::int($fields['targetRequestId'])),
            Opcode::Ping => ClientFrames::ping(Kit::bytes($fields['payload'])),
            Opcode::ExecuteMql => $this->executeMql($fields),
            default => self::fail('No client frame ' . $opcode),
        };
        self::assertSame(Kit::string($entry['payload']), bin2hex($body));
        self::assertSame(Kit::string($entry['frame']), bin2hex(ClientFrames::frame($opcode, $body)));
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('serverFrames')]
    public function testServerFrameParsesToItsFields(array $entry): void
    {
        $opcode = Kit::int($entry['opcode']);
        $body = Kit::bytes($entry['payload']);
        $fields = Kit::object($entry['fields']);
        self::assertSame(Kit::string($entry['frame']), bin2hex(ClientFrames::frame($opcode, $body)));
        $answers = $entry['answers'] ?? (\array_key_exists('protocolVersion', $fields) ? 'Connect' : 'ResetSession');
        $parsed = KitFrames::parse($opcode, $body, Kit::string($answers));
        $properties = get_object_vars($parsed);
        foreach ($fields as $name => $expected) {
            self::assertArrayHasKey($name, $properties, $name . ' is no field of ' . $parsed::class);
            [$want, $got] = KitFrames::comparable($parsed, $name, $expected, $properties[$name]);
            self::assertSame($want, $got, $name);
        }
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('malformed')]
    public function testParserRefusesTheMalformedPayload(array $entry): void
    {
        $this->expectException(ProtocolException::class);
        $answers = isset($entry['answers']) ? Kit::string($entry['answers']) : 'Connect';
        KitFrames::parse(Kit::int($entry['opcode']), Kit::bytes($entry['payload']), $answers);
    }

    /**
     * A malformed payload received on a connection faults it, whatever awaits it, and fails the request it found
     * pending with the protocol fault.
     *
     * @param array<string, mixed> $entry
     */
    #[DataProvider('malformed')]
    public function testTheMalformedPayloadFaultsTheConnection(array $entry): void
    {
        $harness = new Harness();
        $body = Kit::bytes($entry['payload']);
        $opcode = Opcode::from(Kit::int($entry['opcode']));
        $answers = $entry['answers'] ?? null;
        if ($answers === 'Connect') {
            $requestId = $harness->connect(features: Feature::READ);
            $harness->written();
        } else {
            $harness->connected();
            if ($answers === 'ResetSession') {
                $requestId = $harness->core->resetSession();
                $harness->written();
            } elseif (\in_array($opcode, [Opcode::MqlOk, Opcode::ResultEnd, Opcode::Error, Opcode::StatementAnnotations], true)) {
                $requestId = Binary::u32($body, 0);
                $options = new RequestOptions(reportCommitOutcome: $answers === KitFrames::ASKED_OUTCOME);
                while (($current = $harness->execute(options: $options)) !== $requestId) {
                    $harness->written();
                    $harness->server(Harness::mqlOk($current));
                }
                $harness->written();
                if ($opcode === Opcode::ResultEnd) {
                    $harness->server(Harness::resultSchema($requestId, Harness::INT32_ID_SCHEMA));
                }
            } else {
                // Route the subscription the payload names, of the kind its push needs, so the push reaches routing;
                // an identifier no MqlOk can carry routes another, and the push is refused on its own.
                $length = \strlen($body) >= 2 ? Binary::u16($body, 0) : 0;
                $subscriptionId = !\in_array($opcode, [Opcode::SessionEnded, Opcode::ServerGroup], true) && $length >= 1 && $length <= 255 ? substr($body, 2, $length) : 's';
                $subscribe = $harness->execute('SUBSCRIBE TO [Shop].[Orders]');
                $harness->written();
                $kind = $opcode === Opcode::PluginNotification ? 3 : 1;
                $harness->server(Harness::mqlOk($subscribe, state: 0x10, subscriptionId: $subscriptionId, subscriptionKind: $kind));
                $requestId = $harness->execute();
                $harness->written();
            }
        }
        $events = $harness->server(ClientFrames::frame($opcode->value, $body));
        $last = $events[\count($events) - 1];
        self::assertInstanceOf(ConnectionClosed::class, $last);
        self::assertInstanceOf(ProtocolException::class, $last->error);
        $failed = array_values(array_filter($events, static fn(object $event): bool => $event instanceof RequestFailed));
        self::assertSame([$requestId], array_map(static fn(RequestFailed $event): int => $event->requestId, $failed));
        self::assertInstanceOf(ProtocolException::class, $failed[0]->error);
    }

    /**
     * @param array<string, mixed> $fields
     */
    private function executeMql(array $fields): string
    {
        $options = KitFrames::options($fields);
        self::assertSame(Kit::int($fields['flags']), $options->flags());
        return ClientFrames::executeMql(
            Kit::int($fields['requestId']),
            Kit::string($fields['mql']),
            KitFrames::parameters($fields),
            $options,
        );
    }
}
