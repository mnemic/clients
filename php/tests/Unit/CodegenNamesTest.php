<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Codegen\Internal\LowerCaseTable;
use Mnemic\Codegen\Internal\Names;
use Mnemic\Codegen\Internal\NameTable;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The code generator's names: PHP identifiers made of a catalog's names, every case the other clients' generators
 * test and PHP's own (class names that collide without regard to case, words PHP refuses as a class's, a constant's
 * or a property's name, and characters PHP takes in an identifier that would hide or turn the text); and names
 * written into string literals, doc comments and the header so that a line reads as PHP reads it.
 */
final class CodegenNamesTest extends TestCase
{
    /**
     * @return array<string, array{string, string, string}>
     */
    public static function classNames(): array
    {
        return [
            'a namespace and a name' => ['Kit', 'Orders', 'KitOrders'],
            'a name at the top level' => ['', 'Big', 'Big'],
            'words apart' => ['Odd Names', 'Line items', 'OddNamesLineItems'],
            'a leading digit' => ['2024', 'Sales', 'X2024Sales'],
            'a digit after a word' => ['Kit', '2nd', 'Kit2nd'],
            'no word at all' => ['', '!', 'Unnamed'],
            'an apostrophe dropped' => ['Shop', "Kid's toys", 'ShopKidsToys'],
            'a bracket of the name' => ['Sales [EU]', 'Orders', 'SalesEUOrders'],
            'a letter other identifiers hold none of' => ['', "a\u{2E2F}b", "A\u{2E2F}b"],
            'a number other identifiers hold none of' => ['', "\u{F33}", "\u{F33}"],
            'a letter whose upper case is no single letter' => ['', "\u{390}", "\u{390}"],
            'a non-ASCII letter upper-cased by Unicode 16.0' => ['', 'äpple', 'Äpple'],
            'a dotless i kept as names keep it' => ['', 'ıx', 'ıx'],
            'combining marks' => ['', "\u{939}\u{93F}\u{902}\u{926}\u{940}", "\u{939}\u{93F}\u{902}\u{926}\u{940}"],
            'a character that turns the text, which separates words' => ['', "a\u{202E}b", 'AB'],
            'a zero-width space, which separates words' => ['', "a\u{200B}b", 'AB'],
            'a no-break space, which separates words' => ['', "a\u{A0}b", 'AB'],
            'a control character, which separates words' => ['', "a\u{85}b", 'AB'],
        ];
    }

    #[DataProvider('classNames')]
    public function testClassNamesJoinTheNamespaceAndTheNameInPascalCase(string $namespace, string $name, string $expected): void
    {
        self::assertSame($expected, Names::className($namespace, $name));
    }

    /**
     * @return array<string, array{string, string}>
     */
    public static function propertyNames(): array
    {
        return [
            'a word' => ['Id', 'id'],
            'two humps' => ['CustomerId', 'customerId'],
            'a word and a digit' => ['I16', 'i16'],
            'a digit at the end' => ['Last4', 'last4'],
            'an acronym' => ['HTTPServer', 'httpServer'],
            'an acronym at the end' => ['CustomerID', 'customerId'],
            'the discriminator' => ['_type', 'type'],
            'words apart' => ['unit price', 'unitPrice'],
            'a leading digit' => ['2nd', 'field2nd'],
            'a keyword, which a property may be' => ['class', 'class'],
            'a type, which a property may be' => ['Int', 'int'],
            'a non-ASCII letter lowered by Unicode 16.0' => ['Ärger', 'ärger'],
            'a non-ASCII hump' => ['ÄrgerÖl', 'ärgerÖl'],
            'a letter without a case' => ['Größe', 'größe'],
            'no word at all' => ['!', 'field'],
            'a superscript digit, which PHP holds as it is' => ['Area m²', 'areaM²'],
            'a letter other identifiers hold none of' => ["a\u{2E2F}b", "a\u{2E2F}b"],
            'a character that turns the text' => ["Note\u{202E}d", 'noteD'],
            'an apostrophe' => ["O'Brien", 'oBrien'],
        ];
    }

    #[DataProvider('propertyNames')]
    public function testPropertyNamesAreCamelCase(string $name, string $expected): void
    {
        self::assertSame($expected, Names::propertyName($name));
    }

    /**
     * @return array<string, array{string, string}>
     */
    public static function caseNames(): array
    {
        return [
            'a label' => ['Pending', 'Pending'],
            'an apostrophe dropped' => ["It's refunded", 'ItsRefunded'],
            'a hump' => ['inProgress', 'InProgress'],
            'a leading digit' => ['2xl', 'X2xl'],
            'no word at all' => ['_', 'Member'],
            'a letter whose upper case is no single letter' => ["\u{390}", "\u{390}"],
        ];
    }

    #[DataProvider('caseNames')]
    public function testEnumCasesArePascalCase(string $label, string $expected): void
    {
        self::assertSame($expected, Names::caseName($label));
    }

    /**
     * @return array<string, array{string, string}>
     */
    public static function constantNames(): array
    {
        return [
            'a word' => ['id', 'ID'],
            'humps' => ['customerId', 'CUSTOMER_ID'],
            'a digit after a word' => ['field2nd', 'FIELD2ND'],
            'a non-ASCII letter upper-cased by Unicode 16.0' => ['ärger', 'ÄRGER'],
            'a letter without a simple upper case' => ['größe', 'GRÖßE'],
        ];
    }

    #[DataProvider('constantNames')]
    public function testConstantsAreUpperSnakeCaseOfTheProperty(string $property, string $expected): void
    {
        self::assertSame($expected, Names::constantName($property));
    }

    public function testTakenNamesGetTheLowestFreeNumber(): void
    {
        $exact = NameTable::exact(['Reserved']);
        self::assertSame(['Name', 'Name2', 'Reserved2', 'Name3', 'name'], [$exact->take('Name'), $exact->take('Name'), $exact->take('Reserved'), $exact->take('Name'), $exact->take('name')]);
    }

    public function testClassNamesCollideWithoutRegardToCase(): void
    {
        // PHP compares class names without regard to ASCII case, and a case-insensitive file system file names
        // without regard to any case, so `KitAB` and `Kitab` are one class and one file.
        $classes = NameTable::classes();
        self::assertSame(['KitAb', 'KitAB2', 'Kitab3', 'Äb', 'äB2'], [$classes->take('KitAb'), $classes->take('KitAB'), $classes->take('Kitab'), $classes->take('Äb'), $classes->take('äB')]);
    }

    /**
     * @return array<string, array{string}>
     */
    public static function reservedClassNames(): array
    {
        return [
            'a keyword' => ['List'],
            'a keyword of another case' => ['FUNCTION'],
            'a type' => ['String'],
            'a soft-reserved type' => ['Resource'],
            'a magic constant' => ['__CLASS__'],
            'a name the generated files import' => ['Decimal'],
            'the class of every collection' => ['Collections'],
            'the field attribute' => ['Field'],
        ];
    }

    #[DataProvider('reservedClassNames')]
    public function testAClassIsNeverNamedAsPhpRefusesOrAsTheGeneratedCodeUses(string $name): void
    {
        self::assertSame($name . '2', NameTable::classes()->take($name));
    }

    public function testAConstantOrCaseIsNeverNamedAsPhpRefuses(): void
    {
        // PHP refuses a class constant or an enum case named `class` or `__halt_compiler` in any case, and PHP 8.6
        // deprecates one named `namespace`.
        $constants = NameTable::constants();
        self::assertSame(['CLASS2', 'Class2', 'NAMESPACE2', '__HALT_COMPILER2', 'LIST'], [$constants->take('CLASS'), $constants->take('Class'), $constants->take('NAMESPACE'), $constants->take('__HALT_COMPILER'), $constants->take('LIST')]);
    }

    public function testAPropertyIsNeverNamedAsPhpRefuses(): void
    {
        $properties = NameTable::properties();
        self::assertSame(['this2', 'GLOBALS2', 'class', 'list'], [$properties->take('this'), $properties->take('GLOBALS'), $properties->take('class'), $properties->take('list')]);
    }

    /**
     * @return array<string, array{string, string}>
     */
    public static function literals(): array
    {
        return [
            'plain text' => ['plain', "'plain'"],
            'a quote and a backslash' => ['It\'s a "quote" and a \\', "'It\\'s a \"quote\" and a \\\\'"],
            'a letter beyond ASCII' => ['Malmö 日本', "'Malmö 日本'"],
            'a dollar sign, in single quotes' => ['$price', "'\$price'"],
            'line breaks' => ["line\nbreak\r\u{2028}\u{85}", '"line\nbreak\r\u{2028}\u{85}"'],
            'characters that turn the text' => ["a\u{202E}b\u{2066}c\u{200F}d\u{61C}", '"a\u{202e}b\u{2066}c\u{200f}d\u{61c}"'],
            'a dollar sign beside a control character' => ["\$x\t{\$y}\\", '"\$x\t{\$y}\\\\"'],
            'NUL' => ["a\0b", '"a\u{0}b"'],
        ];
    }

    #[DataProvider('literals')]
    public function testStringLiteralsHoldTheTextOnOneLineAsPhpReadsIt(string $text, string $literal): void
    {
        self::assertSame($literal, Names::literal($text));
        $file = tempnam(sys_get_temp_dir(), 'mnemic-literal-');
        self::assertIsString($file);
        try {
            file_put_contents($file, "<?php\n\nreturn " . $literal . ";\n");
            self::assertSame($text, require $file);
        } finally {
            unlink($file);
        }
    }

    /**
     * @return array<string, array{string, string}>
     */
    public static function docs(): array
    {
        return [
            'a catalog name' => ['[Shop].[Products]', '`[Shop].[Products]`'],
            'a backtick inside' => ['a`b', '``a`b``'],
            'a backtick at the start' => ['`a', '`` `a ``'],
            'spaces on both sides' => [' a ', '`  a  `'],
            'the end of a comment' => ['a*/b', '`"a*\u{2f}b"`'],
            'a line break' => ["x\ny", '`"x\ny"`'],
            'a character that turns the text' => ["x\u{202E}y", '`"x\u{202e}y"`'],
            'a tag at the start' => ['@param', '`@param`'],
        ];
    }

    #[DataProvider('docs')]
    public function testNamesInDocCommentsStandInCodeSpansOnOneLine(string $text, string $doc): void
    {
        self::assertSame($doc, Names::doc($text));
    }

    /**
     * @return array<string, array{string, string}>
     */
    public static function headers(): array
    {
        return [
            'a plain name' => ['shop', "'shop'"],
            'an apostrophe and a backslash' => ["O'Brien\\x", "'O\\'Brien\\\\x'"],
            'the end of PHP code' => ['a?>b', "'a?\\u{3e}b'"],
            'a line break' => ["a\nb\u{2028}", "'a\\nb\\u{2028}'"],
        ];
    }

    #[DataProvider('headers')]
    public function testTheHeaderQuotesTheDatabaseOnOneLineThatEndsNoCode(string $database, string $quoted): void
    {
        self::assertSame($quoted, Names::quoted($database));
    }

    public function testTheLowerCaseTableIsTheRepositorysSharedTable(): void
    {
        $lines = file(\dirname(__DIR__, 3) . '/unicode/value-fold-16.0.0.txt', \FILE_IGNORE_NEW_LINES);
        self::assertIsArray($lines);
        $expected = [];
        foreach ($lines as $line) {
            if ($line === '' || $line[0] === '#') {
                continue;
            }
            [$from, $to] = explode(';', $line);
            $expected[Kit::chr((int) hexdec($from))] = Kit::chr((int) hexdec($to));
        }
        self::assertCount(1459, $expected);
        self::assertSame($expected, LowerCaseTable::LOWER);
    }
}
