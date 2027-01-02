<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\ErrorClass;
use Mnemic\Internal\Binary;
use Mnemic\Mql\Scanner;
use Mnemic\Protocol\FrameReader;
use Mnemic\Protocol\Opcode;
use Mnemic\SessionState;
use Revolt\EventLoop;

/**
 * One connection of the `Engine`: it reads the client's frames, runs its requests one at a time in order and writes
 * their answers, as a server does.
 */
final class EngineConnection
{
    /** @var list<int> the opcodes of the frames the connection received, in order */
    public array $received = [];
    /** @var list<array{int, string, string}> the queued requests: identifier, kind and statement text */
    private array $queue = [];
    /** @var array<int, true> */
    private array $cancelled = [];
    private readonly FrameReader $reader;
    private string $out = '';
    private bool $open = true;
    private bool $handshaking;
    private bool $inTransaction = false;
    private bool $inMigration = false;
    /** How many transactions the session began. */
    private int $begun = 0;
    private bool $settings = false;
    private int $subscriptions = 0;
    private int $nextSubscription = 1;
    /** What the head request is held at, while it waits for a CancelRequest. */
    private ?string $holding = null;
    private ?string $readWatcher = null;
    private ?string $writeWatcher = null;

    /**
     * @param resource $stream
     */
    public function __construct(
        private readonly Engine $engine,
        public readonly mixed $stream,
        bool $tls,
    ) {
        $this->reader = new FrameReader();
        $this->handshaking = $tls;
    }

    public function isOpen(): bool
    {
        return $this->open;
    }

    public function hasOutput(): bool
    {
        return $this->out !== '';
    }

    public function watch(): void
    {
        $this->readWatcher = EventLoop::unreference(EventLoop::onReadable($this->stream, function (): void {
            $this->readable();
        }));
    }

    public function readable(): void
    {
        if (!$this->open) {
            return;
        }
        if ($this->handshaking) {
            $done = @stream_socket_enable_crypto($this->stream, true, \STREAM_CRYPTO_METHOD_TLSv1_2_SERVER | \STREAM_CRYPTO_METHOD_TLSv1_3_SERVER);
            if ($done === false) {
                $this->close();
                return;
            }
            if ($done === 0) {
                return;
            }
            $this->handshaking = false;
        }
        while ($this->open) {
            $data = @fread($this->stream, 65_536);
            if ($data === false || ($data === '' && feof($this->stream))) {
                $this->close();
                return;
            }
            if ($data === '') {
                break;
            }
            $this->reader->feed($data);
            while (($frame = $this->reader->next()) !== null) {
                $this->frame($frame[0], $frame[1]);
            }
        }
    }

    public function send(string $frame): void
    {
        if (!$this->open) {
            return;
        }
        $this->out .= $frame;
        $this->flush();
    }

    public function flush(): void
    {
        while ($this->open && $this->out !== '') {
            $written = @fwrite($this->stream, $this->out);
            if ($written === false) {
                $this->close();
                return;
            }
            if ($written === 0) {
                break;
            }
            $this->out = substr($this->out, $written);
        }
        if ($this->out !== '' && $this->readWatcher !== null && $this->writeWatcher === null) {
            $this->writeWatcher = EventLoop::unreference(EventLoop::onWritable($this->stream, function (): void {
                $this->flush();
            }));
        }
        if ($this->out === '' && $this->writeWatcher !== null) {
            EventLoop::cancel($this->writeWatcher);
            $this->writeWatcher = null;
        }
    }

    public function close(): void
    {
        if (!$this->open) {
            return;
        }
        $this->open = false;
        foreach ([$this->readWatcher, $this->writeWatcher] as $watcher) {
            if ($watcher !== null) {
                EventLoop::cancel($watcher);
            }
        }
        $this->readWatcher = $this->writeWatcher = null;
        if (\is_resource($this->stream)) {
            @fclose($this->stream);
        }
    }

    private function frame(int $opcode, string $body): void
    {
        $this->received[] = $opcode;
        switch ($opcode) {
            case Opcode::Ping->value:
                $this->engine->pings++;
                if (!$this->engine->mutePings) {
                    $this->send(Harness::pong(substr($body, 0, 64)));
                }
                return;
            case Opcode::CancelRequest->value:
                $this->engine->cancels++;
                $this->cancel(Binary::u32($body, 0));
                return;
            case Opcode::Connect->value:
            case Opcode::ConnectWithSessionParameters->value:
                $asked = self::asked($opcode, $body);
                $this->engine->asked[] = $asked;
                $refusal = match (true) {
                    $this->engine->predatesParameters && $opcode !== Opcode::Connect->value => 'UNKNOWN_OPCODE',
                    $this->engine->predatesFeatures && $asked['features'] !== 0 => 'MALFORMED_REQUEST',
                    default => '',
                };
                $this->queue[] = [Binary::u32($body, 0), 'connect', $refusal];
                break;
            case Opcode::ResetSession->value:
                $this->queue[] = [Binary::u32($body, 0), 'reset', ''];
                break;
            case Opcode::ExecuteMql->value:
                $flags = \ord($body[4]);
                $at = 5 + (($flags & 0x04) !== 0 ? 8 : 0);
                $named = ($flags & 0x10) !== 0 ? substr($body, $at, 16) : null;
                $this->engine->named[] = [$flags, $named];
                $at += $named === null ? 0 : 16;
                $length = Binary::i32($body, $at);
                $this->queue[] = [Binary::u32($body, 0), 'execute', substr($body, $at + 4, $length)];
                break;
            default:
                return;
        }
        $this->run();
    }

    private function state(): int
    {
        return ($this->inTransaction ? 0x01 : 0) | ($this->inMigration ? 0x04 : 0) | ($this->settings ? 0x08 : 0) | ($this->subscriptions > 0 ? 0x10 : 0) | $this->engine->extraState;
    }

    /** Answer requests from the head of the queue until one holds or the queue is empty. */
    private function run(): void
    {
        while ($this->open && $this->holding === null && $this->queue !== []) {
            [$id, $kind, $text] = $this->queue[0];
            $deaf = $this->engine->deafCommits && $this->engine->commitsBefore === 0 && strtoupper(Scanner::leadingWord($text) ?? '') === 'COMMIT';
            if (isset($this->cancelled[$id]) && $kind === 'execute' && !$deaf) {
                array_shift($this->queue);
                $this->send(Harness::error($id, 'CANCELLED', ErrorClass::Cancellation, $this->state(), 'Statement cancelled.'));
                continue;
            }
            $holding = match ($kind) {
                'connect' => $this->connect($id, $text),
                'reset' => $this->reset($id),
                default => $this->execute($id, $text),
            };
            if ($holding === null) {
                array_shift($this->queue);
            } else {
                $this->holding = $holding;
            }
        }
    }

    /**
     * What a Connect's body asks for and gives behind its credentials.
     *
     * @return array{features: int, parameters: array<string, array{string, bool}>}
     */
    private static function asked(int $opcode, string $body): array
    {
        $at = 6;
        for ($text = 0; $text < 3; $text++) {
            $at += 2 + Binary::u16($body, $at);
        }
        $asked = ['features' => $at < \strlen($body) ? Binary::u32($body, $at) : 0, 'parameters' => []];
        if ($opcode === Opcode::Connect->value) {
            return $asked;
        }
        $count = Binary::u16($body, $at + 4);
        $at += 6;
        for ($index = 0; $index < $count; $index++) {
            $nameLength = Binary::u16($body, $at + 1);
            $valueLength = Binary::u16($body, $at + 3 + $nameLength);
            $asked['parameters'][substr($body, $at + 3, $nameLength)] = [substr($body, $at + 5 + $nameLength, $valueLength), $body[$at] === "\x01"];
            $at += 5 + $nameLength + $valueLength;
        }
        return $asked;
    }

    private function connect(int $id, string $refusal): ?string
    {
        if ($refusal !== '') {
            $this->send(Harness::error($id, $refusal));
            return null;
        }
        $this->engine->connects++;
        if ($this->engine->muteConnect) {
            return 'deaf';
        }
        $this->inTransaction = $this->settings = false;
        $this->subscriptions = 0;
        $this->send(Harness::connectOk($id, 0, '0.0.0-engine'));
        return null;
    }

    private function reset(int $id): null
    {
        $this->engine->resets++;
        if ($this->engine->failReset) {
            $this->send(Harness::error($id, 'INTERNAL_ERROR', ErrorClass::Internal, $this->state()));
            return null;
        }
        $this->inTransaction = $this->settings = false;
        $this->subscriptions = 0;
        $this->send(Harness::resetOk($id));
        return null;
    }

    private function execute(int $id, string $text): ?string
    {
        $this->engine->texts[] = $text;
        $command = strtoupper(Scanner::leadingWord($text) ?? '');
        $engine = $this->engine;
        if ($engine->onStatement !== null) {
            ($engine->onStatement)($command);
        }
        if ($command === $engine->endsAt) {
            $engine->endsAt = null;
            $command = 'END';
        }
        switch ($command) {
            case 'SET':
                $this->settings = true;
                $this->send(Harness::mqlOk($id, $this->state()));
                return null;
            case 'BEGIN':
                if ($engine->dropsBegin) {
                    $engine->dropsBegin = false;
                    $this->close();
                    return 'closed';
                }
                if ($this->inTransaction || $this->inMigration) {
                    $this->send(Harness::error($id, 'INVALID_TRANSACTION_STATE', ErrorClass::User, $this->state()));
                    return null;
                }
                if (preg_match('/^\\s*BEGIN\\s+MIGRATION\\b/i', $text) === 1) {
                    $this->inMigration = true;
                    $this->send(Harness::mqlOk($id, $this->state()));
                    return null;
                }
                $this->inTransaction = true;
                $this->send(Harness::mqlOk($id, $this->state(), txId: str_repeat(\chr(0x11 + $this->begun++ % 0x11), 16)));
                return null;
            case 'JOIN':
                $engine->extraState |= SessionState::JOINED_TRANSACTION;
                $this->send(Harness::mqlOk($id, $this->state(), txId: str_repeat("\x33", 16)));
                return null;
            case 'COMMIT':
                $this->inMigration = false;
                if ($engine->commitsBefore > 0) {
                    $engine->commitsBefore--;
                    $this->inTransaction = false;
                    $this->send(Harness::mqlOk($id, $this->state()));
                    return null;
                }
                if ($engine->deafCommits) {
                    return 'deaf';
                }
                if ($engine->doubts > 0) {
                    $engine->doubts--;
                    $this->inTransaction = false;
                    $this->send(Harness::error($id, 'COMMIT_OUTCOME_UNKNOWN', ErrorClass::Cancellation, $this->state()));
                    return null;
                }
                if ($engine->commitDrops > 0) {
                    $engine->commitDrops--;
                    $this->close();
                    return 'closed';
                }
                if ($engine->terminations > 0) {
                    $engine->terminations--;
                    $this->send(Harness::sessionTerminated());
                    $this->close();
                    return 'closed';
                }
                $this->inTransaction = false;
                $answer = Harness::mqlOk($id, $this->state());
                if ($engine->conflicts > 0) {
                    $engine->conflicts--;
                    $answer = Harness::error($id, 'TX_CONFLICT_FWW', ErrorClass::Conflict, $this->state());
                }
                if ($engine->commitsWait > 0) {
                    $engine->commitsWait--;
                    $this->out .= $answer;
                    return null;
                }
                $this->send($answer);
                return null;
            case 'ABORT':
                $this->inMigration = false;
                $this->send(Harness::mqlOk($id, $this->state()));
                return null;
            case 'ROLLBACK':
                $this->inMigration = false;
                if ($engine->rollbackDrops > 0) {
                    $engine->rollbackDrops--;
                    $this->close();
                    return 'closed';
                }
                if ($engine->rollbackFailures > 0) {
                    $engine->rollbackFailures--;
                    $this->send(Harness::error($id, 'INTERNAL_ERROR', ErrorClass::Internal, $this->state()));
                    return null;
                }
                $this->inTransaction = false;
                $this->send(Harness::mqlOk($id, $this->state()));
                return null;
            case 'CONFLICT':
                if ($engine->conflicts > 0) {
                    $engine->conflicts--;
                    $this->send(Harness::error($id, 'TX_CONFLICT_FWW', ErrorClass::Conflict, $this->state()));
                    return null;
                }
                $this->send(Harness::mqlOk($id, $this->state(), 1, 1));
                return null;
            case 'FAIL':
                $this->send(Harness::error($id, 'COLLECTION_NOT_FOUND', ErrorClass::User, $this->state()));
                return null;
            case 'CLEANUP':
                $this->send(Harness::error($id, 'ROLLBACK_CLEANUP_FAILED', ErrorClass::Transient, $this->state()));
                return null;
            case 'HANG':
                return 'hang';
            case 'DEAF':
                return 'deaf';
            case 'DOUBT':
                $this->send(Harness::error($id, 'WAL_FLUSH_FAILED', ErrorClass::Transient, $this->state(), outcome: "\x01" . str_repeat("\x22", 16)));
                return null;
            case 'HALF':
                $this->send(Harness::resultSchema($id, Harness::INT32_ID_SCHEMA));
                $this->close();
                return 'closed';
            case 'DROP':
                $this->close();
                return 'closed';
            case 'TERMINATE':
            case 'END':
                $this->end($command);
                return 'closed';
            case 'FROM':
                $this->rows($id, 3);
                return null;
            case 'NOTE':
                $this->send(Harness::statementAnnotations($id, text: $text) . Harness::mqlOk($id, $this->state(), 1, 1));
                return null;
            case 'NOTEFAIL':
                $this->send(Harness::statementAnnotations($id, text: $text) . Harness::error($id, 'UNIQUE_VIOLATION', ErrorClass::User, $this->state()));
                return null;
            case 'NOTEROWS':
                $this->rows($id, 3, Harness::statementAnnotations($id, text: $text));
                return null;
            case 'MANY':
                $this->rows($id, (int) trim(substr(ltrim($text), 4)));
                return null;
            case 'STREAM':
            case 'PREFIX':
            case 'RETURNING':
            case 'FLOOD':
                $this->send(Harness::resultSchema($id, Harness::INT32_ID_SCHEMA) . Harness::row($id, Harness::int32Row(1)));
                return strtolower($command);
            case 'BURST':
                $frames = Harness::resultSchema($id, Harness::INT32_ID_SCHEMA);
                $count = (int) trim(substr(ltrim($text), 5));
                for ($value = 1; $value <= $count; $value++) {
                    $frames .= Harness::row($id, Harness::int32Row($value));
                }
                $this->send($frames);
                return 'burst';
            case 'ROWSCONFLICT':
                $this->send(Harness::resultSchema($id, Harness::INT32_ID_SCHEMA) . Harness::row($id, Harness::int32Row(1)));
                if ($engine->conflicts > 0) {
                    $engine->conflicts--;
                    $this->send(Harness::error($id, 'TX_CONFLICT_FWW', ErrorClass::Conflict, $this->state()));
                } else {
                    $this->send(Harness::resultEnd($id, $this->state()));
                }
                return null;
            case 'SUBSCRIBE':
                $words = preg_split('/\s+/', strtoupper(trim($text)));
                $words = $words === false ? [] : $words;
                $kind = match ($words[2] ?? '') {
                    'PLUGIN' => 3,
                    'DEPENDENCY' => 2,
                    default => 1,
                };
                $this->subscriptions++;
                $this->send(Harness::mqlOk($id, $this->state(), subscriptionId: 'sub_' . $this->nextSubscription++, subscriptionKind: $kind));
                return null;
            case 'UNSUBSCRIBE':
                $this->subscriptions = max(0, $this->subscriptions - 1);
                $this->send(Harness::mqlOk($id, $this->state()));
                return null;
            default:
                $this->send(Harness::mqlOk($id, $this->state(), 1, 1));
                return null;
        }
    }

    /** End the session with its notice, `END` for a SessionEnded and `TERMINATE` for a SessionTerminated. */
    private function end(string $command): void
    {
        $this->send($command === 'END' ? Harness::sessionEnded() : Harness::sessionTerminated());
        $this->close();
    }

    /** A result of `$count` rows, with `$behind` between them and its end. */
    private function rows(int $id, int $count, string $behind = ''): void
    {
        $frames = Harness::resultSchema($id, Harness::INT32_ID_SCHEMA);
        for ($value = 1; $value <= $count; $value++) {
            $frames .= Harness::row($id, Harness::int32Row($value));
        }
        $this->send($frames . $behind . Harness::resultEnd($id, $this->state()));
    }

    private function cancel(int $target): void
    {
        $head = $this->queue[0] ?? null;
        if ($head === null || $head[0] !== $target || $this->holding === null) {
            foreach ($this->queue as [$id, $kind]) {
                if ($id === $target && $kind === 'execute') {
                    $this->cancelled[$id] = true;
                }
            }
            return;
        }
        $holding = $this->holding;
        $state = $this->state();
        switch ($holding) {
            case 'hang':
                if ($this->engine->stops === 'END' || $this->engine->stops === 'TERMINATE') {
                    $this->end($this->engine->stops);
                    return;
                }
                $class = \in_array($this->engine->stops, ['STATEMENT_DRAINED', 'CATALOG_PUBLICATION_RETRY'], true) ? ErrorClass::Transient : ErrorClass::Cancellation;
                $doubt = $this->engine->stops === 'COMMIT_OUTCOME_UNKNOWN' ? "\x01" . str_repeat("\x22", 16) : '';
                $this->send(Harness::error($target, $this->engine->stops, $class, $state, 'Statement stopped.', $doubt));
                break;
            case 'stream':
                $this->send(Harness::error($target, 'CANCELLED', ErrorClass::Cancellation, $state, 'Statement cancelled.'));
                break;
            case 'prefix':
                $this->send(Harness::resultEnd($target, $state));
                break;
            case 'burst':
                $this->send(Harness::resultEnd($target, $state, 1));
                break;
            case 'returning':
                $this->send(Harness::row($target, Harness::int32Row(2)) . Harness::row($target, Harness::int32Row(3)) . Harness::resultEnd($target, $state, 1));
                break;
            case 'flood':
                $frames = '';
                for ($value = 2; $value <= 65; $value++) {
                    $frames .= Harness::row($target, Harness::int32Row($value));
                }
                $this->send($frames);
                return;
            default:
                return;
        }
        array_shift($this->queue);
        $this->holding = null;
        $this->run();
    }
}
