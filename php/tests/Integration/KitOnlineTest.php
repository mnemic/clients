<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Integration;

use Mnemic\DateTime;
use Mnemic\Exception\UserException;
use Mnemic\MqlType;
use Mnemic\Protocol\ClientFrames;
use Mnemic\Protocol\Opcode;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\KitFrames;
use Mnemic\Tests\Support\KitResults;
use Mnemic\Typed;

/**
 * The conformance kit against the live server, as every client runs it: `results.json` on a fresh database, each
 * case's schema, rows and end compared with the kit's, binding what `varies` lists and leaving the server's clock in
 * `Meta.CreatedAt` uncompared; and `sessions.json`'s server scenarios without a gate over raw sockets, each on a fresh
 * database the run names, with the kit's root password replaced by the server's.
 */
final class KitOnlineTest extends IntegrationTestCase
{
    private const array CLOCK_CASES = ["a polymorphic collection's rows", 'subtype fields added after the rows were written'];

    public function testTheResultsOfTheKitAgainstTheLiveServer(): void
    {
        $results = Kit::load('results.json');
        $setup = array_map(Kit::string(...), Kit::list($results['setup']));
        $connection = $this->prepared('php_kit', $setup);
        $ran = 0;
        foreach (Kit::entries('results.json', 'cases') as $case) {
            $name = Kit::string($case['name']);
            $parameters = [];
            foreach (Kit::list($case['parameters']) as $parameter) {
                $parameter = Kit::object($parameter);
                $type = Kit::string($parameter['type']);
                $parameters[Kit::string($parameter['name'])] = Typed::of(MqlType::fromName($type), Kit::value($type, $parameter['value']));
            }
            $rows = $connection->query(Kit::string($case['mql']), $parameters, KitFrames::options(Kit::object($case['options'])));
            $schema = $rows->schema();
            self::assertNotNull($schema, $name . ': the statement answered without rows');
            $expected = Kit::object($case['expected']);
            $wantSchema = Kit::object($expected['schema']);
            $gotSchema = KitResults::schemaJson($schema);
            $bound = [];
            foreach (array_map(Kit::string(...), Kit::list($case['varies'])) as $pointer) {
                self::assertStringStartsWith('/expected/schema/', $pointer, $name);
                $parts = array_map(static fn(string $part): string => str_replace(['~1', '~0'], ['/', '~'], $part), explode('/', substr($pointer, \strlen('/expected/schema/'))));
                $live = self::at($gotSchema, $parts);
                $kit = self::at($wantSchema, $parts);
                $key = json_encode($kit, \JSON_THROW_ON_ERROR);
                if (\array_key_exists($key, $bound)) {
                    self::assertSame($bound[$key], $live, $name . ': ' . $pointer . ' bound earlier to another value');
                }
                $bound[$key] = $live;
                self::put($wantSchema, $parts, $live);
            }
            self::assertSame(KitResults::sorted($wantSchema), KitResults::sorted($gotSchema), $name . ': the schema');
            $wantRows = Kit::list($expected['rows']);
            $extensions = \array_key_exists('extensions', $expected) ? KitResults::expectedExtensions($schema, Kit::list($expected['extensions'])) : null;
            $index = 0;
            foreach ($rows as $row) {
                self::assertArrayHasKey($index, $wantRows, $name . ': more rows than the kit holds');
                $want = Kit::object($wantRows[$index]);
                if (\in_array($name, self::CLOCK_CASES, true) && $row->has('Meta')) {
                    // The server's clock writes Meta.CreatedAt, which an online run leaves uncompared.
                    $meta = $row['Meta'];
                    if (\is_array($meta) && ($meta['CreatedAt'] ?? null) instanceof DateTime && \is_array($want['Meta'] ?? null)) {
                        $want['Meta']['CreatedAt'] = $meta['CreatedAt']->toString();
                    }
                }
                $values = KitResults::expectedRows($schema, [$want])[0];
                self::assertTrue(Kit::same($values, $row->toArray()), $name . ': row ' . $index . ' ' . Kit::show($row->toArray()) . ' is not ' . Kit::show($values));
                if ($extensions !== null) {
                    self::assertTrue(Kit::same($extensions[$index], $row->extension), $name . ': the extension of row ' . $index);
                }
                $index++;
            }
            self::assertCount($index, $wantRows, $name . ': the row count');
            $end = Kit::object($case['end']);
            $outcome = $rows->outcome();
            self::assertSame($end['statementOutcome'], $outcome->statementOutcome, $name . ': the statement outcome');
            self::assertSame(Kit::string($end['totalCount']), (string) ($outcome->totalCount ?? -1), $name . ': the total count');
            $ran++;
        }
        self::assertGreaterThan(0, $ran);
    }

    public function testTheServerScenariosOfTheKitAgainstTheLiveServer(): void
    {
        $sessions = Kit::load('sessions.json');
        $setup = Kit::object($sessions['setup']);
        $server = $this->connect();
        foreach (array_map(Kit::string(...), Kit::list($setup['server'])) as $statement) {
            try {
                $server->execute($statement);
            } catch (UserException $error) {
                // A user an earlier run created stays; anything else fails.
                if (!str_contains($statement, 'USER')) {
                    throw $error;
                }
            }
        }
        $kitRoot = '';
        foreach (Kit::list($setup['users']) as $user) {
            $user = Kit::object($user);
            if ($user['administrator'] === true) {
                $kitRoot = Kit::string($user['password']);
            }
        }
        $kitDatabase = Kit::string($setup['database']);
        $statements = array_map(Kit::string(...), Kit::list($setup['statements']));
        $ran = 0;
        foreach (Kit::entries('sessions.json', 'scenarios') as $scenario) {
            if ($scenario['kind'] !== 'server' || isset($scenario['gate'])) {
                continue;
            }
            $database = $this->database('php_kit_' . $kitDatabase);
            $prepared = $this->connect($database);
            foreach ($statements as $statement) {
                $prepared->execute($statement);
            }
            $prepared->close();
            $this->replay($scenario, $kitRoot, $kitDatabase, $database);
            $ran++;
        }
        self::assertGreaterThan(0, $ran, 'sessions.json holds no ungated server scenario');
    }

    /**
     * @param array<string, mixed> $scenario
     */
    private function replay(array $scenario, string $kitRoot, string $kitDatabase, string $database): void
    {
        $name = Kit::string($scenario['name']);
        $varies = array_map(Kit::string(...), Kit::list($scenario['varies'] ?? []));
        $bound = [];
        $url = self::url('');
        /** @var array<int, resource> $sockets */
        $sockets = [];
        try {
            foreach (Kit::list($scenario['steps']) as $index => $step) {
                $step = Kit::object($step);
                if (isset($step['expect'])) {
                    continue;
                }
                $number = isset($step['connection']) ? Kit::int($step['connection']) : 1;
                if (!isset($sockets[$number])) {
                    $errorCode = 0;
                    $errorText = '';
                    $socket = stream_socket_client('tcp://' . $url->host . ':' . $url->port, $errorCode, $errorText, 15);
                    self::assertIsResource($socket, $name . ': ' . $errorText);
                    stream_set_timeout($socket, 15);
                    $sockets[$number] = $socket;
                }
                $socket = $sockets[$number];
                $pointer = '/steps/' . $index . '/receive';
                if (isset($step['send'])) {
                    fwrite($socket, self::outgoing($step, $kitRoot, $url->password ?? '', $kitDatabase, $database));
                } elseif (isset($step['receive'])) {
                    $live = self::readFrame($socket);
                    self::assertNotNull($live, $name . ': ' . $pointer . ': the stream ended, where the kit has a frame');
                    $this->compareFrame($name, $pointer, Kit::object($step['receive']), $live, $varies, $bound);
                } elseif (($step['close'] ?? null) === 'client') {
                    fclose($socket);
                    unset($sockets[$number]);
                } elseif (($step['close'] ?? null) === 'server') {
                    $frame = self::readFrame($socket);
                    self::assertNull($frame, \sprintf('%s: step %d: the frame %s, where the server ends its stream', $name, $index, bin2hex($frame ?? '')));
                }
            }
        } finally {
            foreach ($sockets as $socket) {
                fclose($socket);
            }
        }
    }

    /**
     * The bytes a send step writes: a Connect, with session parameters or without, rebuilt from its fields with the
     * kit's root password replaced by the server's and the kit's database by the run's, an ExecuteMql naming the kit's
     * database rebuilt with the run's, and every other frame, a raw step's included, as it is.
     *
     * @param array<string, mixed> $step
     */
    private static function outgoing(array $step, string $kitRoot, string $password, string $kitDatabase, string $database): string
    {
        $send = Kit::object($step['send']);
        if (!isset($send['frame'])) {
            return Kit::bytes($send['bytes']);
        }
        if (($step['raw'] ?? false) === true || !isset($send['opcode'])) {
            return Kit::bytes($send['frame']);
        }
        $fields = Kit::object($send['fields']);
        $opcode = Kit::int($send['opcode']);
        if ($opcode === Opcode::Connect->value || $opcode === Opcode::ConnectWithSessionParameters->value) {
            $requestId = Kit::int($fields['requestId']);
            $dbName = Kit::string($fields['dbName']) === $kitDatabase ? $database : Kit::string($fields['dbName']);
            $user = Kit::string($fields['user']);
            $secret = Kit::string($fields['password']) === $kitRoot ? $password : Kit::string($fields['password']);
            $features = Kit::int($fields['features'] ?? 0);
            return ClientFrames::frame($opcode, $opcode === Opcode::Connect->value
                ? ClientFrames::connect($requestId, $dbName, $user, $secret, $features)
                : ClientFrames::connectWithSessionParameters($requestId, $dbName, $user, $secret, KitFrames::sessionParameters($fields), $features));
        }
        $named = '[' . $kitDatabase . ']';
        if ($opcode === Opcode::ExecuteMql->value && str_contains(Kit::string($fields['mql']), $named)) {
            return ClientFrames::frame($opcode, ClientFrames::executeMql(
                Kit::int($fields['requestId']),
                str_replace($named, '[' . $database . ']', Kit::string($fields['mql'])),
                KitFrames::parameters($fields),
                KitFrames::options($fields),
            ));
        }
        return Kit::bytes($send['frame']);
    }

    /**
     * One whole frame, its length included, or null at the end of the stream.
     *
     * @param resource $socket
     */
    private static function readFrame(mixed $socket): ?string
    {
        $header = self::readExactly($socket, 4);
        if ($header === null) {
            return null;
        }
        $length = unpack('V', $header);
        self::assertIsArray($length);
        self::assertIsInt($length[1]);
        $body = self::readExactly($socket, $length[1]);
        self::assertNotNull($body, 'The stream ended inside a frame.');
        return $header . $body;
    }

    /**
     * @param resource $socket
     */
    private static function readExactly(mixed $socket, int $length): ?string
    {
        $data = '';
        while (\strlen($data) < $length) {
            $chunk = fread($socket, max(1, $length - \strlen($data)));
            if ($chunk === false || $chunk === '') {
                self::assertFalse(stream_get_meta_data($socket)['timed_out'], 'A read of the server timed out.');
                return $data === '' ? null : throw new \RuntimeException('The stream ended inside a frame.');
            }
            $data .= $chunk;
        }
        return $data;
    }

    /**
     * Compare a frame read with the kit's: byte for byte, or field by field, binding the values `varies` lists.
     *
     * @param array<string, mixed>  $receive
     * @param list<string>          $varies
     * @param array<string, mixed>  $bound
     */
    private function compareFrame(string $name, string $pointer, array $receive, string $live, array $varies, array &$bound): void
    {
        $varying = array_filter($varies, static fn(string $place): bool => str_starts_with($place, $pointer . '/'));
        if ($varying === []) {
            self::assertSame(Kit::string($receive['frame']), bin2hex($live), $name . ': ' . $pointer);
            return;
        }
        $opcode = \ord($live[4]);
        self::assertSame(Kit::int($receive['opcode']), $opcode, $name . ': ' . $pointer . ': the opcode');
        $fields = Kit::object($receive['fields']);
        $parsed = KitFrames::parse($opcode, substr($live, 5), \array_key_exists('protocolVersion', $fields) ? 'Connect' : 'ResetSession');
        $properties = get_object_vars($parsed);
        $names = array_keys($fields);
        sort($names);
        foreach ($names as $field) {
            self::assertArrayHasKey($field, $properties, $name . ': ' . $field);
            [$want, $got] = KitFrames::comparable($parsed, $field, $fields[$field], $properties[$field]);
            if (!\in_array($pointer . '/fields/' . $field, $varies, true)) {
                self::assertSame($want, $got, $name . ': ' . $pointer . '/fields/' . $field);
                continue;
            }
            $key = json_encode($want, \JSON_THROW_ON_ERROR);
            if (\array_key_exists($key, $bound)) {
                self::assertSame($bound[$key], $got, $name . ': ' . $pointer . '/fields/' . $field . ' bound earlier to another value');
            }
            $bound[$key] = $got;
        }
    }

    /**
     * @param array<array-key, mixed> $document
     * @param list<string>            $parts
     */
    private static function at(array $document, array $parts): mixed
    {
        $node = $document;
        foreach ($parts as $part) {
            self::assertIsArray($node);
            self::assertArrayHasKey(ctype_digit($part) ? (int) $part : $part, $node);
            $node = $node[ctype_digit($part) ? (int) $part : $part];
        }
        return $node;
    }

    /**
     * @param array<array-key, mixed> $document
     * @param list<string>            $parts
     */
    private static function put(array &$document, array $parts, mixed $value): void
    {
        $node = &$document;
        foreach ($parts as $part) {
            if (!\is_array($node)) {
                return;
            }
            $node = &$node[ctype_digit($part) ? (int) $part : $part];
        }
        $node = $value;
    }
}
