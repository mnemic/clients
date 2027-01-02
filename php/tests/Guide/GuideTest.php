<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Guide;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Mql\Scanner;
use Mnemic\Tests\Integration\IntegrationTestCase;
use Mnemic\Version;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * The PHP guide, run as a reader runs it, against the TLS test server. The guide is the pinned manual's `Clients/PHP/`,
 * or the folder `MNEMIC_GUIDE_DIR` names. Its pages are the README and the pages its `## Pages` list links, in that
 * order: a page of the folder the list does not link fails, as does a listed page the folder lacks.
 *
 * The guide runs in one project folder, which the README's `## Install` section creates: its first block is the install
 * command alone, `composer require mnemic/client`, and its later blocks create a project without prompting, `composer
 * init --no-interaction`, and add the client, commands the test runs as written with this tree's package and the
 * packages its `vendor/` holds as Composer's only repositories, so the guide installs what the reader's Composer would
 * and nothing reaches Packagist. Every program then gets `MNEMIC_URL`, a database of the test's own on the TLS server
 * with that server's fingerprint, which the README's first connection creates: the README runs top to bottom on that
 * empty database, and every page after it, in the list's order, on the same one. Once the README's `## The examples'
 * collections` section ran, the database's collections are those `MqlReference/sample-database.md`'s setup script and
 * data make in a database of their own, each `DESCRIBE COLLECTION` alike but for the collection's identifier, and that
 * section stands above `## A first program`. A reader runs a page again after reading further, so once every page ran,
 * each runs once more on that database, the last page first and the README from its first program on, and prints what
 * it shows again: an example that prints what a later one changes fails, as the house style's rule 18 asks. A reader
 * also opens a page on its own, so the guide then runs a third time, on a new database: the README first, then the
 * other pages, the last first, each in a copy of the project as the README left it. A page that needs what an earlier
 * page made, a row, a file or a package, fails there, since its examples run on the sample database and the project
 * the README made, as rule 15 asks.
 *
 * A fence's language is the first word of its info string, and a word the test cannot classify fails with the page and
 * line. A `php` block is a program that names its file, `title="<file>.php"`, which the test writes into the project; a
 * shell line `php <file>.php` after it on its page runs it with this PHP and every diagnostic shown, so a warning, a
 * notice or a deprecation it reports fails, as a non-zero exit does, while other text on standard error is the
 * program's own. A program that no such line runs fails, and so does a titled block that names a file an earlier block
 * of the guide wrote with other content, which it would replace in the reader's one project. A program that
 * connects with a literal URL fails, since a reader's server does not answer it: a URL a program only reads with
 * `ConnectionUrl::parse` stays allowed. A shell line runs a `composer` command or `vendor/bin/mnemic-codegen` too, and
 * fails for any other command; a block marked `no-run` is shown and never run. A `powershell` or `pwsh` block after a
 * shell block is its twin, which shows the same commands, a line that ends in a backtick continued on the next: one
 * whose commands differ fails, the shell block runs in its place, and one after no shell block fails unless it is
 * marked `no-run`. A generated file's block is compared with the file the command wrote, its header line aside,
 * another titled block is written into the project, and a `text` block after a paragraph that ends "It prints:" is
 * compared with what the command before it printed, by the grammar of the house style's "What an output matches".
 * Every program the README runs shows its output so, and so does each other page's first. The project holds only what
 * the guide's blocks and commands write, so a file a program reads is one a page makes. Every `php` block is formatted
 * as the package's own PHP-CS-Fixer rules format code. The harness's own tests run it on the guides of `fixtures/`,
 * whose sample database is `MqlReference/sample-database.md` beside them, and its output grammar on the walkthrough's
 * placeholder fixture.
 */
final class GuideTest extends IntegrationTestCase
{
    private const string FENCE = '/^```(\w*)([^\n]*)\n(.*?)^```$/ms';
    private const string TITLE = '/(?:^|\s)title="([^"]+)"(?:\s|$)/';
    /** A page of the README's `## Pages` list: an item that begins with a link to a page of the folder. */
    private const string LISTED = '/^[-*] \[[^\]\n]+\]\(([^)\s\/#]+\.md)\)/';
    /** A quoted URL in a program, which the program may only read with `ConnectionUrl::parse`. */
    private const string LITERAL_URL = '/([\'"])tcps?:\/\/[^\'" \t\n]/i';
    private const string GENERATED = "<?php\n\n// Generated by mnemic-codegen";
    private const string HEADER = '/\A\/\/ Generated by mnemic-codegen from Mnemic \S+: database \'\w+\', schema level [0-9]+\.\z/';
    /** A diagnostic PHP writes when `display_errors` shows it, which no program of the guide may cause. */
    private const string DIAGNOSTIC = '/^(?:PHP )?(?:Fatal error|Parse error|Recoverable fatal error|Warning|Notice|Deprecated|Strict Standards):/m';
    private const string CODEGEN = 'vendor/bin/mnemic-codegen';
    private const string INSTALL = 'composer require mnemic/client';
    private const string COLLECTIONS = "## The examples' collections";
    private const string FIRST = '## A first program';
    private const float TIMEOUT = 180.0;
    /** What a failure on the second run says after the page and line. */
    private const string AGAIN = ', run again once every page ran, the last page first';
    /** What a failure on the third run says after the page and line. */
    private const string ALONE = ', run on a new database with the pages after the README in reverse order, each in a project the README alone made';
    /** The fences whose commands run. */
    private const array SHELLS = ['shell', 'bash', 'sh'];
    /** The fences of a shell block's PowerShell twin, which shows its commands and runs in its place. */
    private const array TWINS = ['powershell', 'pwsh'];
    /** The fences shown and never run. */
    private const array SHOWN = ['text', 'sql', 'json', 'toml', 'xml', 'yaml'];
    /**
     * What an output block's placeholders stand for inside a line, as the house style's "What an output matches" writes
     * them, each digit an ASCII one.
     */
    private const array PLACEHOLDERS = [
        '<uuid>' => '[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}',
        '<instant>' => '[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:[.,][0-9]+)?)?(?: ?(?:Z|UTC|[+-][0-9]{2}(?::?[0-9]{2})?))*(?:\[[^\]]+\])?',
        '<n>' => '-?[0-9]+(?:\.[0-9]+)?',
        '<hex>' => '[0-9A-Fa-f]+',
        '<fingerprint>' => '[0-9A-Fa-f]{64}',
    ];
    /** The `-d` settings every program runs with: every diagnostic reported, and shown on standard error. */
    private const array DIAGNOSTICS = ['-d', 'error_reporting=-1', '-d', 'display_errors=stderr', '-d', 'display_startup_errors=1', '-d', 'log_errors=0', '-d', 'html_errors=0'];

    /** @var list<string> the folders the test made, removed when it ends */
    private array $folders = [];
    /** @var list<string> the databases the test's programs made on the TLS server, dropped when the test ends */
    private array $secureDatabases = [];

    /**
     * What each database the README made held once it ran, or once a migration ran since, by the database, which every
     * other program leaves as it found it.
     *
     * @var array<string, list<string>>
     */
    private array $made = [];

    protected function tearDown(): void
    {
        if ($this->secureDatabases !== []) {
            $server = Connection::connect(self::mnemicUrl(''), new ConnectionOptions(heartbeatInterval: 0));
            $existing = [];
            foreach ($server->query('LIST DATABASE') as $row) {
                $existing[] = $row->get('Name');
            }
            foreach (array_unique($this->secureDatabases) as $database) {
                if (\in_array($database, $existing, true)) {
                    $server->execute('DROP DATABASE [' . $database . ']');
                }
            }
            $server->close();
            $this->secureDatabases = [];
        }
        foreach ($this->folders as $folder) {
            self::remove($folder);
        }
        $this->folders = [];
        parent::tearDown();
    }

    public function testTheReadmeListsEveryPage(): void
    {
        self::assertSame('README.md', self::pagesOf(self::guide())[0]);
    }

    public function testTheGuideRunsAsWrittenInPageOrderOnTheSampleDatabase(): void
    {
        $this->runGuide(self::guide(), self::sampleStatements(self::guide()));
    }

    /**
     * The quickstart, whose server the guide's programs connect to, sets the one variable they read, `MNEMIC_URL`,
     * with the server's fingerprint, in bash and in PowerShell.
     */
    public function testTheQuickstartSetsTheVariableEveryProgramReads(): void
    {
        $path = self::guide() . '/../../quickstart.md';
        self::assertFileExists($path, 'The guide test reads the quickstart beside the guide, at ../../quickstart.md.');
        $set = ['bash' => false, 'powershell' => false];
        // The quickstart holds blocks of every language, so its fences are read here without classifying them.
        preg_match_all(self::FENCE, str_replace("\r\n", "\n", (string) file_get_contents($path)), $fences, \PREG_SET_ORDER);
        foreach ($fences as [, $language, , $code]) {
            if (!str_contains($code, 'tcps://')) {
                continue;
            }
            if (\in_array($language, ['shell', 'bash', 'sh'], true) && preg_match('/^[ \t]*export MNEMIC_URL=[^ \t\n]*\?fingerprint=/m', $code) === 1) {
                $set['bash'] = true;
            }
            if (\in_array($language, ['powershell', 'pwsh'], true) && preg_match('/^[ \t]*\$env:MNEMIC_URL[ \t]*=[ \t]*[^ \t\n]*\?fingerprint=/m', $code) === 1) {
                $set['powershell'] = true;
            }
        }
        self::assertSame(['bash' => true, 'powershell' => true], $set, 'quickstart.md sets MNEMIC_URL, a tcps:// URL with ?fingerprint=, in a bash block and a PowerShell block.');
    }

    public function testEveryExampleIsFormattedAsThePackagesRulesFormatIt(): void
    {
        $folder = $this->folder();
        $written = 0;
        foreach (self::pagesOf(self::guide()) as $page) {
            foreach (self::blocks($page, self::page(self::guide(), $page)) as $index => $block) {
                if ($block['language'] === 'php') {
                    file_put_contents(\sprintf('%s/%s-%d.php', $folder, basename($page, '.md'), $index), $block['code']);
                    $written++;
                }
            }
        }
        self::assertGreaterThan(0, $written, 'the guide has no php example');
        $package = \dirname(__DIR__, 2);
        [$code, $stdout, $stderr] = self::command([\PHP_BINARY, $package . '/vendor/bin/php-cs-fixer', 'check', '--config=' . $package . '/.php-cs-fixer.dist.php', '--path-mode=override', '--using-cache=no', '--show-progress=none', '--no-ansi', '--diff', '--', $folder], $folder, []);
        self::assertSame(0, $code, "The guide's examples are not formatted as the package's PHP-CS-Fixer rules format code:\n" . $stdout . $stderr);
    }

    public function testTheHarnessRunsAGuideThatUsesEveryMechanism(): void
    {
        $guide = __DIR__ . '/fixtures/passes';
        self::assertSame(['README.md', 'listed.md'], $this->runGuide($guide, self::sampleStatements($guide)));
    }

    /**
     * The guides of `fixtures/` with a fault, the start of the failure each must fail with, and whether its README
     * makes the fixtures' sample database, `MqlReference/sample-database.md` two folders above it.
     *
     * @return iterable<string, array{string, string, bool}>
     */
    public static function faults(): iterable
    {
        yield 'unknown-fence' => ['unknown-fence', "README.md:28: the fence's first word, 'golang', names no language the guide test reads", false];
        yield 'unlisted-page' => ['unlisted-page', 'stray.md:1: README.md\'s "## Pages" list does not link this page', false];
        yield 'missing-page' => ['missing-page', 'README.md:7: the "## Pages" list links absent.md, which is missing from', false];
        yield 'untitled-program' => ['untitled-program', 'README.md:22: a program names its file, as title="<file>.php", and a shell line', false];
        yield 'unrun-program' => ['unrun-program', 'README.md:42: no shell line after the program runs unrun.php, so the guide test would never run it', false];
        yield 'same-title' => ['same-title', 'listed.md:3: README.md:22 writes app.php with other content', false];
        yield 'moved-collections' => ['moved-collections', 'README.md:42: "## The examples\' collections" stands below "## A first program" on line 20', false];
        yield 'literal-url' => ['literal-url', 'README.md:34: the program connects with a literal URL', false];
        yield 'no-install' => ['no-install', 'README.md:1: the README has no "## Install" section', false];
        yield 'no-project' => ['no-project', 'README.md:3: "## Install" creates no project', false];
        yield 'readme-output' => ['readme-output', 'README.md:31: the README runs this program without showing what it prints', false];
        yield 'lead-output' => ['lead-output', 'listed.md:14: the page runs its first program without showing what it prints', false];
        yield 'unknown-command' => ['unknown-command', 'README.md:31: the guide test runs php, composer and vendor/bin/mnemic-codegen commands, not: mkdir data', false];
        yield 'twin-differs' => ['twin-differs', 'README.md:23: a PowerShell block after a shell block is its twin and shows its commands, but this one differs from the shell block on line 14', false];
        yield 'output-mismatch' => ['output-mismatch', 'README.md:39: the output block is not what the command on line 34 printed', false];
        yield 'php-warning' => ['php-warning', 'README.md:35: the command reported a PHP diagnostic', false];
        yield 'catalog-differs' => ['catalog-differs', "README.md:20: the README's collections are not the sample database's", true];
        yield 'order-dependent' => ['order-dependent', 'first.md:19' . self::AGAIN . ': the output block is not what the command on line 14 printed', false];
        yield 'earlier-file' => ['earlier-file', 'second.md:19' . self::ALONE . ': the output block is not what the command on line 14 printed', false];
        yield 'earlier-row' => ['earlier-row', 'second.md:23' . self::ALONE . ': php second.php exited with 255', false];
        yield 'leaves-change' => ['leaves-change', 'listed.md:21: the program leaves the sample database other than the README made it', true];
        yield 'cuts-validity' => ['cuts-validity', 'listed.md:30: the program leaves the sample database other than the README made it', false];
        yield 'migration-elsewhere' => ['migration-elsewhere', "listed.md:7: the program runs a migration outside the page's closing section", true];
    }

    #[DataProvider('faults')]
    public function testTheHarnessFailsAGuideAtItsFault(string $fixture, string $failure, bool $sampled): void
    {
        $guide = __DIR__ . '/fixtures/' . $fixture;
        try {
            $this->runGuide($guide, $sampled ? self::sampleStatements($guide) : null);
        } catch (\Throwable $caught) {
            self::assertStringContainsString($failure, $caught->getMessage());
            fwrite(\STDERR, $fixture . ' fails as it should: ' . strtok($caught->getMessage(), "\n") . "\n");
            return;
        }
        self::fail('The guide test passed the fixture ' . $fixture . ', which it must fail.');
    }

    /**
     * Each section of the walkthrough's placeholder fixture, and a page the test writes with a carriage return inside a
     * line: what the section shows, what its block prints, and whether the one grammar of the house style's "What an
     * output matches" (`.tooling/STYLE.md#what-an-output-matches`, its owner) matches them. The fixture's first section
     * matches by every form the grammar names, and each later one differs at the one line the grammar refuses.
     *
     * @return iterable<string, array{string, string, bool}>
     */
    public static function outputs(): iterable
    {
        $path = self::guide() . '/../../.tooling/walkthrough/fixtures/pages/placeholders.md';
        if (!is_file($path)) {
            throw new \LogicException('The walkthrough\'s placeholder fixture is missing from ' . $path . ': check out the manual, or set MNEMIC_GUIDE_DIR.');
        }
        $text = str_replace("\r\n", "\n", (string) file_get_contents($path));
        $sections = preg_split('/^## /m', $text);
        $first = true;
        foreach ($sections === false ? [] : \array_slice($sections, 1) as $section) {
            $name = (string) strtok($section, "\n");
            $blocks = self::blocks('placeholders.md', $section);
            if (\count($blocks) !== 2 || $blocks[0]['language'] !== 'bash' || !$blocks[1]['output']) {
                throw new \LogicException(\sprintf('The placeholder fixture\'s section "%s" is not a bash block and its output, which the matrix reads.', $name));
            }
            yield $name => [$blocks[1]['code'], self::printedBy($blocks[0]['code']), $first];
            $first = false;
        }
        if ($first) {
            throw new \LogicException('The walkthrough\'s placeholder fixture at ' . $path . ' has no section.');
        }
        yield 'a carriage return inside a line of the page' => ["carriage before\rcarriage after\n", "carriage before\rcarriage after\n", true];
        yield 'a carriage return before each line feed of the page' => ["first\r\nlast \t\r\n\r\n", "first\nlast\n", true];
        yield 'a carriage return inside a line the page splits' => ["carriage before\ncarriage after\n", "carriage before\rcarriage after\n", false];
        // PHP's rtrim also drops a vertical tab and a NUL, which the grammar keeps: a line that ends with one is
        // refused.
        yield 'a vertical tab that ends a printed line' => ["vertical tab\n", "vertical tab\x0B\n", false];
        yield 'a NUL that ends a printed line' => ["nul\n", "nul\0\n", false];
        yield 'a vertical tab that ends a line of the page' => ["vertical tab\x0B\n", "vertical tab\n", false];
    }

    #[DataProvider('outputs')]
    public function testTheOutputGrammarIsTheHouseStyles(string $shown, string $printed, bool $matches): void
    {
        self::assertSame($matches, self::printedAs($shown, $printed));
    }

    /**
     * Runs a guide as a reader does, in one project on one database, then every page again, the last first, and then
     * on a new database the README and the other pages, the last first, each in a copy of the project the README
     * made; the pages it ran. `$sample` holds the statements of the sample database, whose catalog the README's
     * collections must equal.
     *
     * @param list<string>|null $sample
     *
     * @return list<string>
     */
    private function runGuide(string $guide, ?array $sample = null): array
    {
        $pages = self::pagesOf($guide);
        $texts = [];
        $blocks = [];
        foreach ($pages as $page) {
            $texts[$page] = self::page($guide, $page);
            $blocks[$page] = self::blocks($page, $texts[$page]);
            self::checkPrograms($page, $blocks[$page]);
            self::checkOutputs($page, $blocks[$page]);
        }
        self::checkTitles($blocks);
        self::checkMigrations($texts, $blocks);
        self::checkCollectionsFirst($texts['README.md']);
        [$installed, $commands] = self::install($texts['README.md'], $blocks['README.md']);
        $project = $this->folder();
        foreach ($commands as [$line, $command]) {
            $this->composer($project, $command, 'README.md:' . $line);
        }
        $database = self::unique('guide');
        $this->secureDatabases[] = $database;
        $collections = null;
        $again = $installed;
        if ($sample !== null) {
            $collections = ['heading' => self::sectionStart($texts['README.md'], self::COLLECTIONS), 'end' => self::sectionEnd($texts['README.md'], self::COLLECTIONS)];
            // The README runs again from its first program on: the collections it made are made once.
            $again = array_column(array_filter($blocks['README.md'], static fn(array $block): bool => $block['line'] < $collections['end']), 'line');
        }
        $this->runPage('README.md', $blocks['README.md'], $project, $database, $installed, $collections, $sample, '');
        $this->made[$database] = self::state($database);
        // The project as the README left it, which the third run gives each page a copy of.
        $made = $this->copy($project);
        foreach (\array_slice($pages, 1) as $page) {
            $this->runPage($page, $blocks[$page], $project, $database, [], null, null, '');
        }
        foreach (array_reverse($pages) as $page) {
            $this->runPage($page, $blocks[$page], $project, $database, $page === 'README.md' ? $again : [], null, null, self::AGAIN);
        }
        $alone = self::unique('guide');
        $this->secureDatabases[] = $alone;
        $this->runPage('README.md', $blocks['README.md'], $this->copy($made), $alone, $installed, null, null, self::ALONE);
        $this->made[$alone] = self::state($alone);
        foreach (array_reverse(\array_slice($pages, 1)) as $page) {
            $this->runPage($page, $blocks[$page], $this->copy($made), $alone, [], null, null, self::ALONE);
        }
        return $pages;
    }

    /**
     * Runs one page's blocks in order in the project, on the guide's database, skipping the blocks on the lines of
     * `$skip`: on the README's first and third runs, the blocks of `## Install`, whose project is there already, and on
     * its second, also those of the collections section, whose collections are there too. Once the blocks before the
     * end of the README's collections section ran, the database must hold the sample's catalog. `$pass` names the run
     * in a failure, after the page and line.
     *
     * @param list<array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null}> $blocks
     * @param list<int>                                                                                                     $skip
     * @param array{heading: int, end: int}|null                                                                            $collections
     * @param list<string>|null                                                                                             $sample
     */
    private function runPage(string $page, array $blocks, string $project, string $database, array $skip, ?array $collections, ?array $sample, string $pass): void
    {
        // What the last command printed, which an output block shows, and the line it ran on; null after a command
        // whose output the test does not read.
        $printed = null;
        $last = 0;
        $out = null;
        $compared = false;
        foreach ($blocks as $block) {
            $where = $page . ':' . $block['line'] . $pass;
            if ($collections !== null && !$compared && $block['line'] > $collections['end']) {
                $this->assertTheSampleCatalog($database, $sample ?? [], $collections['heading']);
                $compared = true;
            }
            // A twin shows its shell block's commands, which ran in its place.
            if (\in_array($block['line'], $skip, true) || \in_array($block['language'], self::TWINS, true)) {
                continue;
            }
            if ($block['output']) {
                self::assertNotNull($printed, $where . ': an output block after no command whose output the guide test reads');
                if (!self::printedAs($block['code'], $printed)) {
                    self::fail(\sprintf("%s: the output block is not what the command on line %d printed:\n--- the block\n%s--- printed\n%s", $where, $last, $block['code'], $printed));
                }
                continue;
            }
            if (\in_array($block['language'], self::SHELLS, true)) {
                if (self::marked($block, 'no-run')) {
                    continue;
                }
                foreach (self::commands($block) as [$line, $command]) {
                    $at = $page . ':' . $line . $pass;
                    $words = self::words($command);
                    if ($words[0] === 'composer') {
                        $this->composer($project, $command, $at);
                        $printed = null;
                        continue;
                    }
                    if ($words[0] === self::CODEGEN) {
                        [$code, $stdout, $stderr] = self::command([\PHP_BINARY, ...self::DIAGNOSTICS, $project . '/' . self::CODEGEN, ...\array_slice($words, 1)], $project, ['MNEMIC_URL' => self::mnemicUrl($database), 'MNEMIC_TLS_FINGERPRINT' => null]);
                        self::assertSame(0, $code, \sprintf("%s: %s\n%s%s", $at, $command, $stdout, $stderr));
                        self::assertDoesNotMatchRegularExpression(self::DIAGNOSTIC, $stderr, $at . ': the command reported a PHP diagnostic');
                        $option = array_search('--out', $words, true);
                        if (\is_int($option) && isset($words[$option + 1])) {
                            $out = $project . '/' . $words[$option + 1];
                        }
                    } else {
                        self::assertSame('php', $words[0], $at . ': the guide test runs php, composer and vendor/bin/mnemic-codegen commands, not: ' . $command);
                        self::assertTrue(isset($words[1]) && str_ends_with($words[1], '.php') && is_file($project . '/' . $words[1]), $at . ': ' . $command . ' runs no program a titled block of the guide wrote');
                        [$code, $stdout, $stderr] = self::command([\PHP_BINARY, ...self::DIAGNOSTICS, ...\array_slice($words, 1)], $project, ['MNEMIC_URL' => self::mnemicUrl($database), 'MNEMIC_TLS_FINGERPRINT' => null]);
                        self::assertSame(0, $code, \sprintf("%s: %s exited with %d\n%s%s", $at, $command, $code, $stdout, $stderr));
                        self::assertDoesNotMatchRegularExpression(self::DIAGNOSTIC, $stderr, $at . ': the command reported a PHP diagnostic');
                        if ($page !== 'README.md') {
                            $this->assertRestored($database, $at, (string) file_get_contents($project . '/' . $words[1]));
                        }
                    }
                    $printed = $stdout;
                    $last = $line;
                }
                continue;
            }
            if ($block['language'] === 'php' && str_starts_with($block['code'], self::GENERATED)) {
                self::assertNotNull($out, \sprintf('%s: a generated file before any mnemic-codegen command', $where));
                self::assertSame(1, preg_match('/^(?:final (?:readonly )?class|interface|enum) (\w+)/m', $block['code'], $declared), \sprintf('%s: the block declares no class', $where));
                $file = $out . '/' . $declared[1] . '.php';
                self::assertFileExists($file);
                $written = explode("\n", (string) file_get_contents($file));
                $shown = explode("\n", $block['code']);
                self::assertMatchesRegularExpression(self::HEADER, $written[2] ?? '', 'the header line of ' . $file);
                $written[2] = $shown[2] ?? '';
                self::assertSame(implode("\n", $written), $block['code'], \sprintf('%s: the block is the file mnemic-codegen wrote', $where));
                continue;
            }
            if ($block['title'] !== '') {
                self::writeProjectFile($project, $block['title'], $block['code'], $where);
            }
        }
        if ($collections !== null && !$compared) {
            $this->assertTheSampleCatalog($database, $sample ?? [], $collections['heading']);
        }
    }

    /**
     * Fails a shell line the test does not run, a PowerShell block that is no twin of the shell block before it, and a
     * `php` block that is no program named by its file, that no shell line after it on its page runs, or that connects
     * with a literal URL: a program reads its connection from `MNEMIC_URL`, and a URL it writes it only reads, with
     * `ConnectionUrl::parse`.
     *
     * @param list<array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null}> $blocks
     */
    private static function checkPrograms(string $page, array $blocks): void
    {
        // The files the page's shell lines run with php, and the line of each.
        $runs = [];
        foreach ($blocks as $block) {
            if (\in_array($block['language'], self::SHELLS, true) && !self::marked($block, 'no-run')) {
                foreach (self::commands($block) as [$line, $command]) {
                    $words = self::words($command);
                    if ($words[0] === 'php' && isset($words[1])) {
                        $runs[] = [$line, $words[1]];
                    }
                }
            }
        }
        foreach ($blocks as $block) {
            if ($block['twin'] !== null) {
                self::checkTwin($page, $blocks[$block['twin']], $block);
            } elseif (\in_array($block['language'], self::TWINS, true) && !self::marked($block, 'no-run')) {
                self::fail(\sprintf('%s:%d: a PowerShell block follows the shell block it is the twin of, which runs in its place; mark one that stands alone no-run', $page, $block['line']));
            }
            if (\in_array($block['language'], self::SHELLS, true) && !self::marked($block, 'no-run')) {
                foreach (self::commands($block) as [$line, $command]) {
                    if (!\in_array(self::words($command)[0], ['php', 'composer', self::CODEGEN], true)) {
                        self::fail(\sprintf('%s:%d: the guide test runs php, composer and vendor/bin/mnemic-codegen commands, not: %s; mark a block the reader runs elsewhere no-run', $page, $line, $command));
                    }
                }
            }
            if ($block['language'] !== 'php' || str_starts_with($block['code'], self::GENERATED)) {
                continue;
            }
            $where = $page . ':' . $block['line'];
            if ($block['title'] === '' || !str_ends_with($block['title'], '.php')) {
                self::fail($where . ': a program names its file, as title="<file>.php", and a shell line `php <file>.php` runs it');
            }
            $run = array_filter($runs, static fn(array $run): bool => $run[0] > $block['line'] && $run[1] === $block['title']);
            if ($run === []) {
                self::fail(\sprintf('%s: no shell line after the program runs %s, so the guide test would never run it: follow it with `php %s`', $where, $block['title'], $block['title']));
            }
            preg_match_all(self::LITERAL_URL, $block['code'], $literals, \PREG_OFFSET_CAPTURE);
            foreach ($literals[0] as [, $offset]) {
                if (!str_ends_with(rtrim(substr($block['code'], 0, $offset)), 'ConnectionUrl::parse(')) {
                    $line = $block['line'] + 1 + substr_count($block['code'], "\n", 0, $offset);
                    self::fail(\sprintf("%s:%d: the program connects with a literal URL, which a reader's server does not answer: it reads its connection from MNEMIC_URL, and only reads a URL it writes, with ConnectionUrl::parse", $page, $line));
                }
            }
        }
    }

    /**
     * Fails a PowerShell twin whose commands are not its shell block's, word for word, each read as its own shell
     * continues a line.
     *
     * @param array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null} $shell
     * @param array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null} $twin
     */
    private static function checkTwin(string $page, array $shell, array $twin): void
    {
        $shown = self::commands($shell);
        $twins = self::commands($twin);
        for ($index = 0; $index < max(\count($shown), \count($twins)); $index++) {
            $want = $shown[$index] ?? null;
            $got = $twins[$index] ?? null;
            if ($want === null || $got === null || self::words($want[1]) !== self::words($got[1])) {
                self::fail(\sprintf(
                    '%s:%d: a PowerShell block after a shell block is its twin and shows its commands, but this one differs from the shell block on line %d: %s',
                    $page,
                    $got[0] ?? $twin['line'],
                    $want[0] ?? $shell['line'],
                    $got === null
                        ? 'it ends before ' . implode(' ', self::words($want[1] ?? ''))
                        : implode(' ', self::words($got[1])) . ($want === null ? ', which the shell block lacks' : ', where the shell block shows ' . implode(' ', self::words($want[1]))),
                ));
            }
        }
    }

    /**
     * Fails a program of a page after the README that runs a migration outside the page's closing section, the last
     * that holds a program, and a second page whose program migrates: the house style lets the closing section of one
     * page alone migrate the sample database after the README (rule 15), so every other page reads it as the README
     * made it.
     *
     * @param array<string, string> $texts
     * @param array<string, list<array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null}>> $blocks
     */
    private static function checkMigrations(array $texts, array $blocks): void
    {
        $migrating = null;
        foreach (\array_slice(array_keys($blocks), 1) as $page) {
            $headings = [];
            $fenced = false;
            foreach (explode("\n", $texts[$page]) as $index => $text) {
                if (str_starts_with($text, '```')) {
                    $fenced = !$fenced;
                } elseif (!$fenced && str_starts_with($text, '## ')) {
                    $headings[$index + 1] = trim(substr($text, 3));
                }
            }
            $sectionOf = static function (int $line) use ($headings): string {
                $section = '';
                foreach ($headings as $at => $heading) {
                    if ($at < $line) {
                        $section = $heading;
                    }
                }
                return $section;
            };
            $programs = array_values(array_filter($blocks[$page], static fn(array $block): bool => $block['language'] === 'php'));
            $closing = $programs === [] ? '' : $sectionOf($programs[array_key_last($programs)]['line']);
            foreach ($programs as $program) {
                if (preg_match('/\bBEGIN MIGRATION\b/', $program['code']) !== 1) {
                    continue;
                }
                if ($sectionOf($program['line']) !== $closing) {
                    self::fail(\sprintf("%s:%d: the program runs a migration outside the page's closing section: only the README and the closing section of one page migrate the sample database, so every other page reads it as the README made it", $page, $program['line']));
                }
                if ($migrating !== null && $migrating !== $page) {
                    self::fail(\sprintf('%s:%d: the program runs a migration, as %s does: only one page besides the README migrates the sample database', $page, $program['line'], $migrating));
                }
                $migrating = $page;
            }
        }
    }

    /**
     * Fails a titled block that names a file an earlier block of the guide wrote with other content: the reader keeps
     * one project, where the later block would replace the earlier page's file, so running it again runs another.
     *
     * @param array<string, list<array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null}>> $blocks
     */
    private static function checkTitles(array $blocks): void
    {
        $written = [];
        foreach ($blocks as $page => $shown) {
            foreach ($shown as $block) {
                if ($block['title'] === '') {
                    continue;
                }
                $earlier = $written[$block['title']] ?? null;
                if ($earlier === null) {
                    $written[$block['title']] = [$page, $block['line'], $block['code']];
                } elseif ($earlier[2] !== $block['code']) {
                    self::fail(\sprintf("%s:%d: %s:%d writes %s with other content, which this block would replace in the reader's one project: give each file a name of its own", $page, $block['line'], $earlier[0], $earlier[1], $block['title']));
                }
            }
        }
    }

    /**
     * Fails a README whose collections section stands below its first program's section, whose program would then run
     * before the collections exist.
     */
    private static function checkCollectionsFirst(string $readme): void
    {
        $lines = explode("\n", $readme);
        $collections = array_search(self::COLLECTIONS, $lines, true);
        $first = array_search(self::FIRST, $lines, true);
        if (\is_int($collections) && \is_int($first) && $collections > $first) {
            self::fail(\sprintf('README.md:%d: "%s" stands below "%s" on line %d, so the first program would run before the collections exist', $collections + 1, self::COLLECTIONS, self::FIRST, $first + 1));
        }
    }

    /**
     * Fails a page that runs a program without showing what it prints: on the README every program it runs, and on
     * another page the first. A command that runs a program is a shell line `php <file>`, and its output is the `text`
     * block after "It prints:" before the next command.
     *
     * @param list<array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null}> $blocks
     */
    private static function checkOutputs(string $page, array $blocks): void
    {
        $runs = [];
        // The line of the last command, when it runs a program.
        $program = null;
        foreach ($blocks as $block) {
            if ($block['output'] && $program !== null) {
                $runs[$program] = true;
            }
            if (!\in_array($block['language'], self::SHELLS, true) || self::marked($block, 'no-run')) {
                continue;
            }
            foreach (self::commands($block) as [$line, $command]) {
                $program = self::words($command)[0] === 'php' ? $line : null;
                if ($program !== null) {
                    $runs[$program] = false;
                }
            }
        }
        foreach ($runs as $line => $shown) {
            if (!$shown) {
                self::fail($page === 'README.md'
                    ? \sprintf('README.md:%d: the README runs this program without showing what it prints: follow it with "It prints:" and a text block', $line)
                    : \sprintf('%s:%d: the page runs its first program without showing what it prints: follow it with "It prints:" and a text block', $page, $line));
            }
            if ($page !== 'README.md') {
                return;
            }
        }
    }

    /**
     * The README's `## Install` section: the lines of its shell blocks, which the guide runs no further, and the
     * commands that create the project. Its first block is the install command alone, and the blocks after it hold the
     * `composer` commands that create a project without prompting and add the client.
     *
     * @param list<array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null}> $blocks
     *
     * @return array{list<int>, list<array{int, string}>}
     */
    private static function install(string $readme, array $blocks): array
    {
        $lines = explode("\n", $readme);
        $start = array_search('## Install', $lines, true);
        if (!\is_int($start)) {
            self::fail('README.md:1: the README has no "## Install" section, whose commands create the project the guide runs in');
        }
        $end = self::sectionEnd($readme, '## Install');
        $installed = [];
        $commands = [];
        foreach ($blocks as $block) {
            if ($block['line'] <= $start || $block['line'] >= $end || !\in_array($block['language'], self::SHELLS, true)) {
                continue;
            }
            if ($installed === []) {
                self::assertSame(self::INSTALL, trim($block['code']), \sprintf('README.md:%d: the first block under "## Install" is the install command alone', $block['line']));
            } else {
                foreach (self::commands($block) as [$line, $command]) {
                    self::assertSame('composer', self::words($command)[0], \sprintf('README.md:%d: "## Install" holds the composer commands that create a project, and the guide test mirrors no other: %s', $line, $command));
                    $commands[] = [$line, $command];
                }
            }
            $installed[] = $block['line'];
        }
        $words = array_map(static fn(array $command): array => self::words($command[1]), $commands);
        $initialized = array_filter($words, static fn(array $command): bool => \array_slice($command, 0, 2) === ['composer', 'init'] && \in_array('--no-interaction', $command, true));
        $required = array_filter($words, static fn(array $command): bool => $command === ['composer', 'require', 'mnemic/client']);
        if ($initialized === [] || $required === [] || array_key_first($initialized) > array_key_first($required)) {
            self::fail(\sprintf('README.md:%d: "## Install" creates no project: after the install command, a block runs `composer init --no-interaction` and then `%s`', $start + 1, self::INSTALL));
        }
        return [$installed, $commands];
    }

    /** The line, counted from 1, of the heading `$heading`, which the README must hold. */
    private static function sectionStart(string $text, string $heading): int
    {
        $start = array_search($heading, explode("\n", $text), true);
        if (!\is_int($start)) {
            self::fail(\sprintf('README.md:1: the README has no "%s" section', $heading));
        }
        return $start + 1;
    }

    /** The line, counted from 1, of the heading after the section `$heading` opens, or past the text's end. */
    private static function sectionEnd(string $text, string $heading): int
    {
        $lines = explode("\n", $text);
        $start = self::sectionStart($text, $heading) - 1;
        $inFence = false;
        for ($index = $start + 1; $index < \count($lines); $index++) {
            if (str_starts_with($lines[$index], '```')) {
                $inFence = !$inFence;
            } elseif (!$inFence && str_starts_with($lines[$index], '## ')) {
                return $index + 1;
            }
        }
        return \count($lines) + 1;
    }

    /**
     * Runs a `composer` command line in the project, with this tree's package and the packages its `vendor/` holds as
     * Composer's only repositories once the project has a `composer.json`.
     */
    private function composer(string $project, string $command, string $where): void
    {
        $words = self::words($command);
        if (is_file($project . '/composer.json')) {
            self::repositories($project);
        }
        [$code, $stdout, $stderr] = self::command([\PHP_BINARY, self::composerBinary(), ...\array_slice($words, 1)], $project, ['COMPOSER_NO_INTERACTION' => '1', 'COMPOSER' => null]);
        self::assertSame(0, $code, \sprintf("%s: %s exited with %d\n%s%s", $where, $command, $code, $stdout, $stderr));
        if (is_file($project . '/composer.json')) {
            self::repositories($project);
        }
    }

    /**
     * Makes this tree's package, as its Composer archive holds it, and the packages its `vendor/` holds, the project's
     * only Composer repositories, each at the version it is: `composer require mnemic/client` then installs this tree.
     */
    private static function repositories(string $project): void
    {
        $manifest = json_decode((string) file_get_contents($project . '/composer.json'), flags: \JSON_THROW_ON_ERROR);
        self::assertInstanceOf(\stdClass::class, $manifest);
        if (isset($manifest->repositories)) {
            return;
        }
        $package = \dirname(__DIR__, 2);
        $repositories = [['type' => 'path', 'url' => self::archive($project), 'options' => ['symlink' => false, 'versions' => ['mnemic/client' => Version::VERSION]]]];
        $installed = json_decode((string) file_get_contents($package . '/vendor/composer/installed.json'), true, flags: \JSON_THROW_ON_ERROR);
        self::assertIsArray($installed);
        self::assertIsArray($installed['packages'] ?? null);
        foreach ($installed['packages'] as $dependency) {
            self::assertIsArray($dependency);
            self::assertIsString($dependency['name'] ?? null);
            self::assertIsString($dependency['version'] ?? null);
            self::assertIsString($dependency['install-path'] ?? null);
            $path = realpath($package . '/vendor/composer/' . $dependency['install-path']);
            self::assertIsString($path);
            $repositories[] = ['type' => 'path', 'url' => $path, 'options' => ['symlink' => false, 'versions' => [$dependency['name'] => $dependency['version']]]];
        }
        $repositories[] = ['packagist.org' => false];
        $manifest->repositories = $repositories;
        file_put_contents($project . '/composer.json', json_encode($manifest, \JSON_PRETTY_PRINT | \JSON_UNESCAPED_SLASHES | \JSON_THROW_ON_ERROR) . "\n");
    }

    /**
     * A copy of this tree's package as its Composer archive holds it, beside the project: the paths `.gitattributes`
     * keeps out of `export-ignore`.
     */
    private static function archive(string $project): string
    {
        $package = \dirname(__DIR__, 2);
        $archive = $project . '-package';
        mkdir($archive);
        preg_match_all('/^\/([^ \t\n]+) -export-ignore$/m', str_replace("\r\n", "\n", (string) file_get_contents($package . '/.gitattributes')), $kept);
        self::assertNotSame([], $kept[1], 'php/.gitattributes names the paths the Composer archive keeps');
        foreach ($kept[1] as $path) {
            if (file_exists($package . '/' . $path)) {
                self::copyTree($package . '/' . $path, $archive . '/' . $path);
            }
        }
        return $archive;
    }

    /** A copy of a project, in an empty folder of the test's own. */
    private function copy(string $project): string
    {
        $copy = $this->folder();
        self::copyTree($project, $copy);
        return $copy;
    }

    /** Copies a file, or a folder and everything in it, to `$to`, a folder that may exist already. */
    private static function copyTree(string $from, string $to): void
    {
        if (is_dir($from)) {
            if (!is_dir($to)) {
                mkdir($to);
            }
            $entries = scandir($from);
            foreach ($entries === false ? [] : $entries as $entry) {
                if ($entry !== '.' && $entry !== '..') {
                    self::copyTree($from . '/' . $entry, $to . '/' . $entry);
                }
            }
        } else {
            copy($from, $to);
        }
    }

    /**
     * Composer itself: `COMPOSER_BINARY`, as Composer names its own executable, or `composer.phar` or `composer` on the
     * path, which this PHP runs.
     */
    private static function composerBinary(): string
    {
        $named = getenv('COMPOSER_BINARY');
        if (\is_string($named) && $named !== '') {
            self::assertFileExists($named, 'COMPOSER_BINARY names no file');
            return $named;
        }
        foreach (explode(\PATH_SEPARATOR, (string) getenv('PATH')) as $folder) {
            foreach (['composer.phar', 'composer'] as $name) {
                if ($folder !== '' && is_file($folder . '/' . $name)) {
                    return $folder . '/' . $name;
                }
            }
        }
        self::fail('The guide test runs the README\'s composer commands: put composer.phar or composer on the path, or set COMPOSER_BINARY to it.');
    }

    /**
     * The statements of the sample database: the setup script and the data of `MqlReference/sample-database.md` beside
     * the guide, each statement of a block ending at a `;` outside its strings, names and comments.
     *
     * @return list<string>
     */
    private static function sampleStatements(string $guide): array
    {
        $path = $guide . '/../../MqlReference/sample-database.md';
        self::assertFileExists($path, 'The guide test reads the sample database beside the guide, at ../../MqlReference/sample-database.md.');
        $text = str_replace("\r\n", "\n", (string) file_get_contents($path));
        $statements = [];
        foreach (['## The setup script', '## The data'] as $heading) {
            $at = strpos($text, "\n" . $heading . "\n");
            self::assertIsInt($at, 'sample-database.md has no "' . $heading . '" section');
            self::assertSame(1, preg_match('/^```sql\n(.*?)^```$/ms', substr($text, $at), $script), 'sample-database.md\'s "' . $heading . '" has no sql block');
            $scan = Scanner::scan($script[1]);
            $begin = 0;
            for ($end = strpos($script[1], ';'); $end !== false; $end = strpos($script[1], ';', $end + 1)) {
                if ($scan->placeAt($end) === null) {
                    $statements[] = trim(substr($script[1], $begin, $end - $begin));
                    $begin = $end + 1;
                }
            }
            self::assertSame('', trim(substr($script[1], $begin)), 'sample-database.md\'s "' . $heading . '" ends its last statement with a ;');
        }
        return $statements;
    }

    /**
     * Fails unless the guide's database holds the collections the sample's statements make in a database of their own,
     * each `DESCRIBE COLLECTION` alike but for the collection's identifier, and the enums and indexes alike; the failure
     * names the line of the README's collections heading.
     *
     * @param list<string> $sample
     */
    private function assertTheSampleCatalog(string $database, array $sample, int $heading): void
    {
        $reference = self::unique('guide_sample');
        $this->secureDatabases[] = $reference;
        $made = Connection::connect(self::mnemicUrl($reference), new ConnectionOptions(heartbeatInterval: 0));
        foreach ($sample as $statement) {
            $made->execute($statement);
        }
        $made->close();
        self::assertSame(self::catalog($reference), self::catalog($database), \sprintf("README.md:%d: the README's collections are not the sample database's (MqlReference/sample-database.md): the setup script and the data run verbatim in the README's program.", $heading));
    }

    /**
     * After a program of a page after the README, the database is what the README made, so a program that changes it
     * puts back what it changed (the house style's rule 18). A program that begins a migration leaves the state the
     * programs after it find.
     */
    private function assertRestored(string $database, string $where, string $code): void
    {
        $made = $this->made[$database] ?? null;
        if ($made === null) {
            return;
        }
        $now = self::state($database);
        if (str_contains($code, 'BEGIN MIGRATION')) {
            $this->made[$database] = $now;
            return;
        }
        if ($now !== $made) {
            self::fail(\sprintf("%s: the program leaves the sample database other than the README made it, and a program puts back what it changed (the house style's rule 18):\n%s", $where, self::difference($made, $now)));
        }
    }

    /**
     * What a program after the README leaves as it found it, as lines of text: each collection as `DESCRIBE COLLECTION`
     * describes it, without its identifier and its counts, its rows without their `Meta`, which every write that puts a
     * row back changes, and the enums. A temporal collection's rows are its versions valid now or later, each with its
     * `Meta`'s `ValidFrom` and `ValidTo`: its past is history no program can take back, while a version scheduled for
     * later is one it can cancel, and a program that cuts or extends a current version's validity changes them.
     *
     * @return list<string>
     */
    private static function state(string $database): array
    {
        $connection = Connection::connect(self::mnemicUrl($database), new ConnectionOptions(heartbeatInterval: 0));
        $lines = [];
        foreach ($connection->query('FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name]') as $row) {
            $name = $row->get('Name');
            self::assertIsString($name);
            if (str_starts_with($name, '[Mnemic].')) {
                continue;
            }
            $described = $connection->query('DESCRIBE COLLECTION ' . $name)->toList()[0]->toArray();
            unset($described['CollectionId'], $described['DocumentCount'], $described['NextAutoIncrementId']);
            $lines[] = $name . ' ' . self::render($described);
            $read = 'FROM ' . $name;
            if (($described['IsTemporal'] ?? false) === true) {
                $read .= " IN BETWEEN NOW AND '9999-12-31T23:59:59.9999999Z' SELECT *, [Meta].[ValidFrom] AS [VersionValidFrom], [Meta].[ValidTo] AS [VersionValidTo]";
            }
            $rows = [];
            foreach ($connection->query($read) as $found) {
                $values = $found->toArray();
                unset($values['Meta']);
                $rows[] = $name . ' row ' . self::render($values);
            }
            sort($rows);
            array_push($lines, ...$rows);
        }
        foreach ($connection->query('FROM [Mnemic].[Enums] ORDER BY [Name]') as $row) {
            $values = $row->toArray();
            unset($values['Id']);
            $lines[] = 'enum ' . self::render($values);
        }
        $connection->close();
        return $lines;
    }

    /** A value as one line of text that is the same for the same value. */
    private static function render(mixed $value): string
    {
        return (string) preg_replace('/\s+/', ' ', var_export($value, true));
    }

    /**
     * The lines two states hold a different number of times: `- ` and a line the README's state holds more often, `+ `
     * and one the state after the program holds more often.
     *
     * @param list<string> $made
     * @param list<string> $now
     */
    private static function difference(array $made, array $now): string
    {
        $counts = [];
        foreach ($made as $line) {
            $counts[$line] = ($counts[$line] ?? 0) + 1;
        }
        foreach ($now as $line) {
            $counts[$line] = ($counts[$line] ?? 0) - 1;
        }
        ksort($counts, \SORT_STRING);
        $text = '';
        foreach ($counts as $line => $count) {
            $text .= str_repeat(($count > 0 ? '- ' : '+ ') . $line . "\n", abs($count));
        }
        return $text;
    }

    /**
     * A database's catalog as the comparison reads it: each collection's `DESCRIBE COLLECTION` row without its
     * identifier, by name, and its enums and indexes.
     *
     * @return array<string, mixed>
     */
    private static function catalog(string $database): array
    {
        $connection = Connection::connect(self::mnemicUrl($database), new ConnectionOptions(heartbeatInterval: 0));
        $catalog = [];
        foreach ($connection->query('FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name]') as $row) {
            $name = $row->get('Name');
            self::assertIsString($name);
            $described = $connection->query('DESCRIBE COLLECTION ' . $name)->toList()[0]->toArray();
            unset($described['CollectionId']);
            $catalog['collection ' . $name] = $described;
        }
        // An enum's identity and an index's root page are the database's own.
        foreach (['[Mnemic].[Enums]' => ['ORDER BY [Name]', 'Id'], '[Mnemic].[Indexes]' => ['ORDER BY [CollectionName], [IndexName]', 'RootPageId']] as $system => [$order, $own]) {
            $catalog[$system] = [];
            foreach ($connection->query('FROM ' . $system . ' ' . $order) as $row) {
                $entry = $row->toArray();
                unset($entry[$own]);
                $catalog[$system][] = $entry;
            }
        }
        $connection->close();
        return $catalog;
    }

    /**
     * The guide's pages in the order they run: the README, then the pages its `## Pages` list links. A page the list
     * links that the folder lacks fails, and so does a page of the folder the list does not link.
     *
     * @return non-empty-list<string>
     */
    private static function pagesOf(string $guide): array
    {
        $readme = $guide . '/README.md';
        if (!is_file($readme)) {
            self::fail('The guide\'s pages are missing from ' . $guide . ': check out the manual (git submodule update --init spec), or set MNEMIC_GUIDE_DIR.');
        }
        $lines = explode("\n", str_replace("\r\n", "\n", (string) file_get_contents($readme)));
        $start = array_search('## Pages', $lines, true);
        if (!\is_int($start)) {
            self::fail('README.md: the guide has no "## Pages" list, which names the pages the guide test runs');
        }
        $pages = ['README.md'];
        for ($index = $start + 1; $index < \count($lines) && !str_starts_with($lines[$index], '#'); $index++) {
            if (preg_match(self::LISTED, $lines[$index], $listed) !== 1) {
                continue;
            }
            if (\in_array($listed[1], $pages, true)) {
                self::fail(\sprintf('README.md:%d: the "## Pages" list links %s twice', $index + 1, $listed[1]));
            }
            if (!is_file($guide . '/' . $listed[1])) {
                self::fail(\sprintf('README.md:%d: the "## Pages" list links %s, which is missing from %s', $index + 1, $listed[1], $guide));
            }
            $pages[] = $listed[1];
        }
        $found = glob($guide . '/*.md');
        foreach ($found === false ? [] : $found as $path) {
            if (!\in_array(basename($path), $pages, true)) {
                self::fail(basename($path) . ':1: README.md\'s "## Pages" list does not link this page, so the guide test would not run it');
            }
        }
        return $pages;
    }

    /**
     * A page's fenced blocks in order: each one's language, the file its title names, the rest of its info string, its
     * text, the line it opens on, whether it shows what a command prints, a `text` block after a paragraph that ends
     * "It prints:", and for a PowerShell block after a shell block, the index of that block, which it is the twin of. A
     * first word the test cannot classify fails, and so does an info string that holds `title=` but not as
     * `title="<file>"`.
     *
     * @return list<array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null}>
     */
    private static function blocks(string $page, string $text): array
    {
        preg_match_all(self::FENCE, $text, $matches, \PREG_SET_ORDER | \PREG_OFFSET_CAPTURE);
        $blocks = [];
        foreach ($matches as $match) {
            [$language, $info, $code] = [$match[1][0], $match[2][0], $match[3][0]];
            $line = 1 + substr_count($text, "\n", 0, $match[0][1]);
            if ($language !== 'php' && !\in_array($language, [...self::SHELLS, ...self::TWINS, ...self::SHOWN], true)) {
                self::fail(\sprintf("%s:%d: the fence's first word, '%s', names no language the guide test reads", $page, $line, $language));
            }
            $title = '';
            if (preg_match(self::TITLE, $info, $named) === 1) {
                $title = $named[1];
            } elseif (str_contains($info, 'title=')) {
                self::fail(\sprintf('%s:%d: the fence\'s title is not written title="<file>": %s', $page, $line, $info));
            }
            $before = rtrim(substr($text, 0, $match[0][1]));
            $lastLine = substr($before, (int) strrpos("\n" . $before, "\n"));
            $output = $language === 'text' && str_ends_with($lastLine, 'It prints:');
            $previous = array_key_last($blocks);
            $twin = \in_array($language, self::TWINS, true) && $previous !== null && \in_array($blocks[$previous]['language'], self::SHELLS, true) ? $previous : null;
            $blocks[] = ['language' => $language, 'title' => $title, 'info' => $info, 'code' => $code, 'line' => $line, 'output' => $output, 'twin' => $twin];
        }
        return $blocks;
    }

    /**
     * Whether a block's info string carries a word, such as `no-run`.
     *
     * @param array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null} $block
     */
    private static function marked(array $block, string $word): bool
    {
        $words = preg_split('/[ \t]+/', trim((string) preg_replace(self::TITLE, ' ', $block['info'])));
        return \in_array($word, $words === false ? [] : $words, true);
    }

    /**
     * A shell block's commands and the line each starts on: a line that ends with its shell's continuation, `\` in a
     * shell block and a backtick in a PowerShell one, continues on the next, and blank lines and comments are no
     * commands.
     *
     * @param array{language: string, title: string, info: string, code: string, line: int, output: bool, twin: int|null} $block
     *
     * @return list<array{int, string}>
     */
    private static function commands(array $block): array
    {
        $continuation = \in_array($block['language'], self::TWINS, true) ? '`' : '\\';
        $commands = [];
        $pending = null;
        foreach (explode("\n", rtrim($block['code'], "\n")) as $index => $text) {
            $line = $block['line'] + 1 + $index;
            $pending ??= [$line, ''];
            $continued = str_ends_with($text, $continuation);
            $pending[1] .= ($continued ? substr($text, 0, -1) : $text) . ' ';
            if ($continued) {
                continue;
            }
            $command = trim($pending[1]);
            if ($command !== '' && !str_starts_with($command, '#')) {
                $commands[] = [$pending[0], $command];
            }
            $pending = null;
        }
        return $commands;
    }

    /**
     * An output's lines, cut at each line feed, a carriage return before one dropped, with the spaces and tabs that end
     * a line and the empty lines that end the output removed, as the house style's "What an output matches" reads them.
     *
     * @return list<string>
     */
    private static function outputLines(string $text): array
    {
        $lines = array_map(static fn(string $line): string => rtrim($line, " \t"), explode("\n", str_replace("\r\n", "\n", $text)));
        while ($lines !== [] && end($lines) === '') {
            array_pop($lines);
        }
        return $lines;
    }

    /**
     * Whether a command printed what an output block shows: line for line, `<uuid>`, `<instant>`, `<n>`, `<hex>` and
     * `<fingerprint>` standing for such a value inside a line and a line that is exactly `...` for any number of lines.
     */
    private static function printedAs(string $shown, string $printed): bool
    {
        $want = self::outputLines($shown);
        $got = self::outputLines($printed);
        $patterns = [];
        foreach ($want as $line) {
            $pattern = '';
            // preg_quote escapes the placeholders' angle brackets, so the text between them is quoted on its own.
            $parts = preg_split('/(<uuid>|<instant>|<n>|<hex>|<fingerprint>)/', $line, -1, \PREG_SPLIT_DELIM_CAPTURE);
            foreach ($parts === false ? [$line] : $parts as $part) {
                $pattern .= self::PLACEHOLDERS[$part] ?? preg_quote($part, '/');
            }
            $patterns[] = $line === '...' ? null : '/\A' . $pattern . '\z/';
        }
        $tried = [];
        $match = static function (int $w, int $g) use (&$match, &$tried, $patterns, $got): bool {
            $key = $w . ',' . $g;
            if (isset($tried[$key])) {
                return $tried[$key];
            }
            if ($w === \count($patterns)) {
                $result = $g === \count($got);
            } elseif ($patterns[$w] === null) {
                $result = false;
                for ($next = $g; $next <= \count($got) && !$result; $next++) {
                    $result = $match($w + 1, $next);
                }
            } else {
                $result = $g < \count($got) && preg_match($patterns[$w], $got[$g]) === 1 && $match($w + 1, $g + 1);
            }
            $tried[$key] = $result;
            return $result;
        };
        return $match(0, 0);
    }

    /**
     * What a block of the walkthrough's placeholder fixture prints, read without a shell: its `cat <<'EOF'` here
     * documents as they are, its `printf '…'` lines with their C escapes, and its `echo '…'` lines and a line feed.
     */
    private static function printedBy(string $block): string
    {
        $printed = '';
        $document = null;
        foreach (explode("\n", rtrim($block, "\n")) as $line) {
            if ($document !== null) {
                if ($line === 'EOF') {
                    $printed .= $document;
                    $document = null;
                } else {
                    $document .= $line . "\n";
                }
            } elseif ($line === "cat <<'EOF'") {
                $document = '';
            } elseif (preg_match("/\\Aprintf '([^']*)'\\z/", $line, $format) === 1) {
                $printed .= stripcslashes($format[1]);
            } elseif (preg_match("/\\Aecho '([^']*)'\\z/", $line, $text) === 1) {
                $printed .= $text[1] . "\n";
            } else {
                throw new \LogicException('The placeholder fixture holds a line the matrix cannot read without a shell: ' . $line);
            }
        }
        return $printed;
    }

    /** The guide's folder: `MNEMIC_GUIDE_DIR`, or the pinned manual's `Clients/PHP/`. */
    private static function guide(): string
    {
        $folder = getenv('MNEMIC_GUIDE_DIR');
        return \is_string($folder) && $folder !== '' ? $folder : \dirname(__DIR__, 3) . '/spec/Clients/PHP';
    }

    /** A page's text, which must be there, with `\n` line ends. */
    private static function page(string $guide, string $page): string
    {
        $path = $guide . '/' . $page;
        self::assertFileExists($path, 'The guide\'s page is missing: check out the manual (git submodule update --init spec), or set MNEMIC_GUIDE_DIR.');
        return str_replace("\r\n", "\n", (string) file_get_contents($path));
    }

    /** Writes a titled block into the project folder, at the path its title names. */
    private static function writeProjectFile(string $folder, string $title, string $code, string $where): void
    {
        $parts = explode('/', $title);
        if (str_starts_with($title, '/') || \in_array('..', $parts, true)) {
            self::fail($where . ': the title ' . $title . ' names a file outside the project');
        }
        $path = $folder . '/' . $title;
        if (!is_dir(\dirname($path))) {
            mkdir(\dirname($path), 0o777, true);
        }
        file_put_contents($path, $code);
    }

    /** An empty folder of the test's own, removed when the test ends with the package copy beside it. */
    private function folder(): string
    {
        $folder = sys_get_temp_dir() . '/mnemic-php-guide-' . bin2hex(random_bytes(6));
        mkdir($folder);
        $this->folders[] = $folder;
        $this->folders[] = $folder . '-package';
        return $folder;
    }

    /** The `MNEMIC_URL` every program gets: its database on the TLS server, with that server's fingerprint. */
    private static function mnemicUrl(string $database): string
    {
        $url = self::tlsUrl();
        $host = str_contains($url->host, ':') ? '[' . $url->host . ']' : $url->host;
        return \sprintf('tcps://%s:%s@%s:%d/%s?fingerprint=%s', rawurlencode((string) $url->user), rawurlencode((string) $url->password), $host, $url->port, $database, self::fingerprint());
    }

    /**
     * A command line's words, `'…'` and `"…"` quoting them.
     *
     * @return non-empty-list<string>
     */
    private static function words(string $line): array
    {
        preg_match_all('/\'([^\']*)\'|"([^"]*)"|(\S+)/', $line, $matches, \PREG_SET_ORDER | \PREG_UNMATCHED_AS_NULL);
        $words = [];
        foreach ($matches as $match) {
            $words[] = (string) ($match[1] ?? $match[2] ?? $match[3]);
        }
        return $words === [] ? [''] : $words;
    }

    /**
     * A command's exit code, standard output and standard error, run in `$folder` with this process's environment
     * changed by `$variables`, a null value removing one; a command that outlasts the timeout is stopped and fails.
     *
     * @param list<string>               $command
     * @param array<string, string|null> $variables
     *
     * @return array{int, string, string}
     */
    private static function command(array $command, string $folder, array $variables): array
    {
        $environment = [];
        foreach (getenv() as $name => $value) {
            if (!\array_key_exists(strtoupper($name), $variables)) {
                $environment[$name] = $value;
            }
        }
        foreach ($variables as $name => $value) {
            if ($value !== null) {
                $environment[$name] = $value;
            }
        }
        $stdout = tempnam(sys_get_temp_dir(), 'mnemic-guide-');
        $stderr = tempnam(sys_get_temp_dir(), 'mnemic-guide-');
        self::assertIsString($stdout);
        self::assertIsString($stderr);
        $process = proc_open($command, [0 => ['pipe', 'r'], 1 => ['file', $stdout, 'w'], 2 => ['file', $stderr, 'w']], $pipes, $folder, $environment);
        self::assertIsResource($process);
        fclose($pipes[0]);
        $deadline = hrtime(true) / 1e9 + self::TIMEOUT;
        $status = proc_get_status($process);
        while ($status['running']) {
            if (hrtime(true) / 1e9 > $deadline) {
                proc_terminate($process);
                proc_close($process);
                self::fail(\sprintf('%s ran longer than %.0f s.', implode(' ', $command), self::TIMEOUT));
            }
            usleep(20_000);
            $status = proc_get_status($process);
        }
        proc_close($process);
        $result = [$status['exitcode'], (string) file_get_contents($stdout), (string) file_get_contents($stderr)];
        unlink($stdout);
        unlink($stderr);
        return $result;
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
        } elseif (file_exists($path) || is_link($path)) {
            unlink($path);
        }
    }
}
