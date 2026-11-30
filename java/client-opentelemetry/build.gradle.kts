// SPDX-License-Identifier: Apache-2.0
//
// io.mnemic:mnemic-client-opentelemetry: the client's Instrumentation over the OpenTelemetry API, the one artifact of the
// build that depends on it. The tests run it against the SDK's in-memory exporters, with the client's scripted server and with the live servers.

plugins {
    id("mnemic.java-library")
    id("mnemic.publishing")
    id("mnemic.integration-test")
}

description = "OpenTelemetry for the Mnemic Java client: spans and metrics by the database-client semantic conventions."

dependencies {
    api(project(":client"))
    // The API at its own version, which the POM names, so an application's dependency management decides the rest.
    api(libs.opentelemetry.api)
    testImplementation(testFixtures(project(":client")))
    testImplementation(platform(libs.opentelemetry.bom))
    testImplementation(libs.opentelemetry.sdk)
    testImplementation(libs.opentelemetry.sdk.testing)
    "integrationTestImplementation"(platform(libs.opentelemetry.bom))
    "integrationTestImplementation"(libs.opentelemetry.sdk)
    "integrationTestImplementation"(libs.opentelemetry.sdk.testing)
}

testing {
    suites {
        named<JvmTestSuite>("test") {
            useJUnitJupiter(libs.versions.junit)
        }
    }
}

// The OpenTelemetry jars are automatic modules, which this module requires transitively since its API names them.
tasks.named<JavaCompile>("compileJava") {
    options.compilerArgs.add("-Xlint:-requires-transitive-automatic")
}
