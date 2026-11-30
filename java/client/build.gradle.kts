// SPDX-License-Identifier: Apache-2.0
//
// io.mnemic:mnemic-client. Tests that need no server (unit, kit and fuzz) run in `test`; `integrationTest` runs against
// the servers MNEMIC_TEST_URL, MNEMIC_TEST_TLS_URL and MNEMIC_TEST_TLS_FINGERPRINT name, and fails when one is missing.
// The kit loader, the canonical values, the scripted server and the live servers' names every module's tests read are
// test fixtures, never published.

plugins {
    id("mnemic.java-library")
    id("mnemic.publishing")
    `java-test-fixtures`
    id("mnemic.integration-test")
}

description = "The Mnemic client for Java: MQL over Mnemic's wire protocol, with exact values and no runtime dependency."

dependencies {
    // Annotations only, which nothing reads at run time; generated records compile against them.
    api(libs.jspecify)
    testFixturesImplementation(platform(libs.junit.bom))
    testFixturesImplementation(libs.junit.jupiter)
    testFixturesCompileOnly(libs.jspecify)
}

testing {
    suites {
        named<JvmTestSuite>("test") {
            useJUnitJupiter(libs.versions.junit)
            dependencies {
                implementation(testFixtures(project()))
                implementation(libs.jqwik)
            }
        }
    }
}

// MqlTextOwnerTest reads every module's production sources and the fixtures for a second scanner of MQL text, so they
// are inputs of the tests and a change in any module runs it again.
tasks.named<Test>("test") {
    val root = rootProject.layout.projectDirectory
    systemProperty("mnemic.sources", root.asFile.absolutePath)
    listOf(
        "client/src/main",
        "client/src/testFixtures",
        "client-kotlin/src/main",
        "client-opentelemetry/src/main",
        "codegen/src/main",
    ).forEach { tree -> inputs.dir(root.dir(tree)).withPropertyName("audited-" + tree.replace('/', '-')) }
}

// Test fixtures serve this build's tests; they are no part of the published component.
val javaComponent = components["java"] as AdhocComponentWithVariants
javaComponent.withVariantsFromConfiguration(configurations["testFixturesApiElements"]) { skip() }
javaComponent.withVariantsFromConfiguration(configurations["testFixturesRuntimeElements"]) { skip() }
