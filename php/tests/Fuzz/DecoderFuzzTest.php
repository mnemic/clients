<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Fuzz;

use Mnemic\ConnectionUrl;
use Mnemic\Exception\NameException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\UrlException;
use Mnemic\Internal\CertificateFingerprint;
use Mnemic\Mql\BracketedName;
use Mnemic\Mql\Scanner;
use Mnemic\Protocol\ConnectionState;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\FrameReader;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Protocol\Opcode;
use Mnemic\Protocol\Parameters;
use Mnemic\Protocol\RowDecoder;
use Mnemic\Protocol\Schema\SchemaDecoder;
use Mnemic\Tests\Support\Harness;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\KitFrames;
use Mnemic\Tests\Support\Mutator;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Fuzzing every decoder with seeded inputs: whatever bytes arrive, a decoder returns a value or throws a
 * `ProtocolException`, promptly; nothing else escapes it. The walk a server certificate's fingerprint is taken by, whose
 * input is whatever a server presents, returns a fingerprint or none, promptly, and throws nothing. Random bytes reach
 * the shallow checks and mutations of the kit's payloads and certificates, bytes replaced, cut, inserted and boundary
 * values written over lengths, reach the deep ones. Each seed draws the same inputs on every run, so a failure names the
 * seed that replays it.
 */
final class DecoderFuzzTest extends TestCase
{
    private const int EXAMPLES = 400;
    /** The longest one input may take, in seconds, so a decoder that loops on a crafted length fails the run. */
    private const float DEADLINE = 2.0;

    /**
     * @return array<string, array{int}>
     */
    public static function seeds(): array
    {
        return ['seed 1' => [1], 'seed 2' => [20_261_121], 'seed 3' => [0x5EED]];
    }

    /**
     * @return non-empty-list<string>
     */
    private static function serverBodies(): array
    {
        $bodies = [];
        foreach (Kit::entries('frames.json', 'frames') as $frame) {
            if ($frame['direction'] === 'server') {
                $bodies[] = Kit::bytes($frame['payload']);
            }
        }
        foreach (Kit::entries('frames.json', 'malformed') as $frame) {
            $bodies[] = Kit::bytes($frame['payload']);
        }
        \assert($bodies !== []);
        return $bodies;
    }

    /**
     * @return non-empty-list<array{string, list<string>}>
     */
    private static function results(): array
    {
        $results = [];
        foreach (Kit::entries('results.json', 'cases') as $case) {
            $results[] = [Kit::bytes($case['schema']), array_map(Kit::bytes(...), Kit::list($case['rows']))];
        }
        \assert($results !== []);
        return $results;
    }

    /**
     * Run `$decode` on each of `$inputs`, which may only return or throw a ProtocolException, within the deadline.
     *
     * @param iterable<int, string> $inputs
     * @param \Closure(string): mixed $decode
     */
    private static function onlyProtocolFaults(int $seed, iterable $inputs, \Closure $decode): void
    {
        foreach ($inputs as $index => $input) {
            $started = hrtime(true);
            try {
                $decode($input);
            } catch (ProtocolException) {
                // A refusal is the answer a malformed input gets.
            } catch (\Throwable $error) {
                self::fail(\sprintf('Seed %d, input %d (%s): %s %s', $seed, $index, bin2hex($input), $error::class, $error->getMessage()));
            }
            $elapsed = (hrtime(true) - $started) / 1e9;
            self::assertLessThan(self::DEADLINE, $elapsed, \sprintf('Seed %d, input %d took %.2f s.', $seed, $index, $elapsed));
        }
    }

    /**
     * @param non-empty-list<string> $seeds
     *
     * @return \Generator<int, string>
     */
    private static function mutations(Mutator $mutator, array $seeds): \Generator
    {
        for ($index = 0; $index < self::EXAMPLES; $index++) {
            yield $index => $mutator->mutate($mutator->pick($seeds));
        }
    }

    /**
     * @return \Generator<int, string>
     */
    private static function randomBytes(Mutator $mutator, int $maxLength): \Generator
    {
        for ($index = 0; $index < self::EXAMPLES; $index++) {
            yield $index => $mutator->bytes($maxLength);
        }
    }

    #[DataProvider('seeds')]
    public function testFrameParsersTakeAnyBody(int $seed): void
    {
        $mutator = new Mutator($seed);
        $opcodes = [Opcode::Ok, Opcode::Error, Opcode::ResultEnd, Opcode::MqlOk, Opcode::Pong, Opcode::ChangeNotification,
            Opcode::SchemaChanged, Opcode::PluginNotification, Opcode::SubscriptionEnded, Opcode::SessionTerminated,
            Opcode::SessionEnded, Opcode::StatementAnnotations];
        $parse = static function (string $body) use ($mutator, $opcodes): mixed {
            $opcode = $mutator->pick($opcodes);
            return KitFrames::parse($opcode->value, $body, $mutator->pick(['Connect', 'ResetSession', KitFrames::ASKED_OUTCOME]));
        };
        self::onlyProtocolFaults($seed, self::randomBytes($mutator, 128), $parse);
        self::onlyProtocolFaults($seed, self::mutations($mutator, self::serverBodies()), $parse);
    }

    #[DataProvider('seeds')]
    public function testTheSchemaDecoderTakesAnyPayload(int $seed): void
    {
        $mutator = new Mutator($seed);
        $schemas = array_map(static fn(array $result): string => $result[0], self::results());
        \assert($schemas !== []);
        self::onlyProtocolFaults($seed, self::randomBytes($mutator, 256), static fn(string $payload): mixed => SchemaDecoder::decode("\xFF\x01" . $payload));
        self::onlyProtocolFaults($seed, self::mutations($mutator, $schemas), static fn(string $payload): mixed => SchemaDecoder::decode($payload));
    }

    #[DataProvider('seeds')]
    public function testTheRowDecoderTakesAnyDocument(int $seed): void
    {
        $mutator = new Mutator($seed);
        foreach (self::results() as [$schema, $rows]) {
            $decoder = new RowDecoder(SchemaDecoder::decode($schema));
            $decode = static fn(string $document): mixed => $decoder->decode($document);
            if ($rows !== []) {
                self::onlyProtocolFaults($seed, self::mutations($mutator, $rows), $decode);
            }
            self::onlyProtocolFaults($seed, (static function () use ($mutator): \Generator {
                for ($index = 0; $index < 50; $index++) {
                    yield $index => $mutator->bytes(256);
                }
            })(), $decode);
        }
    }

    #[DataProvider('seeds')]
    public function testTheValueDecoderTakesAnyTagAndBytes(int $seed): void
    {
        $mutator = new Mutator($seed);
        self::onlyProtocolFaults($seed, self::randomBytes($mutator, 64), static function (string $body) use ($mutator): mixed {
            $reader = new Reader($body, 'A parameter');
            return Parameters::decode($mutator->int(0, 255), $reader);
        });
    }

    #[DataProvider('seeds')]
    public function testTheFrameReaderTakesAnyStream(int $seed): void
    {
        $mutator = new Mutator($seed);
        self::onlyProtocolFaults($seed, self::randomBytes($mutator, 512), static function (string $stream) use ($mutator): mixed {
            $reader = new FrameReader();
            $position = 0;
            while ($position < \strlen($stream)) {
                $size = $mutator->int(1, 64);
                $reader->feed(substr($stream, $position, $size));
                $position += $size;
                while ($reader->next() !== null) {
                    // Every whole frame is cut and dropped.
                }
            }
            $reader->endOfStream();
            return null;
        });
    }

    /**
     * Valid server streams for a connection with requests 2 and 3 awaiting their answers.
     *
     * @return non-empty-list<string>
     */
    private static function answerStreams(): array
    {
        $streams = [];
        foreach (self::results() as [$schema, $rows]) {
            $stream = Harness::resultSchema(2, $schema);
            foreach ($rows as $row) {
                $stream .= Harness::row(2, $row);
            }
            $streams[] = $stream . Harness::resultEnd(2) . Harness::mqlOk(3, subscriptionId: 'sub_0000000000000001');
        }
        foreach (Kit::entries('frames.json', 'frames') as $frame) {
            $opcode = Kit::int($frame['opcode']);
            if ($frame['direction'] === 'server' && $opcode !== Opcode::Ok->value && $opcode !== Opcode::Pong->value) {
                $streams[] = Harness::mqlOk(2) . Harness::mqlOk(3, subscriptionId: 'sub_0000000000000001') . Kit::bytes($frame['frame']);
            }
        }
        return $streams;
    }

    #[DataProvider('seeds')]
    public function testTheConnectionTurnsAnyBytesIntoEvents(int $seed): void
    {
        $mutator = new Mutator($seed);
        $streams = self::answerStreams();
        for ($index = 0; $index < self::EXAMPLES; $index++) {
            $stream = $mutator->mutate($mutator->pick($streams));
            $harness = new Harness();
            $harness->connected();
            $first = $harness->execute();
            $second = $harness->execute();
            $position = 0;
            try {
                while ($position < \strlen($stream)) {
                    $size = $mutator->int(1, 64);
                    $harness->bytes(substr($stream, $position, $size));
                    $position += $size;
                }
                $eof = $mutator->int(0, 1) === 1;
                if ($eof) {
                    $harness->eof();
                }
            } catch (\Throwable $error) {
                self::fail(\sprintf('Seed %d, stream %d (%s): the core threw %s %s', $seed, $index, bin2hex($stream), $error::class, $error->getMessage()));
            }
            $core = $harness->core;
            if ($core->state() === ConnectionState::Faulted) {
                $closed = $harness->ofType(ConnectionClosed::class);
                self::assertInstanceOf(ProtocolException::class, $closed[\count($closed) - 1]->error);
                self::assertSame(0, $core->pendingRequests());
            }
            if ($eof) {
                self::assertNotSame(ConnectionState::Open, $core->state());
            }
            self::assertLessThan($second, $first);
        }
    }

    /**
     * The DER of every certificate of the kit's `fingerprints.json`.
     *
     * @return non-empty-list<string>
     */
    private static function certificates(): array
    {
        $certificates = [];
        foreach (Kit::entries('fingerprints.json', 'certificates') as $entry) {
            $der = base64_decode((string) preg_replace('/-----[A-Z ]+-----|[\t\n\x0B\f\r ]+/', '', Kit::string($entry['pem'])), true);
            \assert(\is_string($der));
            $certificates[] = $der;
        }
        \assert($certificates !== []);
        return $certificates;
    }

    /**
     * Where the contents of the DER element at `$offset` begin and where the element ends, read from its header alone,
     * for an element the walk has already read.
     *
     * @return array{int, int}
     */
    private static function span(string $der, int $offset): array
    {
        $first = \ord($der[$offset + 1]);
        if ($first < 0x80) {
            return [$offset + 2, $offset + 2 + $first];
        }
        $count = $first & 0x7F;
        $length = (int) hexdec(bin2hex(substr($der, $offset + 2, $count)));
        return [$offset + 2 + $count, $offset + 2 + $count + $length];
    }

    /**
     * Take the fingerprint of each of `$inputs` within the deadline: none, or the SHA-256 of one whole DER SEQUENCE
     * that the walk cut out of the input's `tbsCertificate`. A warning or an exception fails the run with the seed and
     * the input that replay it.
     *
     * @param iterable<int, string> $inputs
     */
    private static function fingerprintOrNone(int $seed, iterable $inputs): void
    {
        foreach ($inputs as $index => $input) {
            $context = \sprintf('Seed %d, input %d (%s)', $seed, $index, bin2hex($input));
            $started = hrtime(true);
            set_error_handler(static function (int $level, string $message): never {
                throw new \ErrorException($message, 0, $level);
            });
            try {
                $fingerprint = CertificateFingerprint::compute($input);
                $subjectPublicKeyInfo = CertificateFingerprint::subjectPublicKeyInfo($input);
            } catch (\Throwable $error) {
                self::fail(\sprintf('%s: %s %s', $context, $error::class, $error->getMessage()));
            } finally {
                restore_error_handler();
            }
            $elapsed = (hrtime(true) - $started) / 1e9;
            self::assertLessThan(self::DEADLINE, $elapsed, \sprintf('%s took %.2f s.', $context, $elapsed));
            if ($subjectPublicKeyInfo === null) {
                self::assertNull($fingerprint, $context);
                continue;
            }
            self::assertStringStartsWith("\x30", $subjectPublicKeyInfo, $context);
            self::assertSame(\strlen($subjectPublicKeyInfo), self::span($subjectPublicKeyInfo, 0)[1], $context);
            [$certificate] = self::span($input, 0);
            [$tbs, $tbsEnd] = self::span($input, $certificate);
            $at = strpos($input, $subjectPublicKeyInfo, $tbs);
            self::assertIsInt($at, $context);
            self::assertLessThanOrEqual($tbsEnd, $at + \strlen($subjectPublicKeyInfo), $context);
            self::assertSame(hash('sha256', $subjectPublicKeyInfo, true), $fingerprint, $context);
        }
    }

    #[DataProvider('seeds')]
    public function testTheCertificateWalkTakesAnyBytes(int $seed): void
    {
        $mutator = new Mutator($seed);
        self::fingerprintOrNone($seed, self::randomBytes($mutator, 256));
        self::fingerprintOrNone($seed, self::mutations($mutator, self::certificates()));
        $texts = [];
        foreach (Kit::entries('fingerprints.json', 'certificates') as $entry) {
            $text = Kit::string($entry['fingerprint']);
            array_push($texts, $text, strtolower($text), implode(':', str_split($text, 2)));
        }
        \assert($texts !== []);
        for ($index = 0; $index < self::EXAMPLES; $index++) {
            $text = $mutator->mutate($mutator->pick($texts));
            $fingerprint = CertificateFingerprint::parse($text);
            if ($fingerprint !== null) {
                // A text the grammar reads names the bytes its digits spell, which the canonical text spells again.
                $replay = \sprintf('Seed %d, text %d (%s)', $seed, $index, bin2hex($text));
                self::assertSame(strtoupper(str_replace(':', '', $text)), CertificateFingerprint::canonical($fingerprint), $replay);
            }
        }
    }

    #[DataProvider('seeds')]
    public function testTheTextReadersTakeAnyText(int $seed): void
    {
        $mutator = new Mutator($seed);
        $statements = array_map(static fn(array $entry): string => Kit::string($entry['text']), Kit::entries('names.json', 'brackets'));
        $urls = array_map(static fn(array $entry): string => Kit::string($entry['url']), Kit::entries('urls.json', 'accepted'));
        \assert($statements !== [] && $urls !== []);
        for ($index = 0; $index < self::EXAMPLES; $index++) {
            $statement = $mutator->mutate($mutator->pick($statements));
            foreach (Scanner::brackets($statement) as $bracket) {
                self::assertGreaterThanOrEqual($bracket->at, $bracket->end);
                self::assertLessThanOrEqual(\strlen($statement), $bracket->end);
            }
            $word = Scanner::leadingWord($statement);
            if ($word !== null) {
                self::assertMatchesRegularExpression('/\A[A-Za-z_][A-Za-z0-9_]*\z/', $word);
                self::assertStringContainsString($word, $statement);
            }
            try {
                BracketedName::read($mutator->mutate('[a]]b]'));
            } catch (NameException) {
                // A text that is not one bracketed name is refused by its rule.
            }
            try {
                ConnectionUrl::parse($mutator->mutate($mutator->pick($urls)));
            } catch (UrlException) {
                // A URL the grammar refuses names the rule it breaks.
            }
        }
    }
}
