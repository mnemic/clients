<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\KitSessions;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Every scenario of the kit's `sessions.json` without a raw step, client and server kinds alike, replayed offline
 * through the protocol core: the frames it writes and the outcomes it reaches.
 */
final class SessionsKitTest extends TestCase
{
    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function scenarios(): array
    {
        return KitSessions::replayed();
    }

    public function testTheKitHasScenariosOfBothKinds(): void
    {
        $kinds = array_unique(array_map(static fn(array $case): string => Kit::string($case[0]['kind']), array_values(self::scenarios())));
        sort($kinds);
        self::assertSame(['client', 'server'], $kinds);
    }

    /**
     * @param array<string, mixed> $scenario
     */
    #[DataProvider('scenarios')]
    public function testTheScenarioReplaysThroughTheCore(array $scenario): void
    {
        KitSessions::replay($scenario);
    }
}
