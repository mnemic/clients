<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\ErrorClass;
use Mnemic\Internal\Binary;
use Mnemic\Protocol\ClientFrames;
use Mnemic\Protocol\ClientProtocol;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\Event\Event;
use Mnemic\Protocol\Event\RequestFailed;
use Mnemic\Protocol\Feature;
use Mnemic\Protocol\FrameReader;
use Mnemic\Protocol\Opcode;
use Mnemic\Protocol\RequestOptions;

/**
 * One connection's sans-I/O core with everything it wrote and every event it raised, and the server frames a test
 * feeds it: client actions queue bytes that `written` collects, and `server` feeds whole frames once what the core
 * queued was taken, as a transport writes before it reads.
 */
final class Harness
{
    public const string INT32_ID_SCHEMA = "\xFF\x01\x01\x00\x00\x00\x00\x00\x01\x00\x01\x02\x00\x02\x00Id";

    public readonly ClientProtocol $core;
    /** @var list<Event> */
    public array $events = [];
    private string $sent = '';

    public function __construct()
    {
        $this->core = new ClientProtocol();
    }

    public function connect(string $dbName = 'shop', string $user = 'app', string $password = 's3cret', int $features = 0): int
    {
        return $this->core->connect($dbName, $user, $password, $features);
    }

    /**
     * @param array<array-key, mixed> $parameters
     */
    public function execute(string $mql = 'FROM [Kit].[Scalars]', array $parameters = [], ?RequestOptions $options = null): int
    {
        return $this->core->execute($mql, $parameters, $options);
    }

    /** Connect, asking for every feature the core reads, and answer with a Connect-Ok; returns the Connect's identifier. */
    public function connected(string $dbName = 'shop', int $schemaLevel = 0, int $features = Feature::READ): int
    {
        $requestId = $this->connect($dbName, features: $features);
        $this->written();
        $this->server(self::connectOk($requestId, $schemaLevel));
        return $requestId;
    }

    /** What the core wrote since the last call. */
    public function written(): string
    {
        $this->take();
        $sent = $this->sent;
        $this->sent = '';
        return $sent;
    }

    /**
     * Feed whole frames, once what the core queued was taken; returns, and records, the events they raised.
     *
     * @return list<Event>
     */
    public function server(string ...$frames): array
    {
        return $this->bytes(implode('', $frames));
    }

    /**
     * @return list<Event>
     */
    public function bytes(string $data): array
    {
        $this->take();
        return $this->record($this->core->receiveData($data));
    }

    /**
     * @return list<Event>
     */
    public function eof(): array
    {
        $this->take();
        return $this->record($this->core->receiveEof());
    }

    /**
     * @template T of Event
     *
     * @param class-string<T> $class
     *
     * @return list<T>
     */
    public function ofType(string $class): array
    {
        return array_values(array_filter($this->events, static fn(Event $event): bool => $event instanceof $class));
    }

    public function faulted(): bool
    {
        foreach ($this->events as $event) {
            if ($event instanceof ConnectionClosed && $event->error !== null) {
                return true;
            }
        }
        return false;
    }

    /**
     * @return array<int, RequestFailed>
     */
    public function failures(): array
    {
        $failures = [];
        foreach ($this->ofType(RequestFailed::class) as $event) {
            $failures[$event->requestId] = $event;
        }
        return $failures;
    }

    /**
     * The frames of written bytes: each one's opcode and its request identifier, the target of a CancelRequest.
     *
     * @return list<array{int, int}>
     */
    public static function frames(string $bytes): array
    {
        $reader = new FrameReader();
        $reader->feed($bytes);
        $frames = [];
        while (($frame = $reader->next()) !== null) {
            $frames[] = [$frame[0], \strlen($frame[1]) >= 4 ? Binary::u32($frame[1], 0) : 0];
        }
        $reader->endOfStream();
        return $frames;
    }

    public static function connectOk(int $requestId, int $schemaLevel = 0, string $serverVersion = '1.0.0'): string
    {
        return ClientFrames::frame(
            Opcode::Ok->value,
            pack('VVvv', $requestId, $schemaLevel, 1, \strlen($serverVersion)) . $serverVersion,
        );
    }

    public static function resetOk(int $requestId, int $schemaLevel = 0): string
    {
        return ClientFrames::frame(Opcode::Ok->value, pack('VV', $requestId, $schemaLevel));
    }

    public static function mqlOk(
        int $requestId,
        int $state = 0,
        int $kind = 2,
        int $count = 0,
        string $message = '',
        ?string $txId = null,
        ?string $subscriptionId = null,
        int $subscriptionKind = 1,
    ): string {
        $body = pack('VCC', $requestId, $state, $kind) . Binary::packI64($count) . pack('v', \strlen($message)) . $message;
        $body .= $txId === null ? "\x00" : "\x01" . $txId;
        $body .= $subscriptionId === null
            ? "\x00"
            : "\x01" . pack('v', \strlen($subscriptionId)) . $subscriptionId . \chr($subscriptionKind);
        return ClientFrames::frame(Opcode::MqlOk->value, $body);
    }

    public static function error(
        int $requestId,
        string $code = 'SYNTAX_ERROR',
        ErrorClass $class = ErrorClass::User,
        int $state = 0,
        string $message = 'Refused.',
        string $outcome = '',
    ): string {
        return ClientFrames::frame(
            Opcode::Error->value,
            pack('VCv', $requestId, $state, \strlen($message)) . $message . \chr($class->value) . \chr(\strlen($code)) . $code . $outcome,
        );
    }

    public static function resultEnd(int $requestId, int $state = 0, int $outcome = 0, int $total = -1): string
    {
        return ClientFrames::frame(Opcode::ResultEnd->value, pack('VCC', $requestId, $state, $outcome) . Binary::packI64($total));
    }

    public static function resultSchema(int $requestId, string $schema): string
    {
        return ClientFrames::frame(Opcode::ResultSchema->value, pack('V', $requestId) . $schema);
    }

    public static function row(int $requestId, string $document): string
    {
        return ClientFrames::frame(Opcode::Row->value, pack('V', $requestId) . $document);
    }

    public static function int32Row(int $value): string
    {
        return "\x00" . Binary::packI32($value);
    }

    public static function pong(string $echo): string
    {
        return ClientFrames::frame(Opcode::Pong->value, $echo);
    }

    public static function schemaChanged(int $level): string
    {
        return ClientFrames::frame(Opcode::SchemaChanged->value, Binary::packI32($level));
    }

    public static function sessionTerminated(string $message = 'The server is shutting down.', string $code = 'SESSION_TERMINATED'): string
    {
        return ClientFrames::frame(
            Opcode::SessionTerminated->value,
            pack('v', \strlen($message)) . $message . \chr(ErrorClass::Cancellation->value) . \chr(\strlen($code)) . $code,
        );
    }

    public static function sessionEnded(string $reason = 'MAINTENANCE'): string
    {
        $message = 'The session was ended by the server: ' . $reason . '.';
        return ClientFrames::frame(
            Opcode::SessionEnded->value,
            \chr(\strlen($reason)) . $reason . pack('v', \strlen($message)) . $message . "\x01\x0DSESSION_ENDED",
        );
    }

    /** A StatementAnnotations of one text. */
    public static function statementAnnotations(int $requestId, string $name = 'kit.note', string $text = 'annotated'): string
    {
        return ClientFrames::frame(
            Opcode::StatementAnnotations->value,
            pack('V', $requestId) . "\x01" . \chr(\strlen($name)) . $name . "\x01" . Binary::packI32(\strlen($text)) . $text,
        );
    }

    /** A ChangeNotification of an INT32 key; with `$source`, a dependency push whose source is `[Shop].[Products]` 7. */
    public static function changeNotification(string $subscriptionId, int $key = 42, bool $source = false): string
    {
        $collection = '[Shop].[Orders]';
        $body = pack('v', \strlen($subscriptionId)) . $subscriptionId . pack('v', \strlen($collection)) . $collection
            . "\x02" . Binary::packI32($key) . pack('v', 6) . 'Insert' . Binary::packI64(638_540_370_000_000_000);
        $body .= $source ? "\x01\x11\x00[Shop].[Products]\x02" . Binary::packI32(7) : "\x00";
        return ClientFrames::frame(Opcode::ChangeNotification->value, $body);
    }

    public static function pluginNotification(string $subscriptionId, string $payload = "\x07", string $channel = 'events'): string
    {
        $body = pack('v', \strlen($subscriptionId)) . $subscriptionId . implode('', array_map(\chr(...), range(0, 15)))
            . pack('v', \strlen($channel)) . $channel . Binary::packI32(\strlen($payload)) . $payload;
        return ClientFrames::frame(Opcode::PluginNotification->value, $body);
    }

    public static function subscriptionEnded(string $subscriptionId): string
    {
        $message = "Collection '[Shop].[Orders]' was dropped.";
        $code = 'COLLECTION_NOT_FOUND';
        $body = pack('v', \strlen($subscriptionId)) . $subscriptionId . pack('v', \strlen($message)) . $message
            . "\x00" . \chr(\strlen($code)) . $code;
        return ClientFrames::frame(Opcode::SubscriptionEnded->value, $body);
    }

    private function take(): void
    {
        $this->sent .= $this->core->dataToSend();
    }

    /**
     * @param list<Event> $events
     *
     * @return list<Event>
     */
    private function record(array $events): array
    {
        array_push($this->events, ...$events);
        return $events;
    }
}
