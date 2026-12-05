# Releases

## Context

This repository publishes eight packages to seven registries: `@mnemic/client` and `@mnemic/codegen` to npm and JSR, `mnemic` to PyPI, the Go modules `mnemic.io/go` and `mnemic.io/go/otel` through the Go module proxy, the Java build's artifacts (`io.mnemic:mnemic-client` and the artifacts beside it) to Maven Central, the Rust workspace's crates to crates.io, and `mnemic/client` to Packagist. Each registry has its own publishing path: npm, JSR, PyPI and crates.io take an API token, or from a GitHub Actions job that job's OIDC token in its place; Maven Central takes a bundle whose every file is signed with OpenPGP, through the Central Portal with a user token; Go has no upload at all, since the proxy fetches a version from its tag, and a module in a repository's subdirectory is versioned only by tags prefixed with that directory. Packagist has no upload either: it reads a package's versions from the tags of a repository whose root holds the package's `composer.json`, never from a subdirectory, and is told to read through a GitHub hook or its update API; Composer installs a version from the archive GitHub generates of the tag's commit, which leaves out what the tree's `.gitattributes` marks `export-ignore`, whose file contents GitHub keeps for a commit but whose compression it may change, and of which Packagist records no checksum. A registry never replaces a version once published, and a Go tag is public the moment it is pushed. The packages declare their versions in different files, and two declare none: a Go module's version is its tag, and the Java build takes its version as a property when it builds. They depend on each other: the TypeScript code generator pins the client exactly, the OpenTelemetry Go module requires the client module, and the Java build's and the Rust workspace's artifacts name each other's exact versions. Work lands on `main` as one squash commit per pull request, whose message is the pull request's title, a plain-prose headline that names no change type.

Mnemic itself is released from the maintainer's machine by mnemic/release-tools, the maintainer's private release tooling, inside a pinned toolchain container. Every client's integration tests run against the server image of the manual this repository pins, which is built from the private engine repository. A release that runs in GitHub Actions depends on Actions' minutes and availability, and the evidence tied to a CI job's identity, npm's, JSR's and PyPI's provenance and GitHub's artifact attestations, exists only for a build that runs in such a job. A check that runs there, a language's suite, the documentation lint or a pull request's release plan, depends on Actions the same way, and a release that runs each package's suite again holds a second copy of every suite a workflow runs.

## Decision

### Each package has its own SemVer, whose major is the Mnemic major

Every package has a version of its own. Its major is the major of the Mnemic release whose protocol it speaks, 1 for Mnemic 1, as the agent plugins' major is; its minor and patch are its own, a feature moving the minor and a fix the patch. A package's API therefore does not break within a Mnemic major, and a new Mnemic major moves each package to that major when it is released for it.

The packages are versioned along their build boundaries. The two TypeScript packages and the two Go modules each have their own version. The Java build's artifacts share one version, since one Gradle build writes them and their POMs name each other exactly; so do the Rust workspace's published crates, whose manifests inherit the workspace's version and pin each other with `=`.

| Package | Key | Path | Tag | Registry |
|---|---|---|---|---|
| `@mnemic/client` | `typescript-client` | `typescript/packages/client` | `typescript-client-v1.2.3` | npm, JSR |
| `@mnemic/codegen` | `typescript-codegen` | `typescript/packages/codegen` | `typescript-codegen-v1.2.3` | npm, JSR |
| `mnemic` | `python` | `python` | `python-v1.2.3` | PyPI |
| `mnemic.io/go` | `go` | `go` | `go/v1.2.3` | the Go module proxy |
| `mnemic.io/go/otel` | `go/otel` | `go/otel` | `go/otel/v1.2.3` | the Go module proxy |
| the Java build's artifacts | `java` | `java` | `java-v1.2.3` | Maven Central |
| the Rust workspace's crates | `rust` | `rust` | `rust-v1.2.3` | crates.io |
| `mnemic/client` | `php` | `php` | `php-v1.2.3` | Packagist, through the mirror `mnemic/client-php` |

A tag is the package's key and its version joined by `-v`, which names the package without reading the registry, except for the Go modules, whose tags are the directory and the version joined by `/`, the form the go command requires of a module in a subdirectory.

### versions.json holds every version, and a release is a commit that raises it

`versions.json` holds the Mnemic major and every package's version, in release order, a package after every package whose version it names. Every file that declares a package's version repeats it, and every place a package names another's version names the version `versions.json` holds for that other:

| Package | Files that repeat its version |
|---|---|
| `@mnemic/client` | `version` in `package.json` and `jsr.json`; its entry in `typescript/package-lock.json`; the code generator's pin of it in its `package.json`, its `jsr.json` import and the lock |
| `@mnemic/codegen` | `version` in `package.json` and `jsr.json`; its entry in `typescript/package-lock.json` |
| `mnemic` | `version` in `pyproject.toml`; the project's entry in `uv.lock`; `__version__` in `src/mnemic/_version.py` |
| `mnemic.io/go` | the OpenTelemetry module's require of it in `go/otel/go.mod` |
| `mnemic.io/go/otel`, the Java build | none: `versions.json` alone; the Java release builds with the tag's version as the `releaseVersion` property |
| the Rust workspace | `[workspace.package] version`, every literal member version and every pin of one member on another in the manifests, and the members' entries in `rust/Cargo.lock` |
| `mnemic/client` | `Mnemic\Version::VERSION` in `php/src/Version.php`; `composer.json` holds none, since Packagist takes the version from the tag |

A release is prepared by `scripts/release.py`, named packages and either the part of the version to raise or the exact version, which the maintainer runs on a branch cut from `main`. It refuses a tree whose files disagree with `versions.json`, and a version that is not above the package's or whose major is not the Mnemic major, unless it is told that Mnemic's major changed. It moves what must move with a package: a release of the client raises the code generator's pin and releases the code generator with a patch, since an exact npm pin otherwise installs a second copy of the client; a release of the go module raises the OpenTelemetry module's require without releasing it, since Go's minimal version selection gives a program the newest version any module requires. It writes each version as the file already holds it, JSON in the form `JSON.stringify` writes and every other file one line at a time, reads every version back from the new texts, and writes nothing unless every file can be written. It opens an entry for each released package at the top of the package's `CHANGELOG.md`, which the author writes on the pull request in place of the line the script leaves. It prints the release's title, a plain-prose headline that names every package and version it releases; the maintainer commits the release under it, pushes the branch and opens the pull request with `gh pr create`, titled the same, so its squash merge lands under that headline.

### A merge is tagged in release order

`scripts/tag_releases.py` compares `versions.json` at a base revision with the checked-out commit and works out a tag for every package whose version changed, refusing a release the rules refuse: a version going down or not of the Mnemic major, a version not above the package's last tag or already tagged at another commit, a `CHANGELOG.md` that does not open with a filled-in entry for the version, a version file that disagrees with `versions.json`, a Java release whose guide in the pinned manual (`spec/Clients/Java/`, the `spec` submodule checked out at its pin) states another version, or none, in any coordinate or file name a reader copies, and a package that names a version of another which is neither tagged nor tagged before it by the same commit. The guide is the manual's, so the release script never writes it: a Java release pull request moves the `spec` pin to a manual whose guide names the new version, since the Java build declares its version in no file a reader sees. The plan lists the tags in release order, each with its title, its notes, which are the changelog entry, and whether it already points at the commit.

Before the maintainer merges a pull request into `main`, `scripts/check.py` runs the plan on its branch against `origin/main`, the commit the squash merge lands on, so a refusal shows before the merge ([below](#every-check-runs-on-the-maintainers-machine)). After the merge, release-tools runs the same plan from its checkout of this repository at the release's merge commit, against that commit's first parent, and creates the tags at the commit in the plan's order, so no package is tagged before a version it names; a tag already at the commit, from an earlier run, is kept.

### release-tools releases each tag from the maintainer's machine

No release runs in GitHub Actions. mnemic/release-tools, which holds this repository as a submodule, releases each tag of the plan, in its order, from the maintainer's machine inside a pinned toolchain container: it runs the package's tests at the tag, builds the package once, writes its CycloneDX SBOM, signs every file it publishes, pushes the tag, publishes the package to its registry with that registry's API token, and creates the tag's GitHub release, whose notes are the changelog entry, with the files, their SBOMs and their signatures. How release-tools keeps its credentials and its container is decided in its own repository; what a release of this repository must satisfy is decided here: the plan (`scripts/tag_releases.py`), the version files (`scripts/release.py`), the mirror (`scripts/mirror.py`) and the public key.

### Every check runs on the maintainer's machine

Nothing of this repository runs in GitHub: it holds no workflow and no `.github/` folder, and GitHub Actions is turned off for it, so GitHub holds no registry token, no signing key and no permission to write a tag or a release, and no check reports on a pull request. Each language's suite is defined once, in release-tools, which runs it from a fresh clone of a commit inside its pinned toolchain container, the integration tests against fresh servers of the server image of the manual `spec/` pins, which it builds from the engine: the maintainer runs a language's suite at a pushed commit with `python release.py clients test --commit <commit> --language <suite>`, PHP's on the Windows host with `python release.py clients php-host-test`, and a release runs the suite of each package it releases before it builds the package. The repository's own checks, those no language's suite runs, are `scripts/check.py`: the scripts' tests, the documentation lint and the plan against `origin/main`; it reads the repository and writes nothing. The maintainer runs `check.py` and the suites of the languages a pull request touches before merging it, and only the maintainer merges.

### Every released file is signed with one key pair

release-tools signs every file a release publishes with cosign and the private key of the release key pair, and puts each file's signature bundle, `<file>.sigstore.json`, beside it on the GitHub release. The public key is `cosign.pub` at this repository's root, which the maintainer commits before the first release and without which release-tools publishes nothing. A user verifies a release's file with `cosign verify-blob --key cosign.pub --bundle <file>.sigstore.json <file>`. No registry records provenance for these packages, and no release carries a GitHub artifact attestation, since each needs the OIDC identity of a CI job: the signature binds a file to the key, not to a build.

### Each registry's path

- **npm** receives the tarball the build packed, published with an npm access token of the `@mnemic` organization. `publishConfig` asks for public access and nothing else, since npm refuses to publish with provenance outside a CI provider it recognizes. Each package's `README.md` is its page.
- **JSR** receives the package's TypeScript source from the tag through `deno publish` with a JSR access token, and type-checks it by its `jsr.json` alone, as a JSR consumer resolves it; the TypeScript suite's Deno job dry-runs the client's publication, while the code generator's would fail until JSR has the client version it pins.
- **PyPI** receives the wheel and the sdist, which carry the licence, the notice and the README, with an API token of the project `mnemic`.
- **Go** has nothing uploaded: the tag is the release, and requesting the version from `proxy.golang.org` makes the proxy and the checksum database hold the version and its hash from then on. Because a program that depends on `mnemic.io/go/otel` reads its require of `mnemic.io/go` and never its replace, the release script writes the go module's version into that require whenever the go module is released, and the plan tags the OpenTelemetry module only once that version is tagged. Each module carries copies of the repository's `LICENSE` and `NOTICE`, since a module holds only its own directory and pkg.go.dev shows no documentation without a licence.
- **Maven Central** receives the build's staging repository, which `./gradlew publish` writes with the tag's version as the `releaseVersion` property, every file signed with OpenPGP as Maven Central requires, through the Central Portal's publisher API with a Portal user token.
- **crates.io** receives the crates through `cargo publish --workspace`, which publishes them in dependency order, with a crates.io API token scoped to the workspace's published crates.
- **Packagist** reads the PHP client from a mirror ([below](#packagist-reads-the-php-client-from-a-mirror)), told to through its update API with an API token of the Mnemic account.

### Packagist reads the PHP client from a mirror

Packagist reads `mnemic/client` from `mnemic/client-php`, a public, read-only mirror whose history is `php/`'s and which only release-tools writes. `scripts/mirror.py` splits the first-parent history of `main` into one mirror commit for every commit that changed `php/`, holding `php/`'s tree at that commit, with the source commit's author, committer, encoding and message byte for byte and the previous mirror commit as its one parent, so a release's mirror commit is a function of the source commits alone, which anyone can compute again from this repository. `mirror.py plan` works out what a release pushes, the mirror's `main` and the version's tag at the release tag's mirror commit, and refuses a mirror whose `main` is no commit of the split, whose tag is not the split of the release tag of its version, or which holds any other branch; release-tools pushes only what a plan that refused nothing lists, atomically and never forced, and then asks Packagist to read the mirror. A mirror tag is the bare version, `1.2.3`, so the version Composer records is the one `Mnemic\Version::VERSION`, the SBOM and its purl name.

`mirror.py check-archive` checks a zip archive against `php/` at a commit: every file `git archive` keeps, byte for byte with its executable bit, nothing else, and the commit as the archive's comment. A PHP release's file is the archive Packagist names as the version's dist, the one Composer downloads. Composer checks no signature itself: a user verifies the GitHub release's copy with cosign, reads in its zip comment the mirror commit that `composer.lock` records as the version's reference, can compute that commit again from this repository with `scripts/mirror.py split`, and checks any copy of the archive against `php/` at the tag with `scripts/mirror.py check-archive`, whose contents GitHub keeps for the commit even where its bytes change. `php/.gitattributes` keeps the code, the manifest, the licence, the notice, the README and the changelog in the archive and leaves out everything else at the package's top, and the PHP suite checks the archive of `php/` against its tree and installs it with `scripts/composer-archive.sh` as Composer installs a version from Packagist, as a PHP release does with the archive of its mirror commit.

## Consequences

- Nothing is released until a maintainer prepares a release, and a commit's headline decides nothing about it; the release's own commit names every package and version it releases.
- Changelogs are written by people, once per release, at the pull request that releases it, rather than collected from commit headlines.
- `versions.json` repeats what the version files hold, and the plan, which `scripts/check.py` runs before a merge and release-tools at a release, keeps them equal: a version edited by hand in one file fails until the release script writes it everywhere.
- A release runs only where the maintainer runs release-tools: no Actions outage or minute budget holds one up, and a release waits for the maintainer's machine instead. This repository holds no credential of any registry and no signing key.
- Nothing checks a pull request by itself, and GitHub can require no check before a merge: a change merged without its checks shows a failure only when the maintainer next runs them, at the latest at the release of its package, which runs the plan and the package's suite before it publishes anything. A merge waits for the maintainer's machine, as a release does.
- Each suite is defined once, in release-tools, so a change to what a language's suite runs, or to the toolchain releases it runs on, is a change to release-tools; the commands themselves are the language's own, which its `AGENTS.md` lists.
- The plan keeps a tag already at the commit, so a release that fails after its first tag is run again from the same merge. A registry never takes the same version twice, so a published defect is fixed by the next patch, and a Go version by retracting it in the next one.
- A signature shows that the release key signed a file, not where the file was built, and the registries show these packages without provenance; trusting a release is trusting the `cosign.pub` this repository holds.
- The Java artifacts, and the Rust crates, are released together even when only one of them changed, and the code generator is released with every release of the client.
- `jsr.json` is formatted as `JSON.stringify` writes it, through a Prettier override, because that is how the release script writes it back.
- A PHP version is public once the mirror's tag is pushed, as a Go version is once its tag is, so everything that can refuse it runs before the push, and a defect found after it is fixed by the next patch.
- The mirror moves only at releases, so its `main` is the latest PHP release; a rewrite of this repository's history makes every later PHP release refuse, until the mirror is replaced.
- Composer downloads GitHub's archive of the mirror commit, whose bytes GitHub may change while keeping its contents, so a later download verifies by its contents against `php/` at the tag, and the signed bytes are those on the GitHub release.
- Packagist accepts the vendor `mnemic` only once the mirror holds `composer.json`, so the first PHP release pushes the mirror before the mirror can be submitted to Packagist.

## Rejected alternatives

- **Releasing from GitHub Actions, with trusted publishing and provenance.** A release workflow per ecosystem, started by each tag, published through each registry's trust of that workflow and attested the files' build provenance; it tied every release to Actions' minutes and availability.
- **A self-hosted Actions runner.** It would build on a machine the maintainer controls, but Actions would still schedule and drive every release.
- **Keeping Actions for this repository while Mnemic releases from the maintainer's machine.** The clients would stay tied to Actions, beside a second way of releasing with credentials of its own.
- **Keeping GitHub Actions for each language's CI and the release pull request's check, while releases run from the maintainer's machine.** Every suite would be defined twice, in a workflow and in release-tools, which a release runs, and kept equal by hand, and every change would still wait on Actions' minutes and availability; a status check GitHub requires was its one gain, and only the maintainer merges.
- **Release tooling inside each product repository.** Two toolchain containers and two credential setups to keep, and the clients' test server image is built from the private engine repository, which this public repository cannot hold.
- **release-please, with Conventional Commits titles.** It releases only what it can classify by a type prefix on each headline (`feat:`, `fix:`), and this repository's headlines are plain prose that name no type; adopting the prefixes for it was rejected, and without them it releases nothing. Its `python` and `rust` strategies also start a package at 0.1.0 and miss a Cargo workspace's inherited version.
- **Changesets-style files, one per change, naming the packages and the bump and collected at release time.** Every change would carry a release file and the repository a tool to collect them, for releases that are rare, per package and decided by a maintainer; a release prepared at once, its changelog written by its author, says the same with no file between releases.
- **Versions from tags alone, without `versions.json`.** A Go module and the Java build have no file that holds their version, so the merge of their release would change nothing the plan could read; one manifest lists every package's version and orders them.
- **Releasing the OpenTelemetry module with every release of the go module, as the code generator is with the client's.** Go's minimal version selection already gives a program the newest go module any module requires, so a new otel version would change nothing for its users.
- **Relying on Packagist's GitHub hook.** A hook is delivered once, at the push, so a delivery that fails is mended only by hand on Packagist, while running the release again calls the update API again; and the hook needs Packagist's GitHub integration, with access to the organization's webhooks.
- **`git subtree split`.** It splits this history into the same commits, but it follows every parent of a merge, is a contrib script that not every git installs, and leaves the checks of the mirror it is pushed to to something else; `scripts/mirror.py` is the split and those checks, with their tests, on Python's standard library and git.
- **Mirror tags `v1.2.3`.** Composer names a version by its tag, so `composer.lock`, `InstalledVersions` and an application's SBOM would name `v1.2.3` beside `Mnemic\Version::VERSION` and the package's own purl, which name `1.2.3`.
- **Signing an archive the release writes itself.** Composer installs GitHub's archive of the commit, not one `git archive` writes, so a PHP release's file is the archive Packagist names, downloaded as Composer downloads it.

## Implementation

- `versions.json`: the Mnemic major and every package's version.
- `scripts/release.py`: the packages (`PACKAGES`), where each declares its version and where one names another's (`LINKS`), where the pinned manual's guide states one (`Guide`, `JAVA_GUIDE`), the check (`check`) and the release (`prepare`); `scripts/tag_releases.py`: the tags a commit calls for, in release order (`plan`, each a `Tag`), the guide's refusals among them, which `scripts/check.py` runs and release-tools calls; `scripts/test_release.py`, `scripts/test_tag_releases.py` and `scripts/release_fixtures.py`: their tests, over repositories in miniature.
- `scripts/check.py`: the repository's own checks before a merge (`checks`, `run`), the plan against `origin/main` among them; `scripts/test_check.py`: its tests.
- `scripts/mirror.py`: the split of a package's directory (`split`, `mirror_commit`), the push a release makes to the mirror and the refusal of a diverged one (`plan`), and the check of an archive against its tree (`check_archive`); `scripts/test_mirror.py`: its tests, over throwaway repositories and mirrors. `scripts/composer-archive.sh`: an archive installed as Composer installs a version from Packagist, which the PHP suite and a PHP release run; `scripts/test_pipelines.py`: every pipeline of it reads its writer to the end. `php/.gitattributes`: what the archive holds.
- mnemic/release-tools' suites (`release_tools/products/clients/suites.py` there): each language's suite, the Go suite's comparison of each Go module's licence and notice with the repository's and the TypeScript suite's JSR dry run among them; `typescript/.prettierrc.json`: `jsr.json` formatted as the release script writes it.
- `go/LICENSE`, `go/NOTICE`, `go/otel/LICENSE`, `go/otel/NOTICE`, `python/LICENSE`, `python/NOTICE`, `php/LICENSE`, `php/NOTICE`: the copies each artifact ships; `typescript/packages/*/package.json` copies them at `prepack`. `typescript/packages/client/README.md`, `typescript/packages/codegen/README.md`, `python/README.md` and `php/README.md`: the packages' pages on their registries.

## References

- Semantic Versioning 2.0.0. <https://semver.org/spec/v2.0.0.html>
- Go, *Go Modules Reference*: mapping versions to commits, and a module in a repository's subdirectory. <https://go.dev/ref/mod#vcs-version>
- Go, *Go Modules Reference*: the go-import meta tag and its subdirectory. <https://go.dev/ref/mod#vcs-find>
- Go, *Go Modules Reference*: minimal version selection. <https://go.dev/ref/mod#minimal-version-selection>
- npm, *Generating provenance statements*: provenance only from a supported CI/CD provider. <https://docs.npmjs.com/generating-provenance-statements>
- JSR, *Publishing packages*. <https://jsr.io/docs/publishing-packages>
- PyPI, *API tokens*. <https://pypi.org/help/#apitoken>
- Sonatype, *Publishing By Using the Portal Publisher API*. <https://central.sonatype.org/publish/publish-portal-api/>
- Sonatype, *GPG*: the signature Maven Central requires of every file. <https://central.sonatype.org/publish/requirements/gpg/>
- Cargo, *Publishing on crates.io*. <https://doc.rust-lang.org/cargo/reference/publishing.html>
- Packagist, *About Packagist*: naming packages and protected vendor names, versions from tags, and the update schedule. <https://packagist.org/about>
- Packagist, *API*: authentication, the safe and main API tokens, and updating a package. <https://packagist.org/apidoc>
- Composer, *Repositories*: VCS repositories, dist archives and the `package` repository. <https://getcomposer.org/doc/05-repositories.md>
- Git, *git-archive*: the commit ID as a zip archive's comment, and `export-ignore`. <https://git-scm.com/docs/git-archive>
- Git, *gitattributes*: creating an archive. <https://git-scm.com/docs/gitattributes>
- GitHub, *Downloading source code archives*: the stability of source code archives. <https://docs.github.com/en/repositories/working-with-files/using-files/downloading-source-code-archives>
- GitHub CLI, *gh pr create*. <https://cli.github.com/manual/gh_pr_create>
- Sigstore, *Signing blobs*: `cosign sign-blob` with a key, and its bundle. <https://docs.sigstore.dev/cosign/signing/signing_with_blobs/>
- Sigstore, *Verifying signatures*: `cosign verify-blob` with a key. <https://docs.sigstore.dev/cosign/verifying/verify/>
- CycloneDX, *Specification*. <https://cyclonedx.org/specification/overview/>
- Changesets, *Adding a changeset*. <https://github.com/changesets/changesets/blob/main/docs/adding-a-changeset.md>
