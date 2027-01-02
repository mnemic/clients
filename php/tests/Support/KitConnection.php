<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\ServerException;
use Mnemic\Internal\Failures;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\ClientProtocol;
use Mnemic\Protocol\ConnectOk;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\Event\ConnectRepeated;
use Mnemic\Protocol\Event\Event;
use Mnemic\Protocol\Event\RequestFailed;
use Mnemic\Protocol\Event\RowReceived;
use Mnemic\Protocol\Event\SchemaReceived;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\Opcode;
use Mnemic\Protocol\PluginNotification;
use Mnemic\Protocol\Pong;
use Mnemic\Protocol\ResetOk;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\Row;
use Mnemic\Protocol\Schema\ResultSchema;
use Mnemic\Protocol\SchemaChanged;
use Mnemic\Protocol\ServerGroup;
use Mnemic\Protocol\SessionEnded;
use Mnemic\Protocol\SessionTerminated;
use Mnemic\Protocol\StatementAnnotations;
use Mnemic\Protocol\SubscriptionEnded;

/**
 * One connection of a kit session scenario: its core, what it knows of the requests it sent, and the outcomes its
 * events amount to, by the conformance page's outcome table and the requests page's cancellation table.
 */
final class KitConnection
{
    public readonly ClientProtocol $core;
    /** @var array<int, array{kind: string, cancelled: bool, schema: ?ResultSchema, rows: list<Row>}> */
    private array $requests = [];
    /** @var array<int, array<string, array{type: string, value: string|bool}>> the values set on an answer, by its request */
    private array $annotations = [];
    /** Whether the core sent a refused Connect again, which is the scenario's next `send` step. */
    private bool $repeated = false;
    public bool $closedHere = false;
    private bool $ended = false;

    public function __construct()
    {
        $this->core = new ClientProtocol();
    }

    /**
     * Issue the command a `send` step describes; whether the client's API issues such a frame at all.
     *
     * @param array<string, mixed> $fields
     */
    public function send(array $fields, int $opcode): bool
    {
        if ($this->repeated) {
            // The core sent this Connect on its own, in place of a refused one.
            $this->repeated = false;
            return true;
        }
        $core = $this->core;
        switch (Opcode::from($opcode)) {
            case Opcode::Connect:
            case Opcode::ConnectWithSessionParameters:
                $requestId = $core->connect(
                    Kit::string($fields['dbName']),
                    Kit::string($fields['user']),
                    Kit::string($fields['password']),
                    Kit::int($fields['features'] ?? 0),
                    KitFrames::sessionParameters($fields),
                );
                $this->requests[$requestId] = ['kind' => 'connect', 'cancelled' => false, 'schema' => null, 'rows' => []];
                break;
            case Opcode::ResetSession:
                $requestId = $core->resetSession();
                $this->requests[$requestId] = ['kind' => 'reset', 'cancelled' => false, 'schema' => null, 'rows' => []];
                break;
            case Opcode::CancelRequest:
                $target = Kit::int($fields['targetRequestId']);
                if (!$core->cancel($target)) {
                    // The client never cancels a request that awaits no answer, so its API cannot issue this frame.
                    return false;
                }
                $this->requests[$target]['cancelled'] = true;
                return true;
            case Opcode::Ping:
                $core->ping(Kit::bytes($fields['payload']));
                return true;
            case Opcode::ExecuteMql:
                $requestId = $core->execute(Kit::string($fields['mql']), KitFrames::parameters($fields), KitFrames::options($fields));
                $this->requests[$requestId] = ['kind' => 'execute', 'cancelled' => false, 'schema' => null, 'rows' => []];
                break;
            default:
                throw new \RuntimeException('No client frame ' . $opcode);
        }
        if (Kit::int($fields['requestId']) !== $requestId) {
            throw new \RuntimeException(\sprintf('The core chose the request identifier %d, not %d.', $requestId, Kit::int($fields['requestId'])));
        }
        return true;
    }

    /**
     * The outcomes a step's events amount to.
     *
     * @param list<Event> $events
     *
     * @return list<array<string, mixed>>
     */
    public function outcomes(array $events): array
    {
        $reached = [];
        foreach ($events as $event) {
            $outcome = $this->outcome($event);
            if ($event instanceof Answer && isset($outcome['sessionState'], $this->annotations[$event->requestId()])) {
                $outcome['annotations'] = $this->annotations[$event->requestId()];
            }
            if ($outcome !== null && !$this->closedHere) {
                $reached[] = $outcome;
            }
        }
        return $reached;
    }

    /**
     * @return array<string, mixed>|null
     */
    private function outcome(Event $event): ?array
    {
        if ($event instanceof ConnectOk) {
            return ['answer' => $event->requestId, 'result' => 'connected', 'schemaLevel' => $event->schemaLevel, 'serverVersion' => $event->serverVersion]
                + ($event->serverGroup === null ? [] : ['serverGroup' => KitFrames::serverGroup($event->serverGroup)]);
        }
        if ($event instanceof ResetOk) {
            return ['answer' => $event->requestId, 'result' => 'reset', 'schemaLevel' => $event->schemaLevel];
        }
        if ($event instanceof SchemaReceived) {
            $this->requests[$event->requestId]['schema'] = $event->schema;
            return null;
        }
        if ($event instanceof RowReceived) {
            $this->requests[$event->requestId]['rows'][] = $event->row;
            return null;
        }
        if ($event instanceof StatementAnnotations) {
            // The kit orders the values by name, the frame by when each was first set.
            $values = KitFrames::annotations($event);
            ksort($values);
            $this->annotations[$event->requestId] = $values;
            return null;
        }
        if ($event instanceof ConnectRepeated) {
            $this->requests[$event->repeatedAs] = $this->requests[$event->requestId];
            $this->repeated = true;
            return null;
        }
        if ($event instanceof ResultEnd) {
            $request = $this->requests[$event->requestId];
            if ($request['cancelled'] && !$event->statementOutcome) {
                return ['answer' => $event->requestId, 'result' => 'cancelled', 'sessionState' => $event->sessionState->bits];
            }
            $outcome = [
                'answer' => $event->requestId,
                'result' => 'rows',
                'sessionState' => $event->sessionState->bits,
                'rows' => [$request['schema'], $request['rows']],
            ];
            if ($event->totalCount !== -1) {
                $outcome['totalCount'] = (string) $event->totalCount;
            }
            return $outcome;
        }
        if ($event instanceof MqlOk) {
            $outcome = [
                'answer' => $event->requestId,
                'result' => 'ok',
                'sessionState' => $event->sessionState->bits,
                'resultKind' => $event->resultKind->value,
                'affectedCount' => (string) $event->affectedCount,
            ];
            if ($event->txId !== null) {
                $outcome['txId'] = $event->txId->toString();
            }
            if ($event->subscriptionId !== null && $event->subscriptionKind !== null) {
                $outcome['subscriptionId'] = $event->subscriptionId;
                $outcome['subscriptionKind'] = $event->subscriptionKind->value;
            }
            return $outcome;
        }
        if ($event instanceof ErrorFrame) {
            if ($this->requests[$event->requestId]['cancelled'] && Failures::answersCancellation($event->toException())) {
                return ['answer' => $event->requestId, 'result' => 'cancelled', 'sessionState' => $event->sessionState->bits];
            }
            return [
                'answer' => $event->requestId,
                'result' => 'error',
                'sessionState' => $event->sessionState->bits,
                'errorClass' => $event->errorClass->value,
                'code' => $event->code,
            ];
        }
        if ($event instanceof RequestFailed) {
            $error = $event->error;
            if ($error instanceof ServerException) {
                return ['answer' => $event->requestId, 'result' => 'error', 'errorClass' => $error->errorClass->value, 'code' => $error->errorCode];
            }
            return ['answer' => $event->requestId, 'result' => 'unknown'];
        }
        if ($event instanceof Pong) {
            return ['pong' => bin2hex($event->echo)];
        }
        if ($event instanceof ChangeNotification) {
            return [
                'pushed' => 'ChangeNotification',
                'subscriptionId' => $event->subscriptionId,
                'collection' => $event->collection,
                'key' => [$event->keyType->name, $event->key],
                'changeType' => $event->changeType->value,
                'timestamp' => (string) $event->timestamp->utcTicks,
                'sourceCollection' => $event->sourceCollection,
                'sourceKey' => $event->sourceKeyType === null ? null : [$event->sourceKeyType->name, $event->sourceKey],
            ];
        }
        if ($event instanceof PluginNotification) {
            return [
                'pushed' => 'PluginNotification',
                'subscriptionId' => $event->subscriptionId,
                'pluginId' => $event->pluginId->toString(),
                'channel' => $event->channel,
                'payload' => bin2hex($event->payload),
            ];
        }
        if ($event instanceof SubscriptionEnded) {
            return ['pushed' => 'SubscriptionEnded', 'subscriptionId' => $event->subscriptionId, 'errorClass' => $event->errorClass->value, 'code' => $event->code];
        }
        if ($event instanceof SchemaChanged) {
            return ['pushed' => 'SchemaChanged', 'schemaLevel' => $event->schemaLevel];
        }
        if ($event instanceof ServerGroup) {
            return ['pushed' => 'ServerGroup'] + KitFrames::serverGroup($event);
        }
        if ($event instanceof SessionTerminated) {
            $this->ended = true;
            return ['terminated' => true, 'errorClass' => $event->errorClass->value, 'code' => $event->code];
        }
        if ($event instanceof SessionEnded) {
            $this->ended = true;
            return ['terminated' => true, 'errorClass' => $event->errorClass->value, 'code' => $event->code, 'reason' => $event->reason];
        }
        if ($event instanceof ConnectionClosed) {
            $error = $event->error;
            if ($error instanceof ProtocolException) {
                $this->ended = true;
                return ['fault' => true];
            }
            if ($error instanceof ConnectionClosedException && !$this->closedHere) {
                // The client ended its side on its own, as after a failed ResetSession.
                $this->ended = true;
                return ['closes' => true];
            }
            if ($error instanceof ConnectionLostException && !$this->ended) {
                $this->ended = true;
                return ['closed' => true];
            }
        }
        return null;
    }
}
