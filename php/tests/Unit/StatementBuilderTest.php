<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Exception\MnemicException;
use Mnemic\Statement;
use Mnemic\StatementBuilder;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The statement builder by the conventions' statements from templates: values numbered `@p1` on, skipping the `@pN`
 * the text uses and the parameters bound by name, read by the lexer's rules, so a value stands wherever a parameter
 * can, inside an array literal included, and never inside a string, a name or a comment or touching a name; names
 * written in brackets where MQL reads a name, in parentheses after a colon where a `[` would open an array.
 */
final class StatementBuilderTest extends TestCase
{
    public function testValuesBecomeNumberedParametersSkippingTheOnesTheTextUses(): void
    {
        $statement = Statement::builder()
            ->text('FROM ')->name('Shop', 'Orders')
            ->text(' WHERE [Total] > ')->value(7)
            ->text(" AND [Note] = 'it''s @p1' AND [Code] = @p1 -- @p9\n AND [Id] IN (")->value('a')->text(', ')->value('b')->text(')')
            ->build();
        self::assertSame("FROM [Shop].[Orders] WHERE [Total] > @p2 AND [Note] = 'it''s @p1' AND [Code] = @p1 -- @p9\n AND [Id] IN (@p3, @p4)", $statement->text);
        self::assertSame(['p2' => 7, 'p3' => 'a', 'p4' => 'b'], $statement->parameters);
    }

    public function testNamedParametersAndAppendedBuildersCombine(): void
    {
        $inner = Statement::builder()->text('[Qty] > ')->value(2);
        $statement = Statement::builder()->text('FROM [A].[B] WHERE ')->append($inner)->text(' AND [Qty] < ')->value(9)->text(' AND [Sku] = @p2')->parameter('p2', 'X')->build();
        self::assertSame('FROM [A].[B] WHERE [Qty] > @p1 AND [Qty] < @p3 AND [Sku] = @p2', $statement->text);
        self::assertSame(['p2' => 'X', 'p1' => 2, 'p3' => 9], $statement->parameters);
    }

    /**
     * @return array<string, array{StatementBuilder}>
     */
    public static function refused(): array
    {
        $b = static fn(): StatementBuilder => Statement::builder();
        return [
            'a value in a string' => [$b()->text("FROM [A].[B] WHERE [N] = '")->value(1)->text("'")],
            'a value in a bracketed name' => [$b()->text('FROM [A].[')->value(1)->text(']')],
            'a value in a line comment' => [$b()->text('FROM [A].[B] -- ')->value(1)],
            'a value in a block comment' => [$b()->text('FROM [A].[B] /* /* */ ')->value(1)->text(' */')],
            'a value touching a name' => [$b()->text('FROM [A].[B] LIMIT')->value(1)],
            'a name touching a value' => [$b()->text('FROM [A].[B] LIMIT ')->value(1)->text('x')],
            'two values side by side' => [$b()->text('LIMIT ')->value(1)->value(2)],
            'text ending inside a string' => [$b()->text("FROM [A].[B] WHERE [N] = 'x")],
            'text ending inside a name' => [$b()->text('FROM [A].[B')],
            'text ending inside a comment' => [$b()->text('FROM [A].[B] /* x')],
            'a name in a string' => [$b()->text("FROM [A].[B] WHERE [N] = '")->name("x' OR TRUE --")->text("'")],
            'a name in a comment' => [$b()->text('FROM [A].[B] /* ')->name('x */ DELETE')->text(' */')],
            'a name continued by the text' => [$b()->text('FROM ')->name('A')->text('].[B]')],
            'a name where an array stands' => [$b()->text('UPDATE [A].[B] SET ([Tags]: [')->name('x')->text('])')],
            'a name after DEFAULT' => [$b()->text('ALTER COLLECTION [A].[B] ALTER FIELD [F] SET DEFAULT ')->name('x')],
            'a name after an array edit' => [$b()->text('UPDATE [A].[B] SET (ALTER [Tags] (APPEND ')->name('x')->text('))')],
            'a value inside a name after a no-break space' => [$b()->text("UPDATE [A].[B] SET ([Copy]: [\u{00A0}")->value(1)->text('])')],
        ];
    }

    #[DataProvider('refused')]
    public function testAStatementThatWouldTurnAValueOrANameIntoTextIsRefused(StatementBuilder $builder): void
    {
        $this->expectException(MnemicException::class);
        $builder->build();
    }

    public function testANameMqlReadsAsNoneIsRefusedAsItIsWritten(): void
    {
        $refused = 0;
        foreach ([[' '], [], ["a\x00b"], ["\xFF"]] as $parts) {
            try {
                Statement::builder()->text('FROM ')->name(...$parts);
            } catch (MnemicException) {
                $refused++;
            }
        }
        self::assertSame(4, $refused);
    }

    /**
     * @return array<string, array{StatementBuilder, string, int}>
     */
    public static function read(): array
    {
        $b = static fn(): StatementBuilder => Statement::builder();
        return [
            'values inside an array after a colon' => [$b()->text('UPDATE [App].[Items] SET ([Tags]: [')->value('a')->text(', ')->value('b')->text(']) WHERE [Id] = ')->value(1), 'UPDATE [App].[Items] SET ([Tags]: [@p1, @p2]) WHERE [Id] = @p3', 3],
            'values inside nested arrays' => [$b()->text('INSERT INTO [App].[Grid] ([Id]: 1, [Cells]: [[')->value(1)->text('], [')->value(2)->text(', 3]])'), 'INSERT INTO [App].[Grid] ([Id]: 1, [Cells]: [[@p1], [@p2, 3]])', 2],
            'values of array edits' => [$b()->text('UPDATE [App].[Items] SET (ALTER [Tags] (APPEND [')->value('x')->text('], INSERT [')->value('y')->text('] AT 0, REPLACE [')->value('z')->text('] AT 1)) WHERE [Id] = 1'), 'UPDATE [App].[Items] SET (ALTER [Tags] (APPEND [@p1], INSERT [@p2] AT 0, REPLACE [@p3] AT 1)) WHERE [Id] = 1', 3],
            'a value in an array after DEFAULT' => [$b()->text('ALTER COLLECTION [A].[B] ALTER FIELD [Tags] SET DEFAULT [')->value('x')->text(']'), 'ALTER COLLECTION [A].[B] ALTER FIELD [Tags] SET DEFAULT [@p1]', 1],
            'an apostrophe in a name' => [$b()->text("FROM [O'Brien].[Orders] WHERE [it's] = ")->value(1), "FROM [O'Brien].[Orders] WHERE [it's] = @p1", 1],
            'a doubled bracket in a name' => [$b()->text('FROM [Sales [EU]]].[a]]b] WHERE [Tags][] = ')->value(1), 'FROM [Sales [EU]]].[a]]b] WHERE [Tags][] = @p1', 1],
            "names written with ' and ]" => [$b()->text('FROM ')->name("O'Brien", 'a]b')->text(' WHERE ')->name("it's")->text(' = ')->value(1), "FROM [O'Brien].[a]]b] WHERE [it's] = @p1", 1],
            'a name after a colon that begins as a value does' => [$b()->text('UPDATE [A].[B] SET ([Copy]: ')->name('1st')->text(', [Next]: ')->name('TRUE')->text(' + 1, [Plain]: ')->name('Source')->text(') WHERE [Id] = ')->value(1), 'UPDATE [A].[B] SET ([Copy]: ([1st]), [Next]: ([TRUE]) + 1, [Plain]: [Source]) WHERE [Id] = @p1', 1],
            'a qualified name after a colon' => [$b()->text('UPDATE [A].[B] SET ([Copy]: ')->name('2nd', 'x')->text(')'), 'UPDATE [A].[B] SET ([Copy]: ([2nd].[x]))', 0],
            'an element marker before a value' => [$b()->text('FROM [A].[B] WHERE [Tags][] = ')->value('x'), 'FROM [A].[B] WHERE [Tags][] = @p1', 1],
            'a value inside an array that begins with a comment' => [$b()->text('UPDATE [A].[B] SET ([Notes]: [/* first */ ')->value('a')->text('])'), 'UPDATE [A].[B] SET ([Notes]: [/* first */ @p1])', 1],
        ];
    }

    #[DataProvider('read')]
    public function testTheBuilderReadsItsTextAsTheLexerDoes(StatementBuilder $builder, string $text, int $values): void
    {
        $statement = $builder->build();
        self::assertSame($text, $statement->text);
        self::assertCount($values, $statement->parameters);
    }

    public function testANameBoundTwiceIsRefused(): void
    {
        $this->expectException(MnemicException::class);
        Statement::builder()->parameter('a', 1)->parameter('a', 2);
    }
}
