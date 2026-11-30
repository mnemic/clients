<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Codegen\Catalog;
use Mnemic\Codegen\Command;
use Mnemic\ConnectionUrl;
use Mnemic\Exception\CertificateException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Tests\Support\Codegen;
use Mnemic\TlsOptions;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The command line, offline: every usage error the conventions and the other generators refuse exits with 2 before
 * anything connects, naming the option or the variable its value came from; an option is used as given and its
 * variable read only when it is absent; a tree is written, checked and found stale or missing; the PHP namespace comes
 * from `--php-namespace` or composer.json's PSR-4 autoloading; and `--ca-file` is tried when the platform's authorities
 * refused the server's certificate.
 */
final class CodegenCommandTest extends TestCase
{
    private const string PLAIN = 'tcp://sa:secret@127.0.0.1:1/shop';
    private const string SECURE = 'tcps://sa:secret@127.0.0.1:1/shop';
    private const string EMPTY_URL = "mnemic-codegen: MNEMIC_URL is set but empty, which is no URL: set it to a URL, or give --url.\n";
    private const string EMPTY_FINGERPRINT = 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT is set but empty, which is no fingerprint';

    /** A project folder whose composer.json maps `App\` to `src/`. */
    private static function project(): string
    {
        return sys_get_temp_dir() . '/mnemic-codegen-command-' . getmypid();
    }

    private static function out(): string
    {
        return self::project() . '/src/Models';
    }

    public static function setUpBeforeClass(): void
    {
        $project = self::project();
        if (!is_dir($project . '/src')) {
            mkdir($project . '/src', 0o777, true);
        }
        file_put_contents($project . '/composer.json', json_encode(['autoload' => ['psr-4' => ['App\\' => 'src/']], 'autoload-dev' => ['psr-4' => ['App\Tests\\' => ['tests/', 'more/']]]], \JSON_THROW_ON_ERROR));
        file_put_contents($project . '/no-certificate.pem', 'no certificate');
        copy(\dirname(__DIR__, 3) . '/python/tests/data/codegen_crl.pem', $project . '/crl.pem');
        copy(\dirname(__DIR__, 3) . '/python/tests/data/codegen_authority.pem', $project . '/authority.pem');
    }

    public static function tearDownAfterClass(): void
    {
        self::remove(self::project());
    }

    private static function remove(string $path): void
    {
        if (is_dir($path) && !is_link($path)) {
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

    /**
     * The command run with the arguments and environment given, its reader recording what it was asked for.
     *
     * @param list<string>              $arguments
     * @param array<string, string>     $environment
     * @param ?\Closure(ConnectionUrl, string, ?TlsOptions): Catalog $read
     *
     * @return array{int, string, string}
     */
    private static function command(array $arguments, array $environment = [], ?\Closure $read = null): array
    {
        $stdout = fopen('php://memory', 'w+');
        $stderr = fopen('php://memory', 'w+');
        self::assertIsResource($stdout);
        self::assertIsResource($stderr);
        $lookup = static fn(string $name): ?string => $environment[$name] ?? null;
        $read ??= static function (): never {
            throw new \LogicException('The command connected, which it should not have.');
        };
        $code = Command::main($arguments, $lookup, $stdout, $stderr, $read);
        rewind($stdout);
        rewind($stderr);
        return [$code, (string) stream_get_contents($stdout), (string) stream_get_contents($stderr)];
    }

    /**
     * @return array<string, array{list<string>, array<string, string>, string}>
     */
    public static function usageErrors(): array
    {
        $out = self::out();
        $project = self::project();
        $fingerprint = str_repeat('ab', 32);
        return [
            'no arguments' => [[], [], '--url (or MNEMIC_URL) and --out are required'],
            'no --out' => [['--url', self::PLAIN], [], '--out is required'],
            'an empty --out' => [['--url', self::PLAIN, '--out', ''], [], 'mnemic-codegen: --out names no folder.'],
            'an empty --out=' => [['--url', self::PLAIN, '--out='], [], 'mnemic-codegen: --out names no folder.'],
            'no --url' => [['--out', $out], [], '--url (or MNEMIC_URL) is required'],
            'an unknown option' => [['--url', self::PLAIN, '--out', $out, '--schema', 'x'], [], '--schema'],
            'an option written shorter' => [['--ur', self::PLAIN, '--out', $out], [], '--ur'],
            'an argument' => [['--url', self::PLAIN, '--out', $out, 'extra'], [], '"extra"'],
            'several databases into one folder' => [['--url', self::PLAIN, '--out', $out, '--database', 'a', '--database', 'b'], [], 'mnemic-codegen: with several --database, --out must hold {database}.'],
            'several databases into one PHP namespace' => [['--url', self::PLAIN, '--out', $out . '/{database}', '--php-namespace', 'App', '--database', 'a', '--database', 'b'], [], 'mnemic-codegen: with several --database, --php-namespace must hold {database}.'],
            'a URL that does not parse' => [['--url', 'http://db.example.com/shop', '--out', $out], [], 'mnemic-codegen: --url: '],
            'a URL in MNEMIC_URL that does not parse' => [['--out', $out], ['MNEMIC_URL' => 'db.example.com'], 'mnemic-codegen: MNEMIC_URL: '],
            'a CA file that cannot be read' => [['--url', self::PLAIN, '--out', $out, '--ca-file', $project . '/none.pem'], [], 'mnemic-codegen: --ca-file: '],
            'a CA file that is a folder' => [['--url', self::SECURE, '--out', $out, '--ca-file', $project], [], 'mnemic-codegen: --ca-file: '],
            'a CA file without a certificate' => [['--url', self::SECURE, '--out', $out, '--ca-file', $project . '/no-certificate.pem'], [], 'holds no PEM certificate'],
            'a CA file of a revocation list alone' => [['--url', self::SECURE, '--out', $out, '--ca-file', $project . '/crl.pem'], [], 'holds no PEM certificate'],
            'a malformed fingerprint' => [['--url', self::SECURE, '--out', $out, '--fingerprint', 'not-a-fingerprint'], [], 'mnemic-codegen: --fingerprint: '],
            'a fingerprint in MNEMIC_TLS_FINGERPRINT that is malformed' => [['--url', self::SECURE, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => 'abc'], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: '],
            'a fingerprint with a tcp:// URL' => [['--url', self::PLAIN, '--out', $out, '--fingerprint', $fingerprint], [], 'mnemic-codegen: --fingerprint names a certificate fingerprint, which only a tcps:// URL presents.'],
            'an empty database' => [['--url', self::PLAIN, '--out', $out, '--database', ''], [], 'mnemic-codegen: --database names nothing.'],
            'a collection of white space' => [['--url', self::PLAIN, '--out', $out, '--collection', ' '], [], '--collection'],
            'an empty namespace' => [['--url', self::PLAIN, '--out', $out, '--namespace', ''], [], 'mnemic-codegen: --namespace names nothing.'],
            'a URL naming no database' => [['--url', 'tcp://sa:secret@127.0.0.1:1/', '--out', $out], [], 'names no database'],
            'a URL whose database is white space' => [['--url', 'tcp://sa:secret@127.0.0.1:1/%20', '--out', $out], [], 'names no database'],
            'a URL whose database is a no-break space' => [['--url', 'tcp://sa:secret@127.0.0.1:1/%C2%A0', '--out', $out], [], 'names no database'],
            'a URL whose database is an ideographic space' => [['--url', 'tcp://sa:secret@127.0.0.1:1/%E3%80%80', '--out', $out], [], 'names no database'],
            'a URL whose database is a figure space and a tab' => [['--url', 'tcp://sa:secret@127.0.0.1:1/%E2%80%87%0B', '--out', $out], [], 'names no database'],
            'a database of a no-break space' => [['--url', self::PLAIN, '--out', $out . '/{database}', '--database', "\u{A0}"], [], '--database'],
            'a namespace of a line separator' => [['--url', self::PLAIN, '--out', $out, '--namespace', "\u{2028}"], [], '--namespace'],
            'a namespace of an ideographic space' => [['--url', self::PLAIN, '--out', $out, '--namespace', "\u{3000}"], [], '--namespace'],
            'a namespace holding NUL' => [['--url', self::PLAIN, '--out', $out, '--namespace', "K\0it"], [], 'mnemic-codegen: --namespace: '],
            'a database that is not UTF-8' => [['--url', self::PLAIN, '--out', $out . '/{database}', '--database', "shop\xff"], [], 'mnemic-codegen: --database: '],
            'a namespace that is not UTF-8' => [['--url', self::PLAIN, '--out', $out, '--namespace', "Shop\xff"], [], 'mnemic-codegen: --namespace: '],
            'a collection that is not UTF-8' => [['--url', self::PLAIN, '--out', $out, '--collection', "[Shop].[Orders\xff]"], [], 'mnemic-codegen: --collection: '],
            'an empty --url, MNEMIC_URL aside' => [['--url', '', '--out', $out], ['MNEMIC_URL' => self::PLAIN], 'mnemic-codegen: --url is empty, which is no URL.'],
            '--url=, MNEMIC_URL aside' => [['--url=', '--out', $out], ['MNEMIC_URL' => self::PLAIN], 'mnemic-codegen: --url is empty, which is no URL.'],
            'a --url of white space, MNEMIC_URL aside' => [['--url', ' ', '--out', $out], ['MNEMIC_URL' => self::PLAIN], 'mnemic-codegen: --url: '],
            'a --url that does not parse, MNEMIC_URL aside' => [['--url', 'db.example.com', '--out', $out], ['MNEMIC_URL' => self::PLAIN], 'mnemic-codegen: --url: '],
            'a --url naming no database, MNEMIC_URL aside' => [['--url', 'tcp://sa:secret@127.0.0.1:1/', '--out', $out], ['MNEMIC_URL' => self::PLAIN], 'mnemic-codegen: --url: the URL names no database'],
            'an empty last --url' => [['--url', self::PLAIN, '--url', '', '--out', $out], [], 'mnemic-codegen: --url is empty, which is no URL.'],
            'an empty --fingerprint, MNEMIC_TLS_FINGERPRINT aside' => [['--url', self::SECURE, '--out', $out, '--fingerprint', ''], ['MNEMIC_TLS_FINGERPRINT' => $fingerprint], 'mnemic-codegen: --fingerprint is empty, which is no fingerprint.'],
            '--fingerprint=, MNEMIC_TLS_FINGERPRINT aside' => [['--url', self::SECURE, '--out', $out, '--fingerprint='], ['MNEMIC_TLS_FINGERPRINT' => $fingerprint], 'mnemic-codegen: --fingerprint is empty, which is no fingerprint.'],
            'a --fingerprint that is malformed, MNEMIC_TLS_FINGERPRINT aside' => [['--url', self::SECURE, '--out', $out, '--fingerprint', 'abc'], ['MNEMIC_TLS_FINGERPRINT' => $fingerprint], 'mnemic-codegen: --fingerprint: '],
            'an empty last --fingerprint' => [['--url', self::SECURE, '--out', $out, '--fingerprint', $fingerprint, '--fingerprint', ''], [], 'mnemic-codegen: --fingerprint is empty, which is no fingerprint.'],
            'an empty --fingerprint with a tcp:// URL' => [['--url', self::PLAIN, '--out', $out, '--fingerprint', ''], [], 'mnemic-codegen: --fingerprint is empty, which is no fingerprint.'],
            'an empty MNEMIC_URL' => [['--out', $out], ['MNEMIC_URL' => ''], self::EMPTY_URL],
            'a MNEMIC_URL of white space' => [['--out', $out], ['MNEMIC_URL' => ' '], 'mnemic-codegen: MNEMIC_URL: '],
            'a MNEMIC_URL of a tab' => [['--out', $out], ['MNEMIC_URL' => "\t"], 'mnemic-codegen: MNEMIC_URL: '],
            'a MNEMIC_URL of a no-break space' => [['--out', $out], ['MNEMIC_URL' => "\u{A0}"], 'mnemic-codegen: MNEMIC_URL: '],
            'a MNEMIC_URL naming no database' => [['--out', $out], ['MNEMIC_URL' => 'tcp://sa:secret@127.0.0.1:1/'], 'mnemic-codegen: MNEMIC_URL: the URL names no database'],
            'an empty MNEMIC_URL without --out' => [[], ['MNEMIC_URL' => ''], self::EMPTY_URL],
            'an empty MNEMIC_TLS_FINGERPRINT' => [['--url', self::SECURE, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => ''], self::EMPTY_FINGERPRINT . ": unset it, or give --fingerprint.\n"],
            'an empty MNEMIC_TLS_FINGERPRINT with a tcp:// URL' => [['--url', self::PLAIN, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => ''], self::EMPTY_FINGERPRINT . ": unset it.\n"],
            'an empty MNEMIC_TLS_FINGERPRINT with a CA file' => [['--url', self::SECURE, '--out', $out, '--ca-file', $project . '/authority.pem'], ['MNEMIC_TLS_FINGERPRINT' => ''], self::EMPTY_FINGERPRINT . ": unset it.\n"],
            'an empty MNEMIC_TLS_FINGERPRINT beside an empty MNEMIC_URL' => [['--out', $out], ['MNEMIC_URL' => '', 'MNEMIC_TLS_FINGERPRINT' => ''], self::EMPTY_URL],
            'a MNEMIC_TLS_FINGERPRINT of a tab' => [['--url', self::SECURE, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => "\t"], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: '],
            'a MNEMIC_TLS_FINGERPRINT of a no-break space' => [['--url', self::SECURE, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => "\u{A0}"], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: '],
            'a MNEMIC_TLS_FINGERPRINT that is malformed with a tcp:// URL' => [['--url', self::PLAIN, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => 'abc'], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: '],
            'a MNEMIC_TLS_FINGERPRINT one digit short' => [['--url', self::SECURE, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => substr($fingerprint, 1)], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: '],
            'a MNEMIC_URL that is not UTF-8' => [['--out', $out], ['MNEMIC_URL' => self::PLAIN . "\xff"], 'mnemic-codegen: MNEMIC_URL: '],
            'a MNEMIC_TLS_FINGERPRINT that is not UTF-8' => [['--url', self::SECURE, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => substr($fingerprint, 2) . "\xff\xff"], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: '],
            'a --url that is not UTF-8' => [['--url', self::PLAIN . "\xff", '--out', $out], [], 'mnemic-codegen: --url: '],
            'a --fingerprint that is not UTF-8' => [['--url', self::SECURE, '--out', $out, '--fingerprint', substr($fingerprint, 2) . "\xff\xff"], [], 'mnemic-codegen: --fingerprint: '],
            'a --fingerprint of white space' => [['--url', self::SECURE, '--out', $out, '--fingerprint', ' '], [], '--fingerprint'],
            'a fingerprint in MNEMIC_TLS_FINGERPRINT of white space' => [['--url', self::SECURE, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => ' '], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT: '],
            'a fingerprint in MNEMIC_TLS_FINGERPRINT with a tcp:// URL' => [['--url', self::PLAIN, '--out', $out], ['MNEMIC_TLS_FINGERPRINT' => $fingerprint], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT names a certificate fingerprint, which only a tcps:// URL presents.'],
            'a --fingerprint with spaces between pairs' => [['--url', self::SECURE, '--out', $out, '--fingerprint', implode(' ', str_split($fingerprint, 2))], [], 'mnemic-codegen: --fingerprint: '],
            "a --fingerprint naming another key than the URL's" => [['--url', self::SECURE . '?fingerprint=' . str_repeat('cd', 32), '--out', $out, '--fingerprint', $fingerprint], [], "mnemic-codegen: --fingerprint names other bytes than the URL's fingerprint; give the same fingerprint in both, or one of them."],
            "a MNEMIC_TLS_FINGERPRINT naming another key than MNEMIC_URL's" => [['--out', $out], ['MNEMIC_URL' => self::SECURE . '?fingerprint=' . str_repeat('cd', 32), 'MNEMIC_TLS_FINGERPRINT' => $fingerprint], "mnemic-codegen: MNEMIC_TLS_FINGERPRINT names other bytes than the URL's fingerprint; give the same fingerprint in both, or one of them."],
            "a URL's fingerprint with a CA file" => [['--url', self::SECURE . '?fingerprint=' . $fingerprint, '--out', $out, '--ca-file', $project . '/authority.pem'], [], "mnemic-codegen: the URL's fingerprint trusts one key in place of every authority, so it takes no --ca-file."],
            "a MNEMIC_URL's fingerprint with a CA file" => [['--out', $out, '--ca-file', $project . '/authority.pem'], ['MNEMIC_URL' => self::SECURE . '?fingerprint=' . $fingerprint], "mnemic-codegen: the URL's fingerprint trusts one key in place of every authority, so it takes no --ca-file."],
            'a fingerprint in a tcp:// URL' => [['--url', self::PLAIN . '?fingerprint=' . $fingerprint, '--out', $out], [], 'mnemic-codegen: --url: '],
            'a collection of one name' => [['--url', self::PLAIN, '--out', $out, '--collection', '[Orders]'], [], '--collection'],
            'a collection whose namespace is not bracketed' => [['--url', self::PLAIN, '--out', $out, '--collection', 'Shop.[Orders]'], [], '--collection'],
            'a collection of white space names' => [['--url', self::PLAIN, '--out', $out, '--collection', "[\u{A0}].[Orders]"], [], '--collection'],
            'a collection that is no bracketed name' => [['--url', self::PLAIN, '--out', $out, '--collection', 'Shop.Orders'], [], '--collection'],
            'a collection whose name does not close' => [['--url', self::PLAIN, '--out', $out, '--collection', '[Shop].[Orders'], [], '--collection'],
            'a collection of three names' => [['--url', self::PLAIN, '--out', $out, '--collection', '[a].[b].[c]'], [], '--collection'],
            'a collection with an empty name' => [['--url', self::PLAIN, '--out', $out, '--collection', '[Shop].[]'], [], '--collection'],
            'a collection with white space after it' => [['--url', self::PLAIN, '--out', $out, '--collection', '[Kit].[Orders] '], [], '--collection'],
            'a fingerprint with a CA file' => [['--url', self::SECURE, '--out', $out, '--fingerprint', $fingerprint, '--ca-file', $project . '/authority.pem'], [], 'mnemic-codegen: --fingerprint trusts one key in place of every authority, so it takes no --ca-file.'],
            'a fingerprint in MNEMIC_TLS_FINGERPRINT with a CA file' => [['--url', self::SECURE, '--out', $out, '--ca-file', $project . '/authority.pem'], ['MNEMIC_TLS_FINGERPRINT' => $fingerprint], 'mnemic-codegen: MNEMIC_TLS_FINGERPRINT trusts one key in place of every authority, so it takes no --ca-file.'],
            'a CA file with a tcp:// URL' => [['--url', self::PLAIN, '--out', $out, '--ca-file', $project . '/authority.pem'], [], 'tcps://'],
            'an empty CA file' => [['--url', self::SECURE, '--out', $out, '--ca-file', ''], [], 'mnemic-codegen: --ca-file names no file.'],
            'an empty CA file with a tcp:// URL' => [['--url', self::PLAIN, '--out', $out, '--ca-file', ''], [], 'mnemic-codegen: --ca-file names no file.'],
            'a fingerprint with an empty CA file' => [['--url', self::SECURE, '--out', $out, '--fingerprint', $fingerprint, '--ca-file', ''], [], 'mnemic-codegen: --ca-file names no file.'],
            'an empty PHP namespace' => [['--url', self::PLAIN, '--out', $out, '--php-namespace', ''], [], '--php-namespace'],
            'a PHP namespace that is no label' => [['--url', self::PLAIN, '--out', $out, '--php-namespace', 'my-models'], [], '--php-namespace'],
            'a PHP namespace of a reserved word' => [['--url', self::PLAIN, '--out', $out, '--php-namespace', 'App\List'], [], '--php-namespace'],
            'a folder no PSR-4 autoloading names' => [['--url', self::PLAIN, '--out', $project . '/elsewhere'], [], 'give --php-namespace'],
            "a folder whose database's name is no namespace" => [['--url', self::PLAIN, '--out', $out . '/{database}', '--database', 'my-shop'], [], 'give --php-namespace'],
            'options with one dash' => [['-url', self::PLAIN, '-out', $out], [], '-url'],
            '--out with one dash' => [['--url', self::PLAIN, '-out', $out], [], '-out'],
            '--check with one dash' => [['--url', self::PLAIN, '--out', $out, '-check'], [], '-check'],
            '--help with one dash' => [['-help'], [], '-help'],
            'an option with three dashes' => [['---url', self::PLAIN, '--out', $out], [], '---url'],
            '-h written with two dashes' => [['--h'], [], '--h'],
            '--check=false' => [['--url', self::PLAIN, '--out', $out, '--check=false'], [], '--check'],
            '--check=true' => [['--url', self::PLAIN, '--out', $out, '--check=true'], [], '--check'],
            '--check=' => [['--url', self::PLAIN, '--out', $out, '--check='], [], '--check'],
            '--help=true' => [['--help=true'], [], '--help'],
            'an option without its value at the end' => [['--out', $out, '--url'], [], '--url'],
            'an option followed by another instead of its value' => [['--url', self::PLAIN, '--out', '--check'], [], '--out'],
            'an argument after --' => [['--url', self::PLAIN, '--out', $out, '--', 'extra'], [], '"extra"'],
            'a lone dash' => [['--url', self::PLAIN, '--out', $out, '-'], [], '"-"'],
        ];
    }

    /**
     * @param list<string>          $arguments
     * @param array<string, string> $environment
     */
    #[DataProvider('usageErrors')]
    public function testAUsageErrorExitsWith2BeforeAnythingConnects(array $arguments, array $environment, string $says): void
    {
        [$code, $stdout, $stderr] = self::command($arguments, $environment);
        self::assertSame([2, ''], [$code, $stdout], $stderr);
        self::assertStringContainsString($says, $stderr);
        self::assertStringStartsWith('mnemic-codegen', $stderr);
        self::assertDirectoryDoesNotExist(self::out(), 'a usage error wrote a file');
    }

    public function testHelpPrintsTheUsage(): void
    {
        foreach (['--help', '-h'] as $help) {
            [$code, $stdout, $stderr] = self::command([$help]);
            self::assertSame([0, ''], [$code, $stderr]);
            self::assertStringStartsWith('Usage: mnemic-codegen', $stdout);
            self::assertStringContainsString('--fingerprint <hex>', $stdout);
            self::assertStringContainsString('MNEMIC_TLS_FINGERPRINT when left out', $stdout);
        }
    }

    /**
     * Every option given beside `--help` that the command refuses, one it does not know, one without its value and one
     * whose value is malformed, alone or against another option given.
     *
     * @return array<string, array{list<string>, string}>
     */
    public static function refusedBesideHelp(): array
    {
        $out = self::out();
        $project = self::project();
        $fingerprint = str_repeat('ab', 32);
        $cases = [
            'an unknown option' => [['--bogus'], '--bogus'],
            'an option without its value' => [['--out'], '--out'],
            'an option with one dash' => [['-url', self::PLAIN], '-url'],
            '--check with a value' => [['--check=false'], '--check'],
            'a malformed fingerprint' => [['--fingerprint', 'nope'], 'mnemic-codegen: --fingerprint: '],
            'an empty fingerprint' => [['--fingerprint='], 'mnemic-codegen: --fingerprint is empty'],
            'an empty URL' => [['--url='], 'mnemic-codegen: --url is empty'],
            'a URL that does not parse' => [['--url', 'http://db.example.com/shop'], 'mnemic-codegen: --url: '],
            'a URL that names no database' => [['--url', 'tcp://sa:secret@127.0.0.1:1/'], 'names no database'],
            'a collection not written [Namespace].[Name]' => [['--collection', 'Shop.Products'], '--collection'],
            'an empty database' => [['--database', ''], 'mnemic-codegen: --database names nothing.'],
            'a namespace of white space' => [['--namespace', ' '], '--namespace'],
            'an empty --out' => [['--out', ''], 'mnemic-codegen: --out names no folder.'],
            'several databases into one folder' => [['--out', $out, '--database', 'a', '--database', 'b'], '{database}'],
            'a PHP namespace that is no label' => [['--php-namespace', 'my-models'], '--php-namespace'],
            'a CA file that cannot be read' => [['--ca-file', $project . '/none.pem'], 'mnemic-codegen: --ca-file: '],
            'an empty CA file' => [['--ca-file', ''], 'mnemic-codegen: --ca-file names no file.'],
            'a fingerprint with a tcp:// URL' => [['--url', self::PLAIN, '--fingerprint', $fingerprint], 'tcps://'],
            'a CA file with a tcp:// URL' => [['--url', self::PLAIN, '--ca-file', $project . '/authority.pem'], 'tcps://'],
            "a fingerprint naming another key than the URL's" => [['--url', self::SECURE . '?fingerprint=' . str_repeat('cd', 32), '--fingerprint', $fingerprint], "names other bytes than the URL's fingerprint"],
            'a fingerprint with a CA file' => [['--fingerprint', $fingerprint, '--ca-file', $project . '/authority.pem'], '--ca-file'],
            'a folder no PSR-4 autoloading names' => [['--url', self::PLAIN, '--out', $project . '/elsewhere'], 'give --php-namespace'],
        ];
        $refused = [];
        foreach (['--help', '-h'] as $help) {
            foreach ($cases as $name => [$arguments, $says]) {
                $refused[$help . ' beside ' . $name] = [[$help, ...$arguments], $says];
            }
        }
        return $refused;
    }

    /**
     * @param list<string> $arguments
     */
    #[DataProvider('refusedBesideHelp')]
    public function testAnOptionTheCommandRefusesWinsOverHelp(array $arguments, string $says): void
    {
        [$code, $stdout, $stderr] = self::command($arguments);
        self::assertSame([2, ''], [$code, $stdout], $stderr);
        self::assertStringContainsString($says, $stderr);
        self::assertDirectoryDoesNotExist(self::out(), '--help wrote a file');
    }

    /**
     * What `--help` prints the help beside: options every one of which the command takes, the ones it requires left
     * out, and an environment it does not read.
     *
     * @return array<string, array{list<string>, array<string, string>}>
     */
    public static function acceptedBesideHelp(): array
    {
        $out = self::out();
        $fingerprint = str_repeat('ab', 32);
        $cases = [
            'alone' => [[], []],
            'beside an empty MNEMIC_URL and MNEMIC_TLS_FINGERPRINT' => [[], ['MNEMIC_URL' => '', 'MNEMIC_TLS_FINGERPRINT' => '']],
            'beside a MNEMIC_TLS_FINGERPRINT with a tcp:// URL' => [['--url', self::PLAIN], ['MNEMIC_TLS_FINGERPRINT' => $fingerprint]],
            'beside a URL and no --out' => [['--url', self::PLAIN], []],
            'beside --out and no URL' => [['--out', $out, '--check'], []],
            'beside a fingerprint and no URL' => [['--fingerprint', $fingerprint], []],
            'beside several databases and no --out' => [['--database', 'a', '--database', 'b'], []],
            'beside every option, well formed' => [['--url', self::SECURE, '--out', $out . '/{database}', '--php-namespace', 'App\Models\{database}', '--database', 'a', '--database', 'b', '--namespace', 'Shop', '--collection', '[Shop].[Products]', '--ca-file', self::project() . '/authority.pem', '--check'], []],
        ];
        $accepted = [];
        foreach (['--help', '-h'] as $help) {
            foreach ($cases as $name => [$arguments, $environment]) {
                $accepted[$help . ' ' . $name] = [[$help, ...$arguments], $environment];
            }
        }
        return $accepted;
    }

    /**
     * @param list<string>          $arguments
     * @param array<string, string> $environment
     */
    #[DataProvider('acceptedBesideHelp')]
    public function testHelpBesideOptionsTheCommandTakesPrintsTheUsage(array $arguments, array $environment): void
    {
        [$code, $stdout, $stderr] = self::command($arguments, $environment);
        self::assertSame([0, ''], [$code, $stderr]);
        self::assertStringStartsWith('Usage: mnemic-codegen', $stdout);
        self::assertDirectoryDoesNotExist(self::out(), '--help wrote a file');
    }

    /**
     * @return array<string, array{list<string>, array<string, string>, string, ?string}>
     */
    public static function variables(): array
    {
        $fingerprint = str_repeat('ab', 32);
        return [
            'the URL from MNEMIC_URL' => [[], ['MNEMIC_URL' => self::PLAIN], self::PLAIN, null],
            'an empty MNEMIC_URL unread' => [['--url', self::PLAIN], ['MNEMIC_URL' => ''], self::PLAIN, null],
            'a malformed MNEMIC_URL unread' => [['--url', self::PLAIN], ['MNEMIC_URL' => 'http://h/shop'], self::PLAIN, null],
            'the last --url' => [['--url', 'tcp://sa:secret@127.0.0.1:1/other', '--url', self::PLAIN], [], self::PLAIN, null],
            'the fingerprint from MNEMIC_TLS_FINGERPRINT' => [['--url', self::SECURE], ['MNEMIC_TLS_FINGERPRINT' => $fingerprint], self::SECURE, $fingerprint],
            'a fingerprint with a colon between every two pairs' => [['--url', self::SECURE], ['MNEMIC_TLS_FINGERPRINT' => implode(':', str_split($fingerprint, 2))], self::SECURE, implode(':', str_split($fingerprint, 2))],
            'a fingerprint in the URL alone' => [['--url', self::SECURE . '?fingerprint=' . $fingerprint], [], self::SECURE . '?fingerprint=' . $fingerprint, null],
            'the same key in the URL and MNEMIC_TLS_FINGERPRINT' => [['--url', self::SECURE . '?fingerprint=' . strtoupper($fingerprint)], ['MNEMIC_TLS_FINGERPRINT' => implode(':', str_split($fingerprint, 2))], self::SECURE . '?fingerprint=' . $fingerprint, implode(':', str_split($fingerprint, 2))],
            'an empty MNEMIC_TLS_FINGERPRINT unread' => [['--url', self::SECURE, '--fingerprint', $fingerprint], ['MNEMIC_TLS_FINGERPRINT' => ''], self::SECURE, $fingerprint],
            'a malformed MNEMIC_TLS_FINGERPRINT unread' => [['--url', self::SECURE, '--fingerprint=' . $fingerprint], ['MNEMIC_TLS_FINGERPRINT' => 'abc'], self::SECURE, $fingerprint],
            'an unset MNEMIC_TLS_FINGERPRINT' => [['--url', self::SECURE], [], self::SECURE, null],
            'values after =' => [['--url=' . self::PLAIN, '--namespace=Shop', '--check', '--check'], [], self::PLAIN, null],
            'a namespace that begins with a dash after =' => [['--url', self::PLAIN, '--namespace=-x'], [], self::PLAIN, null],
        ];
    }

    /**
     * @param list<string>          $arguments
     * @param array<string, string> $environment
     */
    #[DataProvider('variables')]
    public function testAVariableIsReadOnlyWhenItsOptionIsAbsent(array $arguments, array $environment, string $url, ?string $fingerprint): void
    {
        $asked = [];
        $read = static function (ConnectionUrl $at, string $database, ?TlsOptions $tls) use (&$asked): never {
            $asked[] = [$at, $database, $tls];
            throw new ConnectionFailedException('No server in this test at 127.0.0.1:1.');
        };
        [$code, $stdout, $stderr] = self::command([...$arguments, '--out', self::out()], $environment, $read);
        self::assertSame([1, '', "mnemic-codegen: No server in this test at 127.0.0.1:1.\n"], [$code, $stdout, $stderr]);
        self::assertCount(1, $asked);
        [$at, $database, $tls] = $asked[0];
        $expected = ConnectionUrl::parse($url);
        self::assertSame([$expected->tls, $expected->host, $expected->port, 'shop', $expected->fingerprint], [$at->tls, $at->host, $at->port, $database, $at->fingerprint]);
        self::assertSame($fingerprint, $tls?->fingerprint);
    }

    public function testAServerThatCannotBeReachedExitsWith1(): void
    {
        foreach ([[['--url', self::PLAIN], []], [['--check'], ['MNEMIC_URL' => self::PLAIN]], [['--url', self::SECURE], []]] as [$arguments, $environment]) {
            [$code, $stdout, $stderr] = self::command([...$arguments, '--out', self::out()], $environment, Command::serverReader());
            self::assertSame([1, ''], [$code, $stdout]);
            self::assertStringStartsWith('mnemic-codegen: ', $stderr);
            self::assertStringContainsString('127.0.0.1:1', $stderr);
        }
        self::assertDirectoryDoesNotExist(self::out());
    }

    public function testTheCommandWritesATreeChecksItAndFindsItStale(): void
    {
        $out = self::out();
        $fixture = static fn(ConnectionUrl $url, string $database): Catalog => Codegen::fixture();
        try {
            [$code, $stdout, $stderr] = self::command(['--url', self::PLAIN, '--out', $out, '--namespace', 'Billing'], [], $fixture);
            self::assertSame([0, 'Wrote ' . $out . ".\n", ''], [$code, $stdout, $stderr]);
            $text = (string) file_get_contents($out . '/BillingInvoices.php');
            self::assertStringContainsString("namespace App\\Models;\n", $text, 'the namespace PSR-4 autoloading gives the folder');
            self::assertFileDoesNotExist($out . '/KitOrders.php');
            $check = ['--url', self::PLAIN, '--out', $out, '--namespace', 'Billing', '--check'];
            self::assertSame([0, '', ''], self::command($check, [], $fixture));
            file_put_contents($out . '/BillingInvoices.php', $text . "// edited\n");
            [$code, , $stderr] = self::command($check, [], $fixture);
            self::assertSame(1, $code);
            self::assertStringContainsString('is stale', $stderr);
            file_put_contents($out . '/BillingInvoices.php', $text);
            // A file the generator wrote that the catalog no longer generates is stale, and writing removes it; a
            // file it did not write stays.
            file_put_contents($out . '/KitGone.php', "<?php\n\n// Generated by mnemic-codegen from Mnemic 1.0.0: database 'shop', schema level 1.\n");
            file_put_contents($out . '/Mine.php', "<?php\n\n// Not generated.\n");
            self::assertSame(1, self::command($check, [], $fixture)[0]);
            self::assertSame(0, self::command(['--url', self::PLAIN, '--out', $out, '--namespace', 'Billing'], [], $fixture)[0]);
            self::assertFileDoesNotExist($out . '/KitGone.php');
            self::assertFileExists($out . '/Mine.php');
            self::assertSame([0, '', ''], self::command($check, [], $fixture));
            [$code, , $stderr] = self::command(['--url', self::PLAIN, '--out', $out . '/Missing', '--check'], [], $fixture);
            self::assertSame(1, $code);
            self::assertStringContainsString('is stale', $stderr);
            [$code, , $stderr] = self::command(['--url', self::PLAIN, '--out', $out, '--collection', '[Kit].[Nope]'], [], $fixture);
            self::assertSame([1, "mnemic-codegen: The catalog has no collection [Kit].[Nope].\n"], [$code, $stderr]);
            [$code] = self::command(['--url', self::PLAIN, '--out', self::project() . '/tests/Golden', '--check'], [], $fixture);
            self::assertSame(1, $code, 'a folder of autoload-dev names App\Tests\Golden, which is missing');
            // A tree the command cannot write fails with 1, naming what it could not write.
            file_put_contents(self::project() . '/src/Blocked', 'a file where the folder would be');
            [$code, $stdout, $stderr] = self::command(['--url', self::PLAIN, '--out', self::project() . '/src/Blocked', '--namespace', 'Billing'], [], $fixture);
            self::assertSame([1, ''], [$code, $stdout]);
            self::assertStringContainsString('could not be made a folder', $stderr);
        } finally {
            self::remove(self::project() . '/src/Models');
            self::remove(self::project() . '/src/Blocked');
        }
    }

    public function testEveryDatabaseIsWrittenToItsOwnFolderAndNamespace(): void
    {
        $asked = [];
        $read = static function (ConnectionUrl $url, string $database) use (&$asked): Catalog {
            $asked[] = $database;
            return Codegen::fixture();
        };
        $out = self::out() . '/{database}';
        try {
            [$code, $stdout] = self::command(['--url', self::PLAIN, '--out', $out, '--database', 'Shop', '--database', 'Stock', '--collection', '[Kit].[Orders]'], [], $read);
            self::assertSame([0, 'Wrote ' . self::out() . "/Shop.\nWrote " . self::out() . "/Stock.\n"], [$code, $stdout]);
            self::assertSame(['Shop', 'Stock'], $asked);
            self::assertStringContainsString("namespace App\\Models\\Stock;\n", (string) file_get_contents(self::out() . '/Stock/KitOrders.php'));
            [$code] = self::command(['--url', self::PLAIN, '--out', self::project() . '/elsewhere/{database}', '--php-namespace', 'Other\{database}', '--database', 'Shop'], [], $read);
            self::assertSame(0, $code);
            self::assertStringContainsString("namespace Other\\Shop;\n", (string) file_get_contents(self::project() . '/elsewhere/Shop/KitOrders.php'));
        } finally {
            self::remove(self::project() . '/src/Models');
            self::remove(self::project() . '/elsewhere');
        }
    }

    public function testACaFileIsTriedOnceThePlatformsAuthoritiesRefusedTheCertificate(): void
    {
        $authority = self::project() . '/authority.pem';
        foreach ([
            'the platform refused the certificate' => [new ConnectionFailedException('The TLS handshake with 127.0.0.1:1 failed: certificate verify failed.'), 2],
            'the handshake took too long' => [new ConnectionFailedException('The TLS handshake did not complete in time.', 0, new TimeoutException('slow')), 1],
            'the fingerprint or address refused the certificate' => [new CertificateException('The server certificate names no address 127.0.0.1.'), 1],
        ] as $what => [$refusal, $attempts]) {
            $asked = [];
            $read = static function (ConnectionUrl $url, string $database, ?TlsOptions $tls) use (&$asked, $refusal): never {
                $asked[] = $tls;
                if ($tls === null) {
                    throw $refusal;
                }
                throw new ConnectionFailedException('The CA file refused it too.');
            };
            [$code, , $stderr] = self::command(['--url', self::SECURE, '--out', self::out(), '--ca-file', $authority], [], $read);
            self::assertSame(1, $code, $what);
            self::assertCount($attempts, $asked, $what);
            if ($attempts === 2) {
                self::assertSame("mnemic-codegen: The CA file refused it too.\n", $stderr);
                $tls = $asked[1];
                self::assertNotNull($tls);
                self::assertNotNull($tls->caFile);
                // The second attempt trusts a copy of the file read once, gone once the command ends.
                self::assertNotSame($authority, $tls->caFile);
                self::assertFileDoesNotExist($tls->caFile);
            }
        }
    }
}
