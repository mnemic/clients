<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\ErrorClass;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancellationException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Exception\ValueException;
use Mnemic\PoolOptions;
use Mnemic\Telemetry\ErrorType;
use Mnemic\Telemetry\OpenTelemetry;
use Mnemic\Telemetry\Operation;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\Tests\Support\Otel\RecordingMeter;
use Mnemic\Tests\Support\Otel\RecordingTracerProvider;
use Mnemic\Tests\Support\RecordingTelemetry;
use Mnemic\Transaction;
use Mnemic\Version;
use OpenTelemetry\API\Trace\SpanKind;
use OpenTelemetry\API\Trace\StatusCode;

/**
 * Telemetry by the conventions: operation names from a statement's first word, batch names and sizes, span names and
 * targets, every client `error.type`, refusals and pool calls without a connection measured as operations, and the
 * OpenTelemetry spans and metrics with the semantic conventions' attributes.
 */
final class TelemetryTest extends EngineTestCase
{
    public function testAnOperationIsNamedByTheLeadingKeywordAsTheStatementWritesIt(): void
    {
        $names = [
            'FROM [Shop].[Orders]' => 'FROM',
            'insert INTO [a].[b] ([x]: 1)' => 'insert',
            "  -- a comment\r /* nested /* comment */ */\tBEGIN TRANSACTION" => 'BEGIN',
            'SUBSCRIBE1 TO [a].[b]' => 'SUBSCRIBE',
            '_hidden' => '_hidden',
            "\u{00A0}FROM [a].[b]" => null,
            "\u{3000}FROM [a].[b]" => null,
            '1 + 1' => null,
            '' => null,
        ];
        foreach ($names as $text => $name) {
            self::assertSame($name, Operation::nameOf($text), $text);
        }
    }

    public function testABatchIsNamedByTheKeywordItsStatementsShareAndABatchOfOneAsItsStatement(): void
    {
        $two = Operation::batch('shop', 'db', 5150, ['INSERT 1', 'INSERT 2']);
        self::assertSame(['BATCH INSERT', 2, 'INSERT 1; INSERT 2'], [$two->name, $two->batchSize, $two->text]);
        $mixed = Operation::batch('shop', 'db', 5150, ['INSERT 1', 'insert 2']);
        self::assertSame('BATCH', $mixed->name);
        $same = Operation::batch('shop', 'db', 5150, ['INSERT @p', 'INSERT @p']);
        self::assertSame('INSERT @p', $same->text);
        $one = Operation::batch('shop', 'db', 5150, ['UPDATE x']);
        self::assertSame(['UPDATE', null], [$one->name, $one->batchSize]);
        $none = Operation::batch('shop', 'db', 5150, []);
        self::assertSame(['BATCH', 0, null], [$none->name, $none->batchSize, $none->text]);
        $nameless = Operation::batch('shop', 'db', 5150, ['INSERT 1', '1 + 1']);
        self::assertSame('BATCH', $nameless->name);
    }

    public function testASpanIsNamedByItsOperationAndItsTarget(): void
    {
        self::assertSame('FROM shop', Operation::statement('shop', 'db', 5150, 'FROM [a].[b]')->spanName());
        self::assertSame('LIST [::1]:5150', Operation::statement(null, '::1', 5150, 'LIST DATABASE')->spanName());
        self::assertSame('db:6000', Operation::statement(null, 'db', 6000, '1')->spanName());
    }

    public function testEveryFailureHasTheConventionsErrorType(): void
    {
        $cancelled = ServerException::of('Statement cancelled.', ErrorClass::Cancellation, 'CANCELLED');
        self::assertInstanceOf(CancellationException::class, $cancelled);
        $cases = [
            [ServerException::of('Conflict.', ErrorClass::Conflict, 'TX_CONFLICT_FWW'), 'Conflict/TX_CONFLICT_FWW', 'TX_CONFLICT_FWW'],
            [new CancelledException('x', true, $cancelled), 'Cancellation/CANCELLED', 'CANCELLED'],
            [new RequestTimeoutException('x', true, $cancelled), 'Cancellation/CANCELLED', 'CANCELLED'],
            [new CancelledException('x', false), 'Cancelled', null],
            [new RequestTimeoutException('x', true), 'Timeout', null],
            [new ConnectionLostException('x', 0, new TimeoutException('grace')), 'Timeout', null],
            [new ConnectionLostException('x'), 'ConnectionFailed', null],
            [new ProtocolException('x'), 'ProtocolFault', null],
            [new PoolExhaustedException('db:5150', 'shop', 1, 0.0), 'PoolExhausted', null],
            [new ValueException('x'), 'Refused', null],
            [new InvalidOperationException('x'), 'Refused', null],
            [new BatchException(1, [], ServerException::of('Missing.', ErrorClass::User, 'COLLECTION_NOT_FOUND')), 'User/COLLECTION_NOT_FOUND', 'COLLECTION_NOT_FOUND'],
            [new \RuntimeException('x'), '_OTHER', null],
        ];
        foreach ($cases as [$error, $type, $code]) {
            self::assertSame([$type, $code], ErrorType::of($error), $error::class);
        }
    }

    public function testEveryStatementBatchAndRefusalIsAnOperationAndABatchsOwnStatementsAreNone(): void
    {
        $telemetry = new RecordingTelemetry();
        $connection = $this->connect($this->options(telemetry: $telemetry));
        $connection->execute('INSERT');
        try {
            $connection->execute('FAIL');
        } catch (ServerException) {
        }
        try {
            $connection->execute('INSERT @bad', ['bad' => []]);
        } catch (ValueException) {
        }
        try {
            $connection->subscribe('FROM [a].[b]');
        } catch (ValueException) {
        }
        $connection->batch(['INSERT 1', 'INSERT 2']);
        $cancel = new CancelHandle();
        foreach ($connection->query('PREFIX', cancel: $cancel) as $row) {
            self::assertSame(1, $row['Id']);
            break;
        }
        try {
            $connection->execute('HANG', timeout: 0.1);
        } catch (RequestTimeoutException) {
        }
        $connection->runTransaction(static fn(Transaction $transaction) => $transaction->execute('INSERT'));
        self::assertSame([
            'INSERT ok',
            'FAIL User/COLLECTION_NOT_FOUND',
            'INSERT Refused',
            'FROM Refused',
            'BATCH INSERT ok',
            'PREFIX Cancelled',
            'HANG Cancellation/CANCELLED',
            'BEGIN ok',
            'INSERT ok',
            'COMMIT ok',
        ], $telemetry->summary());
        self::assertSame(2, $telemetry->ended[4][0]->batchSize);
        self::assertSame('shop', $telemetry->ended[0][0]->namespace);
    }

    public function testAPoolsCallThatFindsNoConnectionIsAnOperationAndThePoolIsMeasured(): void
    {
        $telemetry = new RecordingTelemetry();
        $pool = $this->pool(new PoolOptions($this->options(telemetry: $telemetry), maxConnections: 1, name: 'orders'));
        $lease = $pool->acquire();
        try {
            $pool->execute('INSERT');
        } catch (PoolExhaustedException) {
        }
        $lease->release();
        $pool->close();
        self::assertSame(['INSERT PoolExhausted'], $telemetry->summary());
        self::assertSame(['created', 'waited', 'timed out', 'used', 'closed'], $telemetry->pool);
        self::assertSame('orders', $telemetry->info?->name);
        self::assertSame('shop', $telemetry->info->namespace);
    }

    public function testTheStatementsAndTheCommitATransactionRefusesOnceItsLeaseWasGivenBackAreOperations(): void
    {
        $telemetry = new RecordingTelemetry();
        $pool = $this->pool(new PoolOptions($this->options(telemetry: $telemetry)));
        $lease = $pool->acquire();
        $transaction = $lease->begin();
        $lease->release();
        foreach ([static fn() => $transaction->execute('INSERT'), static fn() => $transaction->commit()] as $call) {
            try {
                $call();
                self::fail('The transaction of a lease given back ran a statement.');
            } catch (InvalidOperationException) {
            }
        }
        $transaction->rollback();
        $pool->close();
        self::assertSame(['BEGIN ok', 'INSERT Refused', 'COMMIT Refused'], $telemetry->summary());
    }

    public function testOpenTelemetryReportsClientSpansAndDurationsWithTheConventionsAttributes(): void
    {
        $tracer = new RecordingTracerProvider();
        $meter = new RecordingMeter();
        $connection = $this->connect($this->options(telemetry: new OpenTelemetry($tracer, $meter, queryText: true)));
        $connection->execute('INSERT @x', ['x' => 1]);
        try {
            $connection->execute('FAIL');
        } catch (ServerException) {
        }
        $connection->batch(['INSERT 1', 'INSERT 2']);
        self::assertSame([[OpenTelemetry::SCOPE, Version::VERSION, OpenTelemetry::SCHEMA_URL]], $tracer->tracers);
        self::assertSame([[OpenTelemetry::SCOPE, Version::VERSION, OpenTelemetry::SCHEMA_URL]], $meter->meters);
        [$insert, $fail, $batch] = $tracer->spans;
        self::assertSame('INSERT shop', $insert->name);
        self::assertSame(SpanKind::KIND_CLIENT, $insert->kind);
        self::assertTrue($insert->ended);
        $port = $this->engine->port;
        self::assertSame(['db.system.name' => 'mnemic', 'server.address' => '127.0.0.1', 'server.port' => $port, 'db.namespace' => 'shop', 'db.operation.name' => 'INSERT', 'db.query.text' => 'INSERT @x'], $insert->attributes);
        self::assertSame(StatusCode::STATUS_ERROR, $fail->status);
        self::assertSame('User/COLLECTION_NOT_FOUND', $fail->attributes['error.type']);
        self::assertSame('COLLECTION_NOT_FOUND', $fail->attributes['db.response.status_code']);
        self::assertSame('BATCH INSERT shop', $batch->name);
        self::assertSame(2, $batch->attributes['db.operation.batch.size']);
        $durations = $meter->measurements['db.client.operation.duration'];
        self::assertCount(3, $durations);
        self::assertSame(['s', ['ExplicitBucketBoundaries' => OpenTelemetry::DURATION_BUCKETS]], $meter->instruments['db.client.operation.duration']);
        self::assertArrayNotHasKey('db.query.text', $durations[0][1]);
        self::assertArrayNotHasKey('db.operation.batch.size', $durations[2][1]);
        self::assertSame('User/COLLECTION_NOT_FOUND', $durations[1][1]['error.type']);
    }

    public function testOpenTelemetryReportsAPoolsConnectionMetrics(): void
    {
        $tracer = new RecordingTracerProvider();
        $meter = new RecordingMeter();
        $pool = $this->pool(new PoolOptions($this->options(telemetry: new OpenTelemetry($tracer, $meter)), maxConnections: 3));
        $lease = $pool->acquire();
        $observed = $meter->observables['db.client.connection.count']->collect();
        $common = ['db.client.connection.pool.name' => '127.0.0.1:' . $this->engine->port . '/shop', 'db.system.name' => 'mnemic', 'server.address' => '127.0.0.1', 'server.port' => $this->engine->port, 'db.namespace' => 'shop'];
        self::assertSame([[0, $common + ['db.client.connection.state' => 'idle']], [1, $common + ['db.client.connection.state' => 'used']]], $observed);
        self::assertSame([[3, $common]], $meter->observables['db.client.connection.limit']->collect());
        self::assertSame([[0, $common]], $meter->observables['db.client.connection.pending_requests']->collect());
        $lease->release();
        self::assertCount(1, $meter->measurements['db.client.connection.create_time']);
        self::assertCount(1, $meter->measurements['db.client.connection.wait_time']);
        self::assertCount(1, $meter->measurements['db.client.connection.use_time']);
        $pool->close();
        self::assertSame([], $meter->observables['db.client.connection.count']->collect());
    }
}
