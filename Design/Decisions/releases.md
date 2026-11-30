# Releases

## Context

This repository publishes eight packages to seven registries: `@mnemic/client` and `@mnemic/codegen` to npm and JSR, `mnemic` to PyPI, the Go modules `mnemic.io/go` and `mnemic.io/go/otel` through the Go module proxy, the Java build's artifacts (`io.mnemic:mnemic-client` and the artifacts beside it) to Maven Central, the Rust workspace's crates to crates.io, and `mnemic/client` to Packagist. Each registry has its own publishing path: npm, JSR, PyPI and crates.io accept a GitHub Actions OIDC token in place of a stored credential and record where a version was built; Maven Central takes a signed bundle through the Central Portal with a user token; Go has no upload at all, since the proxy fetches a version from its tag, and a module in a repository's subdirectory is versioned only by tags prefixed with that directory. Packagist has no upload either, and no trusted publishing: it reads a package's versions from the tags of a repository whose root holds the package's `composer.json`, never from a subdirectory, and is told to read through a GitHub hook or its update API; Composer installs a version from the archive GitHub generates of the tag's commit, which leaves out what the tree's `.gitattributes` marks `export-ignore`, whose file contents GitHub keeps for a commit but whose compression it may change, and of which Packagist records no checksum. A registry never replaces a version once published, and a Go tag is public the moment it is pushed. The packages declare their versions in different files, and two declare none: a Go module's version is its tag, and the Java build takes its version as a property when it builds. They depend on each other: the TypeScript code generator pins the client exactly, the OpenTelemetry Go module requires the client module, and the Java build's and the Rust workspace's artifacts name each other's exact versions. Work lands on `main` as one squash commit per pull request, whose message is the pull request's title, a plain-prose headline that names no change type. A tag or a pull request that a workflow makes with `GITHUB_TOKEN` starts no other workflow.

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

A release is prepared by `scripts/release.py`, named packages and either the part of the version to raise or the exact version, which a maintainer runs locally or through the `Release pull request` workflow. It refuses a tree whose files disagree with `versions.json`, and a version that is not above the package's or whose major is not the Mnemic major, unless it is told that Mnemic's major changed. It moves what must move with a package: a release of the client raises the code generator's pin and releases the code generator with a patch, since an exact npm pin otherwise installs a second copy of the client; a release of the go module raises the OpenTelemetry module's require without releasing it, since Go's minimal version selection gives a program the newest version any module requires. It writes each version as the file already holds it, JSON in the form `JSON.stringify` writes and every other file one line at a time, reads every version back from the new texts, and writes nothing unless every file can be written. It opens an entry for each released package at the top of the package's `CHANGELOG.md`, which the author writes on the pull request in place of the line the script leaves. The workflow commits the release under the plain-prose title the script composes, which names every package and version it releases, and opens the pull request through the release app's token, so the pull request runs its checks.

### A merge is tagged in release order

`tag-releases.yml` compares `versions.json` before and after each push to `main`, and `scripts/tag_releases.py` works out a tag for every package whose version changed, refusing a release the rules refuse: a version going down or not of the Mnemic major, a version not above the package's last tag or already tagged at another commit, a `CHANGELOG.md` that does not open with a filled-in entry for the version, a version file that disagrees with `versions.json`, a Java release whose guide in the pinned manual (`spec/Clients/Java/`, the `spec` submodule checked out at its pin) states another version, or none, in any coordinate or file name a reader copies, and a package that names a version of another which is neither tagged nor tagged before it by the same commit. The guide is the manual's, so the release script never writes it: a Java release pull request moves the `spec` pin to a manual whose guide names the new version, since the Java build declares its version in no file a reader sees. The tags are created in release order through the release app's installation token, so that each starts its package's release workflow, each with a draft GitHub release whose notes are the changelog entry; a rerun keeps the tags already at the commit. On a pull request, the same script checks what the merge would release, so a refusal shows before the merge. The app's key is a secret of the `release` environment, which only `main` may use.

### A tag runs its ecosystem's release workflow

Each ecosystem has one release workflow, started by its packages' tags, or by hand on a tag to release it again: `release-typescript.yml`, `release-python.yml`, `release-go.yml`, `release-java.yml`, `release-rust.yml` and `release-php.yml`. Each runs the same jobs in order:

1. It reads the package and the version from the tag and refuses any other ref.
2. It runs its language's CI workflow, unchanged, at the tag, so a package is released only from a commit whose whole test job passes there, the integration tests against the server of the pinned manual included.
3. It builds the package once from the tag, refuses a version file that disagrees with the tag, and writes the package's CycloneDX SBOM.
4. It attests the built files' build provenance (SLSA provenance signed through Sigstore and stored by GitHub, which `gh attestation verify` checks) and their SBOM.
5. It publishes exactly those files to each registry, one job per registry, each in an environment of its own whose protection rules gate it.
6. It attaches the files and their SBOM to the tag's draft GitHub release and publishes the release, which is then never the repository's latest, since every package has releases of its own. A release page therefore appears only once every registry has the version, and with GitHub's immutable releases enabled it stays as published.

Every workflow grants nothing at the top and each job only what it needs: an OIDC token only to a job that attests or publishes, a secret only inside an environment, writing contents only to the GitHub release job. Every action is pinned to the commit of its release, named in a comment, no release job restores a cache, and no checkout keeps its credentials.

### Each registry's path and provenance

- **npm** receives the tarball the build packed through trusted publishing: npm takes the publishing job's OIDC token in place of a credential and publishes the package's provenance, which binds the tarball to the workflow run. npm trusts a workflow only for a package that exists, so a package's first version is staged with a stage-only token, `NPM_STAGE_TOKEN`, and becomes installable when a maintainer approves it on npmjs.com. Each package's `README.md` is its page.
- **JSR** receives the package's TypeScript source from the tag through `deno publish` with the job's OIDC token, type-checks it by its `jsr.json` alone, as a JSR consumer resolves it, and records its provenance in Sigstore's transparency log; the Deno CI job dry-runs the client's publication on every change, while the code generator's would fail until JSR has the client version it pins.
- **PyPI** receives the wheel and the sdist, which carry the licence, the notice and the README, through Trusted Publishing with `pypa/gh-action-pypi-publish`, which also signs a PEP 740 attestation of each file with the job's identity; a project's first version uses a pending publisher.
- **Go** has nothing uploaded: the tag is the release. The workflow requests the version from `proxy.golang.org` and builds the module as a program that depends on it does, so the proxy and the checksum database hold the version and its hash from then on; it attests the module zip the proxy serves. Because a program that depends on `mnemic.io/go/otel` reads its require of `mnemic.io/go` and never its replace, the release script writes the go module's version into that require whenever the go module is released, the tag workflow tags the OpenTelemetry module only once that version is tagged, and the release workflow checks the tag exists before it requests the version. Each module carries copies of the repository's `LICENSE` and `NOTICE`, since a module holds only its own directory and pkg.go.dev shows no documentation without a licence.
- **Maven Central** receives the build's staging repository through the Central Portal's publisher API with a user token and automatic publishing, after the Maven Central job, the only one that holds the release key, signs every staged file; the job waits until Maven Central reports the deployment published.
- **crates.io** receives the crates through trusted publishing, the job's OIDC token exchanged for a token that is revoked when the job ends, with `cargo publish --workspace` publishing them in dependency order; a release that brings a crate new to crates.io publishes with `CARGO_BOOTSTRAP_TOKEN` instead, since crates.io trusts a workflow only for a crate that exists. `cargo publish` packages each crate again, so the workflow attests the crates crates.io then serves, each checked against the checksum crates.io's index records.
- **Packagist** has nothing uploaded either: it reads `mnemic/client` from `mnemic/client-php`, a public, read-only mirror whose history is `php/`'s and which only the release workflow writes. `scripts/mirror.py` splits the first-parent history of `main` into one mirror commit for every commit that changed `php/`, holding `php/`'s tree at that commit, with the source commit's author, committer, encoding and message byte for byte and the previous mirror commit as its one parent, so a release's mirror commit is a function of the source commits alone: every job of the workflow computes it again and refuses to go on unless it names the same commit, and the plan refuses a mirror whose `main` is no commit of the split, whose tag is not the split of the release tag of its version, or which holds any other branch. Before anything is pushed, the build job archives the mirror commit as GitHub does, checks the archive against `php/` at the tag, every file `git archive` keeps byte for byte with its executable bit and nothing else, installs it with Composer as Packagist presents a version, and writes its SBOM with the CycloneDX Composer plugin. The publishing job, in the `packagist` environment, pushes the mirror's `main` and the version's tag atomically and never forced, through a token of the mirror app, a GitHub App installed on the mirror alone, minted for contents and revoked when the job ends, and then asks Packagist to read the mirror through its update API with the account's safe API token, which can do nothing else. The workflow then waits until Packagist lists the version at the mirror commit, downloads the archive Packagist names as its dist, as Composer does, checks it against `php/` again, and attests it with its SBOM. A mirror tag is the bare version, `1.2.3`, so the version Composer records is the one `Mnemic\Version::VERSION`, the SBOM and its purl name. Composer checks no provenance itself: a user verifies the GitHub release's archive with `gh attestation verify`, reads in its zip comment the mirror commit that `composer.lock` records as the version's reference, can compute that commit again from this repository with `scripts/mirror.py split`, and checks any copy of the archive against `php/` at the tag with `scripts/mirror.py check-archive`, whose contents GitHub keeps for the commit even where its bytes change. `php/.gitattributes` keeps the code, the manifest, the licence, the notice, the README and the changelog in the archive and leaves out everything else at the package's top, and the PHP CI workflow checks and installs the archive of `php/` on every change.

## Consequences

- Nothing is released until a maintainer prepares a release, and a commit's headline decides nothing about it; the release's own commit names every package and version it releases.
- Changelogs are written by people, once per release, at the pull request that releases it, rather than collected from commit headlines.
- `versions.json` repeats what the version files hold, and the check on every pull request keeps them equal: a version edited by hand in one file fails until the release script writes it everywhere.
- A release that fails after its tag leaves the draft release and every registry that already published untouched: the maintainer reruns its failed jobs. A defect found in a published version is fixed in the next patch, and a Go version by retracting it in the next one.
- A new npm package or crate is released once with its bootstrap token, after which the maintainer trusts the release workflow for it and removes the token.
- The Java artifacts, and the Rust crates, are released together even when only one of them changed, and the code generator is released with every release of the client.
- Each of the two TypeScript tags of one release runs the whole TypeScript workflow, so a release of both runs it twice.
- `jsr.json` is formatted as `JSON.stringify` writes it, through a Prettier override, because that is how the release script writes it back.
- A PHP version is public once the mirror's tag is pushed, as a Go version is once its tag is, so everything that can refuse it runs before the push, and a defect found after it is fixed by the next patch.
- The mirror moves only at releases, so its `main` is the latest PHP release; a rewrite of this repository's history makes every later PHP release refuse, until the mirror is replaced.
- Composer downloads GitHub's archive of the mirror commit, whose bytes GitHub may change while keeping its contents, so a later download verifies by its contents against `php/` at the tag, and the attested bytes are those on the GitHub release.
- The first PHP release stops after its push, until the owner submits the mirror to Packagist and reruns the job.

## Rejected alternatives

- **release-please, with Conventional Commits titles.** It releases only what it can classify by a type prefix on each headline (`feat:`, `fix:`), and this repository's headlines are plain prose that name no type; adopting the prefixes for it was rejected, and without them it releases nothing. Its `python` and `rust` strategies also start a package at 0.1.0 and miss a Cargo workspace's inherited version.
- **Changesets-style files, one per change, naming the packages and the bump and collected at release time.** Every change would carry a release file and the repository a tool to collect them, for releases that are rare, per package and decided by a maintainer; a release prepared at once, its changelog written by its author, says the same with no file between releases.
- **Versions from tags alone, without `versions.json`.** A Go module and the Java build have no file that holds their version, so the merge of their release would change nothing the tag workflow could read; one manifest lists every package's version and orders them.
- **Releasing the OpenTelemetry module with every release of the go module, as the code generator is with the client's.** Go's minimal version selection already gives a program the newest go module any module requires, so a new otel version would change nothing for its users.
- **One release workflow for every registry.** Rejected because every trusted publisher would trust the same file, and every registry's job would sit beside every other's; a workflow per ecosystem lets each registry trust only the workflow that publishes to it, with that ecosystem's toolchain and nothing else.
- **Publishing in the tag workflow, gated on its plan.** Every registry would trust a workflow that runs on every push to `main`, and a release could not be run again from its tag.
- **Signing in the Gradle build.** The build job would hold the release key; signing the staged files in the job that uploads them keeps the key in the one environment that needs it.
- **Staging every npm version for approval on npmjs.com.** The `npm` environment's protection rules already gate the publishing job before it runs, and a staged version would wait for a second approval while JSR and the GitHub release went ahead.
- **Pushing the mirror with the release app's token.** The release app is the one identity the tag ruleset lets create release tags in this repository, and its key in an environment that tags may use would let a compromised PHP release mint tokens that tag any package here; the mirror app is installed on the mirror alone and can write nothing else.
- **A deploy key of the mirror.** It reaches the mirror alone too, but it is a credential git sends as it is, valid until someone removes it, while the mirror app's key only mints tokens that expire within the hour, are revoked when the job ends, and name the app in the mirror's rulesets and audit log.
- **Relying on Packagist's GitHub hook.** A hook is delivered once, at the push, so a delivery that fails is mended only by hand on Packagist, while a rerun of the publishing job calls the update API again; and the hook needs Packagist's GitHub integration, with access to the organization's webhooks.
- **`git subtree split`.** It splits this history into the same commits, but it follows every parent of a merge, is a contrib script that not every git installs, and leaves the checks of the mirror it is pushed to to something else; `scripts/mirror.py` is the split and those checks, with their tests, on Python's standard library and git.
- **Mirror tags `v1.2.3`.** Composer names a version by its tag, so `composer.lock`, `InstalledVersions` and an application's SBOM would name `v1.2.3` beside `Mnemic\Version::VERSION` and the package's own purl, which name `1.2.3`.
- **Attesting an archive the workflow writes itself.** Composer installs GitHub's archive of the commit, not one `git archive` writes here, so the workflow attests the archive Packagist names, downloaded as Composer downloads it.

## Implementation

- `versions.json`: the Mnemic major and every package's version.
- `scripts/release.py`: the packages (`PACKAGES`), where each declares its version and where one names another's (`LINKS`), where the pinned manual's guide states one (`Guide`, `JAVA_GUIDE`), the check (`check`) and the release (`prepare`); `scripts/tag_releases.py`: the tags a commit calls for (`plan`), the guide's refusals among them; `scripts/test_release.py`, `scripts/test_tag_releases.py` and `scripts/release_fixtures.py`: their tests, over repositories in miniature.
- `.github/workflows/release.yml`: the release pull request; `.github/workflows/tag-releases.yml`: the check on pull requests and the tags on `main`, both through the release app's token where they write.
- `.github/workflows/release-typescript.yml`, `release-python.yml`, `release-go.yml`, `release-java.yml`, `release-rust.yml`, `release-php.yml`: a release per tag, each calling its language's CI workflow through `workflow_call`.
- `scripts/mirror.py`: the split of a package's directory (`split`, `mirror_commit`), the push a release makes to the mirror and the refusal of a diverged one (`plan`), and the check of an archive against its tree (`check_archive`); `scripts/test_mirror.py`: its tests, over throwaway repositories and mirrors. `.github/release/composer-archive.sh`: an archive installed as Composer installs a version from Packagist, which the PHP CI workflow and the release run. `php/.gitattributes`: what the archive holds.
- `.github/workflows/github-release.yml`: the reusable last job, attaching the run's `release-*` artifacts and publishing the draft release.
- `.github/release/cyclonedx.init.gradle.kts` and `.github/release/maven-sbom.jq`: the Java artifacts' SBOMs, from the CycloneDX Gradle plugin applied from outside the build, named as Maven Central names the artifacts.
- `.github/workflows/go.yml`: each Go module's licence; `.github/workflows/typescript.yml`: the client's JSR dry run; `typescript/.prettierrc.json`: `jsr.json` formatted as the release script writes it.
- `go/LICENSE`, `go/NOTICE`, `go/otel/LICENSE`, `go/otel/NOTICE`, `python/LICENSE`, `python/NOTICE`, `php/LICENSE`, `php/NOTICE`: the copies each artifact ships; `typescript/packages/*/package.json` copies them at `prepack`. `typescript/packages/client/README.md`, `typescript/packages/codegen/README.md`, `python/README.md` and `php/README.md`: the packages' pages on their registries.

## References

- Semantic Versioning 2.0.0. <https://semver.org/spec/v2.0.0.html>
- Go, *Go Modules Reference*: mapping versions to commits, and a module in a repository's subdirectory. <https://go.dev/ref/mod#vcs-version>
- Go, *Go Modules Reference*: the go-import meta tag and its subdirectory. <https://go.dev/ref/mod#vcs-find>
- Go, *Go Modules Reference*: minimal version selection. <https://go.dev/ref/mod#minimal-version-selection>
- npm, *Trusted publishing for npm packages*. <https://docs.npmjs.com/trusted-publishers>
- npm, *Staged publishing*. <https://docs.npmjs.com/staged-publishing>
- JSR, *Publishing packages*: publishing from GitHub Actions. <https://jsr.io/docs/publishing-packages>
- PyPI, *Trusted Publishers*. <https://docs.pypi.org/trusted-publishers/>
- PEP 740, *Index support for digital attestations*. <https://peps.python.org/pep-0740/>
- Sonatype, *Publishing By Using the Portal Publisher API*. <https://central.sonatype.org/publish/publish-portal-api/>
- crates.io, *Trusted Publishing*. <https://crates.io/docs/trusted-publishing>
- Rust RFC 3691, *Trusted Publishing for crates.io*. <https://rust-lang.github.io/rfcs/3691-trusted-publishing-cratesio.html>
- Packagist, *About Packagist*: naming packages and protected vendor names, versions from tags, and the update schedule. <https://packagist.org/about>
- Packagist, *API*: authentication, the safe and main API tokens, and updating a package. <https://packagist.org/apidoc>
- Composer, *Repositories*: VCS repositories, dist archives and the `package` repository. <https://getcomposer.org/doc/05-repositories.md>
- Git, *git-archive*: the commit ID as a zip archive's comment, and `export-ignore`. <https://git-scm.com/docs/git-archive>
- Git, *gitattributes*: creating an archive. <https://git-scm.com/docs/gitattributes>
- GitHub, *Downloading source code archives*: the stability of source code archives. <https://docs.github.com/en/repositories/working-with-files/using-files/downloading-source-code-archives>
- GitHub, *Generating an installation access token for a GitHub App*. <https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app>
- GitHub, *About rulesets*. <https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets>
- CycloneDX, *cyclonedx-php-composer*. <https://github.com/CycloneDX/cyclonedx-php-composer>
- GitHub, *Using artifact attestations to establish provenance for builds*. <https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds>
- SLSA, *Build Provenance v1*. <https://slsa.dev/spec/v1.0/provenance>
- CycloneDX, *Specification*. <https://cyclonedx.org/specification/overview/>
- GitHub, *Immutable releases*. <https://docs.github.com/en/code-security/supply-chain-security/understanding-your-software-supply-chain/immutable-releases>
- GitHub, *Triggering a workflow from a workflow*: events `GITHUB_TOKEN` causes start no workflow. <https://docs.github.com/en/actions/using-workflows/triggering-a-workflow#triggering-a-workflow-from-a-workflow>
- Changesets, *Adding a changeset*. <https://github.com/changesets/changesets/blob/main/docs/adding-a-changeset.md>
