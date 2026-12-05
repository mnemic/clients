#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Installs a Composer archive of mnemic/client as Composer installs a version Packagist lists, whose metadata is the
# tag's composer.json with the version and the archive as its dist: a project that requires the version from that
# metadata alone, with Packagist turned off, then checks that Composer installed mnemic/client and nothing else, at the
# version, and that its code loads and names the same version.
#
#   bash scripts/composer-archive.sh ARCHIVE VERSION [REFERENCE]
#
# REFERENCE is the commit the archive holds, which Packagist records as the dist's reference. Needs composer, php,
# jq, unzip and zipinfo on the PATH. The PHP suite runs it on a `git archive` of php/, as php/AGENTS.md shows, so a file
# the package needs and the archive leaves out fails on the change that leaves it out; the release tooling
# (mnemic/release-tools) runs it on the archive of a PHP release's mirror commit, with that commit as REFERENCE.
set -euo pipefail

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
  echo "usage: composer-archive.sh ARCHIVE VERSION [REFERENCE]" >&2
  exit 2
fi
archive=$(realpath "$1")
version=$2
reference=${3:-}
url="file://$archive"
# Git for Windows names a file /c/...; PHP there reads it as C:/...
if command -v cygpath > /dev/null; then
  url="file:///$(cygpath -m "$archive")"
fi
project=$(mktemp -d)
trap 'rm -rf "$project"' EXIT

# awk reads every name, so zipinfo never writes into a closed pipe, which pipefail would make the line's failure.
top=$(zipinfo -1 "$archive" | awk -F / 'NR == 1 { print $1 }')
unzip -p "$archive" "$top/composer.json" | jq --arg version "$version" --arg url "$url" --arg reference "$reference" '
  {
    name: "mnemic/archive-check",
    description: "Installs a Composer archive of mnemic/client as Composer installs a version from Packagist.",
    type: "project",
    license: "Apache-2.0",
    repositories: [
      {
        type: "package",
        package: (. + {version: $version, dist: ({type: "zip", url: $url} + (if $reference == "" then {} else {reference: $reference} end))})
      },
      {"packagist.org": false}
    ],
    require: {(.name): $version},
    config: {"allow-plugins": false}
  }' > "$project/composer.json"

composer update --working-dir="$project" --no-interaction --no-progress --no-audit

# The program is PHP's, whose variables the shell must leave alone.
# shellcheck disable=SC2016
php -r '
require $argv[1] . "/vendor/autoload.php";
$version = $argv[2];
$root = Composer\InstalledVersions::getRootPackage()["name"];
$installed = array_values(array_diff(Composer\InstalledVersions::getInstalledPackages(), [$root]));
if ($installed !== ["mnemic/client"]) {
    fwrite(STDERR, "The archive installed " . implode(", ", $installed) . ", not mnemic/client alone.\n");
    exit(1);
}
$pretty = Composer\InstalledVersions::getPrettyVersion("mnemic/client");
if ($pretty !== $version || Mnemic\Version::VERSION !== $version) {
    fwrite(STDERR, "Composer installed mnemic/client $pretty, whose Version::VERSION is " . Mnemic\Version::VERSION . ", not $version.\n");
    exit(1);
}
echo "mnemic/client $version installs from the archive alone, and its code loads.\n";
' "$project" "$version"
