# SPDX-License-Identifier: Apache-2.0
#
# Names the Java build's own artifacts in a CycloneDX SBOM of the CycloneDX Gradle plugin as Maven Central knows them.
# The plugin names a project dependency after its Gradle project (io.mnemic:client) and marks every artifact of the
# build with a project_path qualifier; this filter gives each the artifact ID its publication has (mnemic-client) and
# drops the qualifier, which names nothing outside the build. $names maps a project path (":client") to its artifact ID,
# read from the SBOMs' own subjects.

def project_path: capture("project_path=(?<path>[^&]+)").path | gsub("%3A"; ":");

def named:
  if test("project_path=") then
    project_path as $path
    | (if $names[$path] then sub("io\\.mnemic/[^@/]+@"; "io.mnemic/" + $names[$path] + "@") else . end)
    | sub("[?&]project_path=[^&]*$"; "")
    | sub("project_path=[^&]*&"; "")
  else
    .
  end;

def component:
  (if (.purl // "" | test("project_path=")) and $names[.purl | project_path] then .name = $names[.purl | project_path] else . end)
  | (if ."bom-ref" then ."bom-ref" |= named else . end)
  | (if .purl then .purl |= named else . end);

.metadata.component |= component
| .components = ((.components // []) | map(component))
| .dependencies = ((.dependencies // []) | map(.ref |= named | (if .dependsOn then .dependsOn |= map(named) else . end)))
