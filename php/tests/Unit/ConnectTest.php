<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ErrorClass;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\SessionEndedException;
use Mnemic\Exception\ValueException;
use Mnemic\Protocol\ConnectionState;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\Event\ConnectRepeated;
use Mnemic\Protocol\Feature;
use Mnemic\Protocol\RequestOptions;
use Mnemic\SessionParameter;
use Mnemic\Tests\Support\Harness;
use Mnemic\Uuid;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The Connect the core sends: the features it asks for, the session parameters it gives and what goes in its place where
 * a server predates them; the answers it gets only when it asked for them; and the transaction a statement names.
 */
final class ConnectTest extends TestCase
{
    public function testGoesAgainWithoutTheFeaturesAnOldServerRefusesAsMalformed(): void
    {
        $harness = self::refused(Feature::READ, [], 'MALFORMED_REQUEST');
        self::assertEquals([new ConnectRepeated(1, 2)], $harness->events);
        self::assertSame('1a00000060020000000100040073686f700300617070060073336372657' . '4', bin2hex($harness->written()));
        $harness->server(Harness::connectOk(2));
        self::assertTrue($harness->core->isAuthenticated());
        self::assertSame(0, $harness->core->features());
    }

    public function testGoesAgainWithoutOptionalParametersWhereTheirOpcodeIsUnknownAskingForTheSameFeatures(): void
    {
        $harness = self::refused(Feature::READ, [self::optional()], 'UNKNOWN_OPCODE');
        $written = $harness->written();
        self::assertSame([[0x60, 2]], Harness::frames($written));
        self::assertStringEndsWith('0f000000', bin2hex($written));
        $harness->server(Harness::connectOk(2));
        self::assertSame(Feature::READ, $harness->core->features());
    }

    public function testTheRepeatedConnectGoesAheadOfWhatWaits(): void
    {
        $harness = new Harness();
        $harness->connect(features: Feature::READ);
        $harness->written();
        for ($index = 0; $index < 64; $index++) {
            $harness->execute();
        }
        $harness->written();
        $harness->server(Harness::error(1, 'MALFORMED_REQUEST'));
        self::assertSame([[0x60, 66]], Harness::frames($harness->written()));
    }

    /**
     * @return array<string, array{int, list<SessionParameter>, string}>
     */
    public static function refusals(): array
    {
        return [
            'a required parameter' => [Feature::READ, [self::optional(), new SessionParameter('kit.q', 'y')], 'UNKNOWN_OPCODE'],
            'malformed parameters' => [Feature::READ, [self::optional()], 'MALFORMED_REQUEST'],
            'any other code' => [Feature::READ, [], 'AUTHENTICATION_FAILED'],
            'nothing asked for' => [0, [], 'MALFORMED_REQUEST'],
        ];
    }

    /**
     * @param list<SessionParameter> $parameters
     */
    #[DataProvider('refusals')]
    public function testStandsRefusedOtherwise(int $features, array $parameters, string $code): void
    {
        $harness = self::refused($features, $parameters, $code);
        self::assertSame('', $harness->written());
        self::assertInstanceOf(ErrorFrame::class, $harness->events[0]);
        self::assertCount(1, $harness->events);
    }

    public function testStandsRefusedOnceItWentWithoutWhatWasRefused(): void
    {
        $harness = self::refused(Feature::READ, [], 'MALFORMED_REQUEST');
        $harness->written();
        $harness->server(Harness::error(2, 'MALFORMED_REQUEST'));
        self::assertSame('', $harness->written());
        self::assertSame(2, $harness->ofType(ErrorFrame::class)[0]->requestId);
    }

    public function testSessionParametersGoInTheOrderOfTheirNamesWithoutRegardToCaseAnUnderscoreBehindTheLetters(): void
    {
        $parameters = array_map(static fn(string $name): SessionParameter => new SessionParameter($name, ''), ['b_a', 'Bz', 'b.a', 'b1', 'a']);
        self::assertSame(['a', 'b.a', 'b1', 'Bz', 'b_a'], array_column(SessionParameter::ordered($parameters), 'name'));
    }

    /**
     * @return array<string, array{\Closure(): list<SessionParameter>}>
     */
    public static function refusedParameters(): array
    {
        return [
            'an empty name' => [static fn(): array => [new SessionParameter('', 'hidden')]],
            'a name of 128 bytes' => [static fn(): array => [new SessionParameter(str_repeat('n', 128), 'hidden')]],
            'a hyphen in a name' => [static fn(): array => [new SessionParameter('a-b', 'hidden')]],
            'a name before a line end' => [static fn(): array => [new SessionParameter("a\n", 'hidden')]],
            'a value over 4,096 bytes' => [static fn(): array => [new SessionParameter('a', str_repeat('hidden', 700))]],
            'a value that is not UTF-8' => [static fn(): array => [new SessionParameter('a', "hidden\xFF")]],
            'a name twice' => [static fn(): array => [self::optional(), new SessionParameter('KIT.P', 'hidden')]],
            '65 parameters' => [static fn(): array => array_map(static fn(int $index): SessionParameter => new SessionParameter('p' . $index, 'hidden'), range(1, 65))],
            'more than a frame holds' => [static fn(): array => array_map(static fn(int $index): SessionParameter => new SessionParameter('p' . $index, str_repeat('hidden', 600)), range(1, 5))],
        ];
    }

    /**
     * @param \Closure(): list<SessionParameter> $parameters
     */
    #[DataProvider('refusedParameters')]
    public function testRefusesParametersNoServerTakesBeforeAFrameExistsAndQuotesNoValue(\Closure $parameters): void
    {
        $harness = new Harness();
        try {
            $harness->core->connect('shop', 'app', 's3cret', Feature::READ, $parameters());
            self::fail('The parameters were taken.');
        } catch (ValueException $error) {
            self::assertStringNotContainsString('hidden', $error->getMessage());
        }
        self::assertSame('', $harness->written());
        self::assertSame(0, $harness->core->pendingRequests());
    }

    /**
     * @return array<string, array{string, Feature}>
     */
    public static function unasked(): array
    {
        return [
            'a SessionEnded' => [Harness::sessionEnded(), Feature::SessionEnded],
            'a StatementAnnotations for a request never sent' => [Harness::statementAnnotations(99), Feature::StatementAnnotations],
        ];
    }

    #[DataProvider('unasked')]
    public function testFaultsOnAnAnswerTheSessionDidNotAskFor(string $frame, Feature $feature): void
    {
        $harness = new Harness();
        $harness->connected(features: Feature::READ & ~$feature->value);
        $harness->server($frame);
        self::assertTrue($harness->faulted());
        $closed = $harness->ofType(ConnectionClosed::class)[0];
        self::assertInstanceOf(ProtocolException::class, $closed->error);
        self::assertStringContainsString('did not ask', $closed->error->getMessage());
    }

    public function testTheEndOfASessionFailsEveryRequestAndEveryLaterOneWithItsReason(): void
    {
        $harness = new Harness();
        $harness->connected();
        $pending = $harness->execute();
        $harness->server(Harness::sessionEnded('MAINTENANCE'));
        $failure = $harness->failures()[$pending]->error;
        self::assertInstanceOf(SessionEndedException::class, $failure);
        self::assertSame(['MAINTENANCE', ErrorClass::Transient, 'SESSION_ENDED'], [$failure->reason, $failure->errorClass, $failure->errorCode]);
        self::assertSame(ConnectionState::Terminated, $harness->core->state());
        $this->expectException(SessionEndedException::class);
        $harness->execute();
    }

    public function testAnErrorSaysWhatItLeftInDoubtOnlyToARequestThatAsked(): void
    {
        $harness = new Harness();
        $harness->connected();
        $transaction = str_repeat("\x11", 16);
        $asked = $harness->execute('INSERT', options: new RequestOptions(reportCommitOutcome: true));
        $harness->server(Harness::error($asked, 'WAL_FLUSH_FAILED', ErrorClass::Transient, outcome: "\x01" . $transaction));
        $error = $harness->ofType(ErrorFrame::class)[0];
        self::assertSame([1, $transaction], [$error->outcome, $error->txId?->bytes]);

        $asked = $harness->execute('INSERT', options: new RequestOptions(reportCommitOutcome: true));
        $harness->server(Harness::error($asked, 'MALFORMED_REQUEST'));
        $error = $harness->ofType(ErrorFrame::class)[1];
        self::assertNull($error->outcome);

        $harness->execute('INSERT');
        $harness->server(Harness::error($asked + 1, 'WAL_FLUSH_FAILED', ErrorClass::Transient, outcome: "\x00"));
        self::assertTrue($harness->faulted());
    }

    public function testAStatementNamesNoAllZeroTransaction(): void
    {
        $this->expectException(ValueException::class);
        new RequestOptions(transactionId: Uuid::nil());
    }

    private static function optional(): SessionParameter
    {
        return new SessionParameter('kit.p', 'x', true);
    }

    /**
     * Send a Connect and answer it with a refusal; the Connect that goes in its place, if any, is the second request.
     *
     * @param list<SessionParameter> $parameters
     */
    private static function refused(int $features, array $parameters, string $code): Harness
    {
        $harness = new Harness();
        self::assertSame(1, $harness->core->connect('shop', 'app', 's3cret', $features, $parameters));
        $harness->written();
        $harness->server(Harness::error(1, $code));
        return $harness;
    }
}
