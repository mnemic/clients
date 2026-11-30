// SPDX-License-Identifier: Apache-2.0
//
// io.mnemic:mnemic-client-kotlin: coroutines over the client's blocking API, each blocking call on a virtual thread of its
// own. The tests run it against the client's scripted server and against the live servers.

plugins {
    id("mnemic.kotlin-library")
    id("mnemic.publishing")
    id("mnemic.integration-test")
}

description = "Kotlin coroutines for the Mnemic client: suspend functions, flows of rows and notifications, and a " +
    "transaction builder."

dependencies {
    api(project(":client"))
    api(libs.kotlinx.coroutines.core)
    compileOnly(libs.jspecify)
    testImplementation(testFixtures(project(":client")))
}

testing {
    suites {
        named<JvmTestSuite>("test") {
            useJUnitJupiter(libs.versions.junit)
            dependencies {
                implementation("org.jetbrains.kotlin:kotlin-test-junit5")
            }
        }
        named<JvmTestSuite>("integrationTest") {
            dependencies {
                implementation("org.jetbrains.kotlin:kotlin-test-junit5")
            }
        }
    }
}

// Its name as an automatic module; the Kotlin compiler writes no module descriptor the Java one can read alongside it.
tasks.jar {
    manifest {
        attributes("Automatic-Module-Name" to "io.mnemic.client.kotlin")
    }
}
