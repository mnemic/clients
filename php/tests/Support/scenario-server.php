<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

// Plays the server of one scenario of the repository's scenarios/, whose server.json says how to read them, on loopback:
// `php scenario-server.php FILE NAME`. It prints its port, then `ended` once it ended a connection, and, when its standard
// input ends, what each connection received, as JSON.

/** @var array{string, string, string} $argv */
$folder = dirname(__DIR__, 3) . '/scenarios/';
/** @var array{frames: array<string, string>, server: array<string, list<string|list<string>>>} $script */
$script = json_decode((string) file_get_contents($folder . 'server.json'), true, 32, JSON_THROW_ON_ERROR);
/** @var array{scenarios: list<array{name: string, connections?: list<array<string, list<string|list<string>>>>, then: array{received: list<list<string>>}}>} $file */
$file = json_decode((string) file_get_contents($folder . $argv[1]), true, 32, JSON_THROW_ON_ERROR);
$scenario = array_values(array_filter($file['scenarios'], static fn(array $one): bool => $one['name'] === $argv[2]))[0];
$connects = str_starts_with($scenario['then']['received'][0][0], 'Connect');

$listener = stream_socket_server('tcp://127.0.0.1:0');
if ($listener === false) {
    throw new RuntimeException('The scenario\'s server could not listen.');
}
$integer = static function (string $bytes, int $at = 0): int {
    return ord($bytes[$at]) | ord($bytes[$at + 1]) << 8 | ord($bytes[$at + 2]) << 16 | ord($bytes[$at + 3]) << 24;
};
$name = (string) stream_socket_get_name($listener, false);
fwrite(STDOUT, substr($name, (int) strrpos($name, ':') + 1) . "\n");

/** @var array<int, resource> $streams */
$streams = [];
/** @var array<int, string> $buffers */
$buffers = [];
/** @var list<list<string>> $received */
$received = [];
/** @var array<int, array<int, string>> $unanswered */
$unanswered = [];
/** @var array<string, int> $answered */
$answered = [];
/**
 * Take the next whole request of a connection, which is noted, and answer the pings before it: its id and its key among
 * the answers, or null when none has arrived.
 */
$next = static function (int $index) use (&$streams, &$buffers, &$received, &$unanswered, $integer, $scenario, $script, $connects): ?array {
    while (strlen($buffers[$index]) >= 4) {
        $length = $integer($buffers[$index]);
        if (strlen($buffers[$index]) < 4 + $length) {
            return null;
        }
        $opcode = ord($buffers[$index][4]);
        $body = substr($buffers[$index], 5, $length - 1);
        $buffers[$index] = substr($buffers[$index], 4 + $length);
        if ($opcode === 0x70) {
            fwrite($streams[$index], pack('VC', $length, 0x71) . $body);
            continue;
        }
        $id = $integer($body);
        if ($opcode === 0x60 || $opcode === 0x63) {
            $key = $opcode === 0x60 ? 'Connect' : 'ConnectWithSessionParameters';
            if ($connects) {
                $received[$index][] = $key;
            }
        } elseif ($opcode === 0x61) {
            $key = 'ResetSession';
        } elseif ($opcode === 0x62) {
            $received[$index][] = '(cancel)';
            $key = '(cancel) ' . ($unanswered[$index][$id] ?? '');
            unset($unanswered[$index][$id]);
        } else {
            $flags = ord($body[4]);
            $at = 5 + (($flags & 0x04) !== 0 ? 8 : 0) + (($flags & 0x10) !== 0 ? 16 : 0);
            $text = substr($body, $at + 4, $integer($body, $at));
            $key = isset($scenario['connections'][$index][$text]) || isset($script['server'][$text]) ? $text : explode(' ', $text)[0];
            $received[$index][] = $key;
        }
        return [$id, $key];
    }
    return null;
};

while (true) {
    $read = [STDIN, $listener, ...$streams];
    $write = $except = [];
    if (stream_select($read, $write, $except, 30) === 0) {
        exit(1);
    }
    if (in_array(STDIN, $read, true)) {
        fwrite(STDOUT, json_encode($received, JSON_THROW_ON_ERROR) . "\n");
        exit(0);
    }
    if (in_array($listener, $read, true)) {
        $stream = stream_socket_accept($listener, 0);
        if ($stream !== false) {
            stream_set_blocking($stream, false);
            $streams[count($received)] = $stream;
            $buffers[count($received)] = '';
            $unanswered[count($received)] = [];
            $received[] = [];
        }
    }
    foreach ($streams as $index => $stream) {
        if (!in_array($stream, $read, true)) {
            continue;
        }
        $data = fread($stream, 65536);
        if ($data === false || ($data === '' && feof($stream))) {
            fclose($stream);
            unset($streams[$index]);
            continue;
        }
        $buffers[$index] .= $data;
        $behind = [];
        while (isset($streams[$index]) && ($request = array_shift($behind) ?? $next($index)) !== null) {
            [$id, $key] = $request;
            $answers = ($scenario['connections'][$index] ?? []) + $script['server'];
            $answer = $answers[$key] ?? [];
            if (is_array($answer[0] ?? null)) {
                $time = $answered[$key] = ($answered[$key] ?? 0) + 1;
                $answer = (array) $answer[min($time, count($answer)) - 1];
            }
            /** @var list<string> $actions */
            $actions = $answer;
            if ($actions === [] || $actions[count($actions) - 1] === 'row') {
                $unanswered[$index][$id] = $key;
            }
            foreach ($actions as $action) {
                if ($action === '(wait)') {
                    // What arrives until 100 milliseconds pass without anything is noted now and answered behind this answer.
                    do {
                        while (($request = $next($index)) !== null) {
                            $behind[] = $request;
                        }
                        [$read, $write, $except] = [[$stream], [], []];
                        $data = stream_select($read, $write, $except, 0, 100_000) === 0 ? '' : (string) fread($stream, 65536);
                        $buffers[$index] .= $data;
                    } while ($data !== '');
                    $received[$index][] = '(answer)';
                    continue;
                }
                if ($action === '(close)') {
                    stream_socket_shutdown($stream, STREAM_SHUT_RDWR);
                    fclose($stream);
                    unset($streams[$index]);
                    fwrite(STDOUT, "ended\n");
                    break;
                }
                $frame = (string) hex2bin($script['frames'][$action]);
                fwrite($stream, ord($frame[4]) >= 0x80 ? substr_replace($frame, pack('V', $id), 5, 4) : $frame);
            }
        }
    }
}
