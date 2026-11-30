<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Integration;

use Mnemic\Codegen\Catalog;
use Mnemic\Codegen\Generator;
use Mnemic\Codegen\Options;
use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Decimal;
use Mnemic\Exception\ShapeException;
use Mnemic\Model\Collection;
use Mnemic\PinnedReference;
use Mnemic\Tests\Golden\Big;
use Mnemic\Tests\Golden\BillingInvoices;
use Mnemic\Tests\Golden\BillingInvoicesGrid;
use Mnemic\Tests\Golden\BillingInvoicesPartsBattery;
use Mnemic\Tests\Golden\BillingInvoicesPartWind;
use Mnemic\Tests\Golden\BillingKind;
use Mnemic\Tests\Golden\BillingMoney;
use Mnemic\Tests\Golden\BillingPayments;
use Mnemic\Tests\Golden\BillingPaymentsCard;
use Mnemic\Tests\Golden\BillingPaymentsInvoice;
use Mnemic\Tests\Golden\BillingPriced;
use Mnemic\Tests\Golden\BillingStatus;
use Mnemic\Tests\Golden\Collections;
use Mnemic\Tests\Golden\KitKeywords;
use Mnemic\Tests\Golden\KitOrders;
use Mnemic\Tests\Golden\KitVehicles;
use Mnemic\Tests\Golden\KitVehiclesBike;
use Mnemic\Tests\Golden\OddNamesLineItems;
use Mnemic\Tests\Golden\String2;
use Mnemic\Tests\Support\Codegen;
use Mnemic\TlsOptions;

/**
 * The code generator against a live server: the golden catalog read over MQL is the recorded one and generates the
 * golden tree, whose classes decode every collection's rows; names holding brackets and apostrophes generate a tree
 * that reads them; and the command, run as its own process, writes and checks trees of one database and of several,
 * trusts a TLS server by its fingerprint, from `--fingerprint`, `MNEMIC_TLS_FINGERPRINT` or the URL, and its
 * certificate from a `--ca-file`.
 */
final class CodegenTest extends IntegrationTestCase
{
    private ?string $folder = null;

    protected function tearDown(): void
    {
        if ($this->folder !== null) {
            self::remove($this->folder);
            $this->folder = null;
        }
        parent::tearDown();
    }

    private static function remove(string $path): void
    {
        if (is_dir($path)) {
            $entries = scandir($path);
            foreach ($entries === false ? [] : $entries as $entry) {
                if ($entry !== '.' && $entry !== '..') {
                    self::remove($path . '/' . $entry);
                }
            }
            rmdir($path);
        } elseif (file_exists($path)) {
            unlink($path);
        }
    }

    private function folder(): string
    {
        $this->folder ??= sys_get_temp_dir() . '/mnemic-codegen-' . bin2hex(random_bytes(6));
        return $this->folder;
    }

    /** A fresh database holding the golden catalog and rows of each collection, and a connection to it. */
    private function golden(): Connection
    {
        return $this->prepared('php_codegen', [...Codegen::goldenSetup(), ...Codegen::goldenRows()]);
    }

    /** A URL's text, as the environment names the server, bound to a database. */
    private static function urlText(string $variable, string $database): string
    {
        return rtrim(self::environment($variable), '/') . '/' . rawurlencode($database);
    }

    /**
     * The command run as its own process, with `MNEMIC_URL` and `MNEMIC_TLS_FINGERPRINT` unset but for `$variables`.
     * PHP's `proc_open` leaves out a variable whose value is empty, so a variable set but empty is tested in process,
     * through the environment `Command::main` is given.
     *
     * @param list<string>          $arguments
     * @param array<string, string> $variables
     *
     * @return array{int, string, string}
     */
    private static function command(array $arguments, array $variables = []): array
    {
        $environment = [];
        foreach (getenv() as $name => $value) {
            if (!\in_array(strtoupper($name), ['MNEMIC_URL', 'MNEMIC_TLS_FINGERPRINT'], true)) {
                $environment[$name] = $value;
            }
        }
        $process = proc_open([\PHP_BINARY, \dirname(__DIR__, 2) . '/bin/mnemic-codegen', ...$arguments], [1 => ['pipe', 'w'], 2 => ['pipe', 'w']], $pipes, null, $variables + $environment);
        self::assertIsResource($process);
        $stdout = (string) stream_get_contents($pipes[1]);
        $stderr = (string) stream_get_contents($pipes[2]);
        fclose($pipes[1]);
        fclose($pipes[2]);
        return [proc_close($process), $stdout, $stderr];
    }

    public function testTheLiveCatalogIsTheRecordedOneAndGeneratesTheGoldenTree(): void
    {
        $connection = $this->golden();
        $catalog = Catalog::read($connection);
        if (Codegen::updating()) {
            Codegen::write(Codegen::goldenFolder(), Generator::generate(Codegen::normalized($catalog), new Options(Codegen::GOLDEN_NAMESPACE)));
        }
        self::assertSame(Codegen::fixture()->toArray(), Codegen::normalized($catalog)->toArray());
        $files = Generator::generate($catalog, new Options(Codegen::GOLDEN_NAMESPACE));
        $golden = Codegen::tree(Codegen::goldenFolder());
        self::assertSame(array_keys($golden), array_keys($files));
        $header = \sprintf("// Generated by mnemic-codegen from Mnemic %s: database '%s', schema level %d.", $connection->serverVersion(), $connection->database(), $catalog->schemaLevel);
        foreach ($files as $name => $text) {
            $lines = explode("\n", $text);
            self::assertSame($header, $lines[2], $name);
            self::assertSame(\array_slice(explode("\n", $golden[$name]), 3), \array_slice($lines, 3), $name);
        }
    }

    public function testTheGoldenModelsDecodeEveryCollectionsRows(): void
    {
        $connection = $this->golden();
        $decoded = [];
        foreach (Collections::ALL as $class) {
            $collection = Collection::of($class);
            $decoded[$collection->name] = iterator_to_array($connection->query($collection->from('ORDER BY [' . $collection->primaryKey . ']'))->as($class), false);
        }
        self::assertSame([
            '[Billing].[Invoices]' => 2,
            '[Billing].[Payments]' => 2,
            '[Kit].[Catalog]' => 1,
            '[Kit].[Customers]' => 1,
            '[Kit].[Fleet]' => 2,
            '[Kit].[Grids]' => 1,
            '[Kit].[Keywords]' => 1,
            '[Kit].[Nested]' => 2,
            '[Kit].[Orders]' => 2,
            '[Kit].[Scalars]' => 5,
            '[Kit].[Vehicles]' => 2,
            '[Odd Names].[Line items]' => 1,
        ], array_map(\count(...), $decoded));
        [$full, $bare] = $decoded['[Billing].[Invoices]'];
        self::assertInstanceOf(BillingInvoices::class, $full);
        self::assertSame([BillingStatus::Paid, [BillingStatus::Pending, BillingStatus::ItsRefunded], Big::Huge], [$full->status, $full->statuses, $full->big]);
        self::assertEquals(new BillingMoney(Decimal::parse('12.50'), 'SEK'), $full->total);
        self::assertEquals([new BillingPriced(Decimal::parse('2'), 'SEK', 'A-1', BillingKind::Card)], $full->lines);
        self::assertEquals([[new BillingInvoicesGrid(1)], []], $full->grid);
        self::assertEquals(new BillingInvoicesPartWind(5, 'wind', 3), $full->part);
        self::assertEquals([new BillingInvoicesPartsBattery(1, 'battery', 100)], $full->parts);
        self::assertEquals([2 * 9_007_199_254_740_993, 'none', [new PinnedReference(7, 1)], 7], [$full->doubled, $full->note, $full->pins, $full->customer]);
        self::assertSame([1.0, 2.0, 3.0, 4.0], $full->embedding?->components);
        self::assertSame(['2024-02-29', '12:34:56.7890123', false], [(string) $full->day, (string) $full->at, $full->flag]);
        self::assertInstanceOf(BillingInvoices::class, $bare);
        self::assertSame([null, null, null, null], [$bare->statuses, $bare->part, $bare->parts, $bare->embedding]);
        [$card, $invoice] = $decoded['[Billing].[Payments]'];
        self::assertInstanceOf(BillingPaymentsCard::class, $card);
        self::assertSame(['card', '4242'], [$card->type, $card->last4]);
        self::assertInstanceOf(BillingPaymentsInvoice::class, $invoice);
        self::assertSame([30, BillingKind::Invoice], [$invoice->dueDays, $invoice->kind]);
        [$odd] = $decoded['[Odd Names].[Line items]'];
        self::assertInstanceOf(OddNamesLineItems::class, $odd);
        self::assertSame(['1.5', 'b'], [(string) $odd->unitPrice, $odd->field2nd]);
        [$keywords] = $decoded['[Kit].[Keywords]'];
        self::assertInstanceOf(KitKeywords::class, $keywords);
        self::assertEquals(['x', 5, new String2(7)], [$keywords->s, $keywords->i, $keywords->named]);
        [$pinned, $unpinned] = $decoded['[Kit].[Orders]'];
        self::assertInstanceOf(KitOrders::class, $pinned);
        self::assertInstanceOf(KitOrders::class, $unpinned);
        self::assertEquals([[new PinnedReference(7, 1), new PinnedReference(7, 1)], [[1], []]], [$pinned->pins, $pinned->groups]);
        self::assertEquals([null, [], [[1]]], [$unpinned->pin, $unpinned->pins, $unpinned->groups]);
        $bikes = iterator_to_array($connection->query(Collection::of(KitVehicles::class)->from('WHERE SUBTYPE IS [Bike]'))->as(KitVehicles::class), false);
        self::assertSame([KitVehiclesBike::class], array_map(static fn(object $bike): string => $bike::class, $bikes));
        $payments = iterator_to_array($connection->query(Collection::of(BillingPayments::class)->from('ORDER BY [Id]'))->as(BillingPayments::class), false);
        self::assertCount(2, $payments);
    }

    public function testASelectWithoutMetaIsAnotherShape(): void
    {
        $connection = $this->golden();
        try {
            iterator_to_array($connection->query(Collection::of(KitOrders::class)->from('SELECT [Id], [Total]'))->as(KitOrders::class));
            self::fail('A projection decoded as its collection\'s row.');
        } catch (ShapeException $refused) {
            self::assertSame('KitOrders.CustomerId is missing.', $refused->getMessage());
        }
        self::assertCount(2, $connection->query('FROM [Kit].[Orders]')->toList(), 'the connection runs on after a refused row');
    }

    public function testNamesHoldingBracketsAndApostrophesGenerateATreeThatReadsThem(): void
    {
        $name = '[Sales [EU]]].[a]]b]';
        $connection = $this->prepared('php_codegen_names', [
            'BEGIN MIGRATION 0',
            "CREATE ENUM [Sales [EU]]].[Status]]] (INT32) VALUES (1 = 'It''s [new]]')",
            "CREATE COLLECTION {$name} WITH SCHEMA ([Id] INT32 PRIMARY KEY, [O'Brien] STRING, [1st] [Sales [EU]]].[Status]]]) WITH SUBTYPE [x.y] ([Extra] INT32 NOT NULL)",
            'COMMIT MIGRATION',
            "INSERT INTO {$name} SUBTYPE [x.y] ([Id]: 1, [O'Brien]: 'Ada', [1st]: 1, [Extra]: 2)",
        ]);
        $namespace = 'Mnemic\Tests\Names' . bin2hex(random_bytes(4));
        $files = Generator::generate(Catalog::read($connection), new Options($namespace));
        Codegen::write($this->folder(), $files);
        $load = function (string $class) use ($namespace): void {
            if (str_starts_with($class, $namespace . '\\')) {
                require $this->folder() . '/' . substr($class, \strlen($namespace) + 1) . '.php';
            }
        };
        spl_autoload_register($load);
        try {
            $model = $namespace . '\SalesEUAB';
            $fields = $namespace . '\SalesEUABFields';
            self::assertTrue(interface_exists($model));
            $collection = Collection::of($model);
            self::assertSame($name, $collection->name);
            [$brien, $first] = [\constant($fields . '::O_BRIEN'), \constant($fields . '::FIELD1ST')];
            self::assertSame(["[O'Brien]", '[1st]'], [$brien, $first]);
            self::assertIsString($brien);
            self::assertIsString($first);
            $rows = $connection->query($collection->from('WHERE ' . $brien . ' = @name AND ' . $first . ' = 1'), ['name' => 'Ada']);
            [$row] = iterator_to_array($rows->as($model), false);
            $values = get_object_vars($row);
            self::assertSame(['x.y', 1, 'Ada', 2], [$values['type'] ?? null, $values['id'] ?? null, $values['oBrien'] ?? null, $values['extra'] ?? null]);
            $member = $values['field1st'] ?? null;
            self::assertInstanceOf(\BackedEnum::class, $member);
            self::assertSame(1, $member->value);
        } finally {
            spl_autoload_unregister($load);
        }
    }

    public function testTheCommandWritesATreeAndChecksIt(): void
    {
        $connection = $this->golden();
        $url = self::urlText('MNEMIC_TEST_URL', $connection->database());
        $out = $this->folder() . '/Billing';
        $arguments = ['--url', $url, '--out', $out, '--php-namespace', 'App\Billing', '--namespace', 'Billing'];
        self::assertSame([0, 'Wrote ' . $out . ".\n", ''], self::command($arguments));
        $text = (string) file_get_contents($out . '/BillingInvoices.php');
        self::assertStringContainsString('final readonly class BillingInvoices', $text);
        self::assertFileDoesNotExist($out . '/KitOrders.php');
        self::assertSame([0, '', ''], self::command([...$arguments, '--check']));
        file_put_contents($out . '/BillingInvoices.php', $text . "// edited\n");
        [$code, , $stderr] = self::command([...$arguments, '--check']);
        self::assertSame([1, true], [$code, str_contains($stderr, 'is stale')]);
        self::assertSame(1, self::command(['--url', $url, '--out', $this->folder() . '/Missing', '--php-namespace', 'App', '--check'])[0]);
        [$code, , $stderr] = self::command(['--out', $out, '--php-namespace', 'App\Billing', '--collection', '[Kit].[Nope]'], ['MNEMIC_URL' => $url]);
        self::assertSame([1, "mnemic-codegen: The catalog has no collection [Kit].[Nope].\n"], [$code, $stderr]);
        [$code, , $stderr] = self::command(['--out', $out, '--php-namespace', 'App\Billing'], ['MNEMIC_URL' => 'db.example.com']);
        self::assertSame([2, true], [$code, str_starts_with($stderr, 'mnemic-codegen: MNEMIC_URL: ')]);
    }

    public function testTheCommandGeneratesSeveralDatabases(): void
    {
        $golden = $this->golden()->database();
        $kit = $this->prepared('php_codegen_kit', Codegen::kitSetup())->database();
        $out = $this->folder() . '/{database}';
        $server = self::urlText('MNEMIC_TEST_URL', '');
        [$code, , $stderr] = self::command(['--out', $out, '--php-namespace', 'App\{database}', '--database', $golden, '--database', $kit, '--namespace', 'Kit'], ['MNEMIC_URL' => $server]);
        self::assertSame([0, ''], [$code, $stderr]);
        self::assertStringContainsString('namespace App\\' . $golden . ';', (string) file_get_contents($this->folder() . '/' . $golden . '/KitScalars.php'));
        self::assertFileExists($this->folder() . '/' . $kit . '/KitScalars.php');
        self::assertFileDoesNotExist($this->folder() . '/' . $kit . '/BillingInvoices.php');
    }

    public function testTheCommandTrustsATlsServerByItsFingerprintAndItsCertificateFromACaFile(): void
    {
        $database = self::unique('php_codegen_tls');
        $tls = new TlsOptions(fingerprint: self::fingerprint());
        $server = Connection::connect(self::tlsUrl(), new ConnectionOptions(tls: $tls));
        $server->execute('CREATE DATABASE [' . $database . ']');
        try {
            $connection = Connection::connect(self::tlsUrl($database), new ConnectionOptions(tls: $tls));
            foreach (['BEGIN MIGRATION 0', 'CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)', 'COMMIT MIGRATION'] as $statement) {
                $connection->execute($statement);
            }
            $connection->close();
            $url = self::urlText('MNEMIC_TEST_TLS_URL', $database);
            $out = $this->folder() . '/Shop';
            $arguments = ['--url', $url, '--out', $out, '--php-namespace', 'App\Shop'];
            [$code, , $stderr] = self::command($arguments);
            self::assertSame(1, $code, 'a self-signed certificate no authority vouches for is refused: ' . $stderr);
            self::assertSame([0, 'Wrote ' . $out . ".\n", ''], self::command([...$arguments, '--fingerprint', self::fingerprint()]));
            self::assertStringContainsString("#[Collection('[Shop].[Products]', primaryKey: 'Sku', temporal: false)]", (string) file_get_contents($out . '/ShopProducts.php'));
            self::assertSame([0, '', ''], self::command([...$arguments, '--check'], ['MNEMIC_TLS_FINGERPRINT' => self::fingerprint()]));
            self::assertSame([0, '', ''], self::command(['--url', $url . '?fingerprint=' . strtolower(self::fingerprint()), '--out', $out, '--php-namespace', 'App\Shop', '--check']));
            [$code, , $stderr] = self::command([...$arguments, '--check'], ['MNEMIC_TLS_FINGERPRINT' => 'abc']);
            self::assertSame([2, true], [$code, str_starts_with($stderr, 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: ')]);
            // The server's own certificate, trusted as the authority that issued it, verifies its chain and address.
            $authority = $this->folder() . '/authority.pem';
            self::assertTrue(openssl_x509_export(self::tlsCertificate(), $pem));
            file_put_contents($authority, $pem);
            self::assertSame([0, '', ''], self::command([...$arguments, '--check', '--ca-file', $authority]));
        } finally {
            $server->execute('DROP DATABASE [' . $database . ']');
            $server->close();
        }
    }
}
