<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\DateTime;
use Mnemic\MqlType;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\ConnectOk;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\Opcode;
use Mnemic\Protocol\PluginNotification;
use Mnemic\Protocol\Pong;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Protocol\ResetOk;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\SchemaChanged;
use Mnemic\Protocol\SessionTerminated;
use Mnemic\Protocol\SubscriptionEnded;
use Mnemic\SessionState;
use Mnemic\Typed;
use Mnemic\Uuid;

/**
 * The kit's frame shapes as the client's: a server frame's parser by its opcode, and an ExecuteMql's options and
 * parameters from its fields.
 */
final class KitFrames
{
    private function __construct() {}

    /**
     * Parse a server frame's body; an Ok frame by the request it answers, `Connect` or `ResetSession`, which decides
     * its layout.
     */
    public static function parse(int $opcode, string $body, string $answers): object
    {
        return match (Opcode::tryFrom($opcode)) {
            Opcode::Ok => $answers === 'Connect' ? ConnectOk::parse($body) : ResetOk::parse($body),
            Opcode::Error => ErrorFrame::parse($body),
            Opcode::ResultEnd => ResultEnd::parse($body),
            Opcode::MqlOk => MqlOk::parse($body),
            Opcode::Pong => Pong::parse($body),
            Opcode::ChangeNotification => ChangeNotification::parse($body),
            Opcode::SchemaChanged => SchemaChanged::parse($body),
            Opcode::PluginNotification => PluginNotification::parse($body),
            Opcode::SubscriptionEnded => SubscriptionEnded::parse($body),
            Opcode::SessionTerminated => SessionTerminated::parse($body),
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
        );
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
        return match ($name) {
            'affectedCount', 'totalCount' => [Kit::int64($expected), $actual],
            'timestamp' => [Kit::int64($expected), $actual instanceof DateTime ? $actual->utcTicks : $actual],
            'txId', 'pluginId' => [$expected, $actual instanceof Uuid ? $actual->toString() : $actual],
            'payload', 'echo' => [Kit::string($expected), \is_string($actual) ? bin2hex($actual) : $actual],
            'sessionState' => [$expected, $actual instanceof SessionState ? $actual->bits : $actual],
            'resultKind', 'errorClass', 'subscriptionKind' => [$expected, $actual instanceof \BackedEnum ? $actual->value : $actual],
            'changeType' => [$expected, $actual instanceof \BackedEnum ? $actual->value : $actual],
            default => [$expected, $actual],
        };
    }
}
