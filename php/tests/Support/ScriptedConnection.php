<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Internal\Binary;
use Mnemic\Protocol\ClientFrames;
use Mnemic\Protocol\Feature;
use Mnemic\Protocol\FrameReader;
use Mnemic\Protocol\Opcode;

/**
 * One connection to a scripted server, which answers one request after another by its server's script.
 */
final class ScriptedConnection
{
    /** The transaction every `BEGIN` of the kit names. */
    private const string TRANSACTION = '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13';

    public bool $open = true;
    /** Whether the client asked to be told of the group. */
    public bool $follows = false;
    /** Whether the client asked for errors that say a stopping server ended a statement. */
    private bool $drains = false;
    /** Whether the server may carry the session on to the one that takes writes. */
    public bool $through = false;
    /** Whether the connection has a database. */
    public bool $session = false;
    private bool $deaf = false;
    private bool $inTransaction = false;
    private string $out = '';
    private readonly FrameReader $reader;
    /** @var list<array{int, string, int}> the requests not answered yet: opcode, body and identifier */
    private array $queue = [];
    /** @var list<mixed>|null what is left of the answer under way */
    private ?array $answer = null;
    private float $waitsUntil = 0.0;
    private ?float $readsAt = null;
    private bool $handshaking;

    /**
     * @param resource $stream
     */
    public function __construct(
        private readonly ScriptedServer $server,
        public readonly mixed $stream,
    ) {
        $this->reader = new FrameReader();
        $this->handshaking = $server->tls;
    }

    public function readable(): void
    {
        if ($this->open && $this->handshaking) {
            $done = @stream_socket_enable_crypto($this->stream, true, \STREAM_CRYPTO_METHOD_TLSv1_2_SERVER | \STREAM_CRYPTO_METHOD_TLSv1_3_SERVER);
            if ($done === false) {
                $this->close();
            }
            if ($done !== true) {
                return;
            }
            $this->handshaking = false;
        }
        while ($this->open && !$this->server->stands) {
            $slowly = $this->server->slowly > 0;
            if ($slowly) {
                // By the clock, so that it reads no slower when the machine has other things to do.
                $this->readsAt ??= microtime(true);
                if (microtime(true) < $this->readsAt) {
                    return;
                }
            }
            $data = @fread($this->stream, 65_536);
            if ($data === false || ($data === '' && feof($this->stream))) {
                $this->close();
                return;
            }
            if ($data === '') {
                return;
            }
            if ($this->server->silent) {
                continue;
            }
            $this->reader->feed($data);
            while (($frame = $this->reader->next()) !== null) {
                $this->frame($frame[0], $frame[1]);
            }
            if ($slowly) {
                $this->server->slowly -= \strlen($data);
                $this->readsAt = ($this->readsAt ?? microtime(true)) + \strlen($data) / $this->server->readsPerSecond;
            }
        }
    }

    public function send(string $frame): void
    {
        $this->out .= $frame;
        $this->flush();
    }

    /** Go on with the answer under way, whose wait may be over. */
    public function tick(): void
    {
        $this->flush();
        while ($this->open && !$this->server->frozen && microtime(true) >= $this->waitsUntil) {
            if ($this->answer === null) {
                if ($this->queue === []) {
                    return;
                }
                $this->answer = $this->begin();
                if ($this->answer === null) {
                    // It is never answered, and nothing behind it.
                    $this->waitsUntil = \INF;
                    return;
                }
            }
            if ($this->answer === []) {
                $this->answer = null;
                array_shift($this->queue);
                continue;
            }
            $this->entry(array_shift($this->answer));
        }
    }

    public function close(): void
    {
        if (!$this->open) {
            return;
        }
        $this->open = false;
        $this->server->connections = array_values(array_filter($this->server->connections, fn(self $other): bool => $other !== $this));
        $this->server->group->detach($this);
        fclose($this->stream);
    }

    private function flush(): void
    {
        while ($this->open && $this->out !== '') {
            $written = @fwrite($this->stream, $this->out);
            if ($written === false) {
                $this->close();
                return;
            }
            if ($written === 0) {
                return;
            }
            $this->out = substr($this->out, $written);
        }
    }

    private function frame(int $opcode, string $body): void
    {
        if ($opcode === Opcode::Ping->value) {
            $pong = function () use ($body): void {
                $this->send(Harness::pong(substr($body, 0, 64)));
            };
            if (!$this->deaf) {
                $this->server->onPing === null ? $pong() : ($this->server->onPing)($pong);
            }
            return;
        }
        if ($opcode === Opcode::CancelRequest->value) {
            return;
        }
        $this->queue[] = [$opcode, $body, Binary::u32($body, 0)];
        $this->tick();
    }

    /** @return list<mixed>|null the entries of the answer to the request at the head of the queue */
    private function begin(): ?array
    {
        [$opcode, $body] = $this->queue[0];
        if ($opcode === Opcode::ResetSession->value) {
            $this->inTransaction = false;
            return ['reset'];
        }
        if ($opcode !== Opcode::ExecuteMql->value) {
            return $this->connect($body);
        }
        $flags = \ord($body[4]);
        $at = 5 + (($flags & 0x04) !== 0 ? 8 : 0);
        $at += ($flags & 0x10) !== 0 ? 16 : 0;
        $declared = null;
        if (($flags & 0x20) !== 0) {
            $position = Binary::i64($body, $at + 4);
            $declared = ['maxStalenessMs' => Binary::u32($body, $at), 'minPosition' => $position === -1 ? null : $position];
            $at += 12;
        }
        $text = substr($body, $at + 4, Binary::i32($body, $at));
        $word = explode(' ', $text)[0];
        if ($word !== 'ROLLBACK') {
            $this->server->received[] = $word;
            $this->server->declared[] = $declared;
            $this->server->group->order[] = [$this->server->id, $word, $declared];
        }
        if (($flags & 0x08) === 0 && $this->server->tells !== null) {
            $this->server->group->unasked[] = $this->server->id . ': ' . $word;
        }
        if ($word === 'SHOW' && $this->server->group->decides === null && !$this->asksRightly($text)) {
            return [Harness::error(0, 'INVALID_STATEMENT')];
        }
        $answer = $this->server->group->decides !== null ? ($this->server->group->decides)($this->server, $this, $text) : $this->server->group->answer($this->server, $word);
        if ($word === 'BEGIN' || $word === 'COMMIT' || $word === 'ROLLBACK') {
            $this->inTransaction = $word === 'BEGIN';
        }
        return $answer;
    }

    /** @return list<mixed> */
    private function connect(string $body): array
    {
        $length = Binary::u16($body, 6);
        $this->session = $length > 0;
        $this->server->connects++;
        $at = 6;
        for ($i = 0; $i < 3; $i++) {
            $at += 2 + Binary::u16($body, $at);
        }
        $features = \strlen($body) >= $at + 4 ? Binary::u32($body, $at) : 0;
        $this->follows = ($features & Feature::ServerGroup->value) !== 0;
        $this->drains = ($features & Feature::StatementDrained->value) !== 0;
        $this->through = $this->follows && $this->session && ($features & Feature::ServedHere->value) === 0;
        $refused = $this->through && $this->server->group->carries !== null && !($this->server->group->carries)()
            ? 'Transient/BUSY'
            : $this->server->refusal($this->session);
        if ($refused !== null) {
            return [$refused];
        }
        $report = $this->follows ? $this->server->report() : null;
        return [ClientFrames::frame(Opcode::Ok->value, pack('VVvv', 0, 0, 1, 5) . '1.2.0' . ($report ?? '')), ...(($this->session ? $this->server->hangsUp : $this->server->endsWatches) ? ['(close)'] : [])];
    }

    private function entry(mixed $entry): void
    {
        if (\is_array($entry)) {
            $entry = Kit::object($entry);
            if (isset($entry['push'])) {
                $this->server->change(Kit::object($entry['push']));
            } elseif (isset($entry['change'])) {
                $this->server->group->change(Kit::object($entry['change']));
            } elseif (isset($entry['times'])) {
                $this->send(str_repeat($this->bytes(Kit::string($entry['frame'])), Kit::int($entry['times'])));
            } else {
                $this->waitsUntil = microtime(true) + Kit::int($entry['waitMs']) / 1000;
            }
            return;
        }
        $name = Kit::string($entry);
        if ($name === '(close)') {
            $this->close();
            return;
        }
        if ($name === '(deaf)') {
            $this->deaf = true;
            return;
        }
        if ($name === '(silent)') {
            $this->server->frozen = true;
            return;
        }
        if ($name === 'done') {
            $name = $this->inTransaction ? 'done, in the transaction' : 'done, no transaction';
        }
        if ($this->drains || !str_contains($name, 'STATEMENT_DRAINED')) {
            $this->send($this->bytes($name));
        }
    }

    /** A frame the kit names, for the request that is answered. */
    private function bytes(string $name): string
    {
        $frame = $this->server->group->frames[$name] ?? $name;
        return \ord($frame[4]) >= 0x80 ? substr($frame, 0, 5) . Binary::packU32($this->queue[0][2]) . substr($frame, 9) : $frame;
    }

    /** Whether a question about a transaction names the one its `BEGIN` told, and gives an age and a wait it may. */
    private function asksRightly(string $text): bool
    {
        if (preg_match("/\\ASHOW TRANSACTION OUTCOME '" . self::TRANSACTION . "' OPTION\\(AGE '([0-9]+)(ms|s)'(?:, WAIT '([0-9]+)(ms|s)')?\\)\\z/", $text, $match) !== 1 || (!isset($match[3]) && !$this->server->needsNoWait)) {
            return false;
        }
        $age = (int) $match[1] * ($match[2] === 's' ? 1000 : 1);
        $wait = (int) ($match[3] ?? 0) * (($match[4] ?? 's') === 's' ? 1000 : 1);
        return $age >= $this->server->leastAgeMs && $wait <= min(5_000, $this->server->group->settleMs);
    }
}
