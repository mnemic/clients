<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\DateTime;
use Mnemic\MqlType;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\ConnectOk;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\GroupServer;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\Opcode;
use Mnemic\Protocol\PluginNotification;
use Mnemic\Protocol\Pong;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Protocol\ResetOk;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\SchemaChanged;
use Mnemic\Protocol\ServerGroup;
use Mnemic\Protocol\SessionEnded;
use Mnemic\Protocol\SessionTerminated;
use Mnemic\Protocol\StatementAnnotations;
use Mnemic\Protocol\SubscriptionEnded;
use Mnemic\SessionParameter;
use Mnemic\SessionState;
use Mnemic\Typed;
use Mnemic\Uuid;

/**
 * The kit's frame shapes as the client's: a server frame's parser by its opcode, and an ExecuteMql's options and
 * parameters from its fields.
 */
final class KitFrames
{
    /** What an entry's `answers` says of an Error answering a request that asked for its commit's outcome. */
    public const string ASKED_OUTCOME = 'ExecuteMql with flag 0x08';

    private function __construct() {}

    /**
     * Parse a server frame's body; an Ok frame by the request it answers, `Connect` or `ResetSession`, and an Error by
     * whether that request asked for its commit's outcome, which decide their layouts.
     */
    public static function parse(int $opcode, string $body, string $answers): object
    {
        return match (Opcode::tryFrom($opcode)) {
            Opcode::Ok => $answers === 'Connect' ? ConnectOk::parse($body, true) : ResetOk::parse($body),
            Opcode::Error => ErrorFrame::parse($body, $answers === self::ASKED_OUTCOME),
            Opcode::ResultEnd => ResultEnd::parse($body),
            Opcode::MqlOk => MqlOk::parse($body),
            Opcode::Pong => Pong::parse($body),
            Opcode::ChangeNotification => ChangeNotification::parse($body),
            Opcode::SchemaChanged => SchemaChanged::parse($body),
            Opcode::PluginNotification => PluginNotification::parse($body),
            Opcode::SubscriptionEnded => SubscriptionEnded::parse($body),
            Opcode::SessionTerminated => SessionTerminated::parse($body),
            Opcode::SessionEnded => SessionEnded::parse($body),
            Opcode::StatementAnnotations => StatementAnnotations::parse($body),
            Opcode::ServerGroup => ServerGroup::parse($body),
            default => throw new \RuntimeException('No server frame parser for opcode ' . $opcode),
        };
    }

    /**
     * @param array<string, mixed> $fields
     */
    public static function options(array $fields): RequestOptions
    {
        $offset = $fields['pageOffset'] ?? null;
        $limit = $fields['pageLimit'] ?? null;
        return new RequestOptions(
            includeTotalCount: $fields['includeTotalCount'] === true,
            readSources: $fields['readSources'] === true,
            pageOffset: $offset === null ? null : Kit::int($offset),
            pageLimit: $limit === null ? null : Kit::int($limit),
            reportCommitOutcome: (Kit::int($fields['flags'] ?? 0) & 0x08) !== 0,
            transactionId: isset($fields['txId']) ? Uuid::parse(Kit::string($fields['txId'])) : null,
            maxStalenessMs: isset($fields['maxStalenessMs']) ? Kit::int($fields['maxStalenessMs']) : null,
            minPosition: Kit::int64($fields['minPosition'] ?? '-1'),
        );
    }

    /**
     * The session parameters a Connect's fields give, in another order than theirs, since the frame orders them by name.
     *
     * @param array<string, mixed> $fields
     *
     * @return list<SessionParameter>
     */
    public static function sessionParameters(array $fields): array
    {
        $parameters = [];
        foreach (Kit::list($fields['parameters'] ?? []) as $parameter) {
            $parameter = Kit::object($parameter);
            $parameters[] = new SessionParameter(Kit::string($parameter['name']), Kit::string($parameter['value']), $parameter['flags'] === 1);
        }
        return array_reverse($parameters);
    }

    /**
     * A report in the kit's form.
     *
     * @return array<string, mixed>
     */
    public static function serverGroup(ServerGroup $report): array
    {
        return [
            'groupId' => $report->groupId->toString(),
            'instance' => bin2hex($report->instance),
            'number' => (string) $report->number,
            'epoch' => (string) $report->epoch,
            'revision' => bin2hex($report->revision),
            'flags' => $report->flags,
            'stalenessMs' => $report->stalenessMs,
            'reason' => $report->reason,
            'self' => $report->self,
            'writable' => $report->writable,
            'servers' => array_map(static fn(GroupServer $server): array => [
                'id' => $server->id,
                'host' => $server->host,
                'port' => $server->port,
                'fingerprint' => $server->fingerprint === null ? null : bin2hex($server->fingerprint),
            ], $report->servers),
        ];
    }

    /**
     * The values set on an answer, by name, in the kit's form: each its type and its canonical value.
     *
     * @return array<string, array{type: string, value: string|bool}>
     */
    public static function annotations(StatementAnnotations $frame): array
    {
        return array_map(static fn(string|int|bool $value): array => match (true) {
            \is_string($value) => ['type' => 'STRING', 'value' => $value],
            \is_int($value) => ['type' => 'INT64', 'value' => (string) $value],
            default => ['type' => 'BOOL', 'value' => $value],
        }, $frame->annotations);
    }

    /**
     * An ExecuteMql's parameters, each bound with the type the kit names.
     *
     * @param array<string, mixed> $fields
     *
     * @return array<string, Typed>
     */
    public static function parameters(array $fields): array
    {
        $parameters = [];
        foreach (Kit::list($fields['parameters'] ?? []) as $parameter) {
            $parameter = Kit::object($parameter);
            $type = Kit::string($parameter['type']);
            $parameters[Kit::string($parameter['name'])] = Typed::of(MqlType::fromName($type), Kit::value($type, $parameter['value']));
        }
        return $parameters;
    }

    /**
     * The kit's value of a field and the parsed one, in one form `assertSame` compares.
     *
     * @return array{mixed, mixed}
     */
    public static function comparable(object $parsed, string $name, mixed $expected, mixed $actual): array
    {
        if ($name === 'key' || $name === 'sourceKey') {
            \assert($parsed instanceof ChangeNotification);
            if ($expected === null) {
                return [null, $actual];
            }
            $key = Kit::object($expected);
            $type = $name === 'key' ? $parsed->keyType : $parsed->sourceKeyType;
            $value = Kit::value(Kit::string($key['type']), $key['value']);
            return [
                [Kit::string($key['type']), Kit::show($value)],
                [$type?->name, Kit::show($actual)],
            ];
        }
        if ($parsed instanceof ServerGroup) {
            return [$expected, self::serverGroup($parsed)[$name] ?? $actual];
        }
        return match ($name) {
            'serverGroup' => [$expected, $actual instanceof ServerGroup ? self::serverGroup($actual) : $actual],
            'affectedCount', 'totalCount' => [Kit::int64($expected), $actual],
            'timestamp' => [Kit::int64($expected), $actual instanceof DateTime ? $actual->utcTicks : $actual],
            'txId', 'pluginId' => [$expected, $actual instanceof Uuid ? $actual->toString() : $actual],
            'annotations' => [
                Kit::list($expected),
                $parsed instanceof StatementAnnotations
                    ? array_map(static fn(string $name, array $value): array => ['name' => $name] + $value, array_keys($parsed->annotations), self::annotations($parsed))
                    : $actual,
            ],
            'payload', 'echo' => [Kit::string($expected), \is_string($actual) ? bin2hex($actual) : $actual],
            'sessionState' => [$expected, $actual instanceof SessionState ? $actual->bits : $actual],
            'resultKind', 'errorClass', 'subscriptionKind' => [$expected, $actual instanceof \BackedEnum ? $actual->value : $actual],
            'changeType' => [$expected, $actual instanceof \BackedEnum ? $actual->value : $actual],
            default => [$expected, $actual],
        };
    }
}
