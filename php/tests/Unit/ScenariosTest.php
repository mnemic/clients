<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionOptions;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\RollbackFailedException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\RetryPolicy;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The repository's scenarios/, whose server.json says how to read them, played to a pool, with each scenario's server in a
 * process of its own (tests/Support/scenario-server.php).
 *
 * @phpstan-type Step array{execute?: string, query?: string, call?: string, timeout?: bool, leave?: bool, catch?: bool, pause?: bool}
 * @phpstan-type Scenario array{name: string, url?: string, options?: array{reportUnknownCommitOutcomes?: bool}, run: array{execute?: string, query?: string, timeout?: bool, transaction?: list<Step>, batch?: list<string>}, then: array{outcome: string, transaction?: string, runs?: int, received: list<list<string>>}}
 */
final class ScenariosTest extends TestCase
{
    private const float TIMEOUT = 0.3;

    /** @var array<int, resource> */
    private array $pipes = [];

    private bool $ended = false;

    /**
     * @return iterable<string, array{string, Scenario}>
     */
    public static function scenarios(): iterable
    {
        foreach ((array) glob(\dirname(__DIR__, 3) . '/scenarios/*.json') as $path) {
            /** @var array{scenarios?: list<Scenario>} $file */
            $file = json_decode((string) file_get_contents((string) $path), true, 32, \JSON_THROW_ON_ERROR);
            foreach ($file['scenarios'] ?? [] as $scenario) {
                yield $scenario['name'] => [basename((string) $path), $scenario];
            }
        }
    }

    /**
     * @param Scenario $scenario
     */
    #[DataProvider('scenarios')]
    public function testTheClientAnswersAScenarioAsEveryClientDoes(string $file, array $scenario): void
    {
        $server = proc_open([\PHP_BINARY, \dirname(__DIR__) . '/Support/scenario-server.php', $file, $scenario['name']], [['pipe', 'r'], ['pipe', 'w'], \STDERR], $this->pipes);
        self::assertIsResource($server);
        $port = trim((string) fgets($this->pipes[1]));
        $url = 'tcp://app:secret@127.0.0.1:' . $port . '/Shop' . (isset($scenario['url']) ? '?' . $scenario['url'] : '');
        $pool = new Pool($url, new PoolOptions(new ConnectionOptions(
            heartbeatInterval: 0.0,
            cancelGrace: 1.0,
            reportUnknownCommitOutcomes: $scenario['options']['reportUnknownCommitOutcomes'] ?? false,
        )));
        $run = $scenario['run'];
        $runs = 0;
        $error = null;
        try {
            if (isset($run['transaction'])) {
                $steps = $run['transaction'];
                $pool->runTransaction(function (Transaction $transaction) use ($steps, &$runs): void {
                    $runs++;
                    foreach ($steps as $step) {
                        $this->step($transaction, $step);
                    }
                }, new TransactionOptions(retry: new RetryPolicy(maxAttempts: 3, initialDelay: 0.0)));
            } elseif (isset($run['batch'])) {
                $pool->batch($run['batch'], timeout: isset($run['timeout']) ? self::TIMEOUT : null);
            } else {
                $this->step($pool, $run);
            }
        } catch (MnemicException $thrown) {
            $error = $thrown;
        } finally {
            $pool->close();
            fclose($this->pipes[0]);
        }
        $lines = explode("\n", trim((string) stream_get_contents($this->pipes[1])));
        proc_close($server);
        $then = $scenario['then'];
        $stopped = '';
        if (str_starts_with($then['outcome'], 'stopped at ') && $error instanceof BatchException) {
            $stopped = 'stopped at ' . $error->index . ', ';
            $error = $error->getPrevious();
        }
        $played = [
            'outcome' => $then['outcome'] === 'any failure' && $error !== null ? $then['outcome'] : $stopped . self::outcome($error),
            'received' => json_decode(end($lines), true, 8, \JSON_THROW_ON_ERROR),
        ];
        if (isset($then['runs'])) {
            $played['runs'] = $runs;
        }
        if (isset($then['transaction'])) {
            $played['transaction'] = $error instanceof TransactionOutcomeUnknownException ? $error->transactionId->toString() : null;
        }
        self::assertEquals($then, $played, (string) $error?->getMessage());
    }

    /**
     * @param Step $step
     */
    private function step(Transaction|Pool $target, array $step): void
    {
        $timeout = isset($step['timeout']) ? self::TIMEOUT : null;
        if (isset($step['pause'])) {
            $this->ended = $this->ended || fgets($this->pipes[1]) === "ended\n";
            self::assertTrue($this->ended);
            usleep(100_000);
        } elseif (isset($step['call'])) {
            self::assertInstanceOf(Transaction::class, $target);
            $step['call'] === 'commit' ? $target->commit() : $target->rollback();
        } elseif (isset($step['query'])) {
            $rows = $target->query($step['query'], timeout: $timeout);
            foreach ($rows as $row) {
                self::assertCount(1, $row->toArray());
                if (isset($step['leave'])) {
                    break;
                }
            }
            $rows->close();
        } else {
            try {
                $target->execute($step['execute'] ?? '', timeout: $timeout);
            } catch (MnemicException $error) {
                if (!isset($step['catch'])) {
                    throw $error;
                }
            }
        }
    }

    /** What an error reports, in the script's words. */
    private static function outcome(?\Throwable $error): string
    {
        if ($error instanceof RollbackFailedException || ($error instanceof BatchException && $error->getPrevious() instanceof ServerException)) {
            return self::outcome($error->getPrevious());
        }
        $doubtful = $error !== null && str_contains($error->getMessage(), 'outcome of the commit is unknown') && str_contains($error->getMessage(), 'apply it twice');
        return match (true) {
            $error === null => 'success',
            $error instanceof TransactionOutcomeUnknownException => 'unknown',
            $error instanceof CancelledException => 'cancellation',
            $error instanceof ServerException => $error->errorClass->name . '/' . $error->errorCode,
            $error instanceof ProtocolException => $doubtful ? 'fault, may have committed' : 'fault',
            $error instanceof ConnectionException => $doubtful ? 'connection, may have committed' : 'connection',
            default => $error::class . ': ' . $error->getMessage(),
        };
    }
}
