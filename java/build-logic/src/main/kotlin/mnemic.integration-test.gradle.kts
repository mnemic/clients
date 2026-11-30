// SPDX-License-Identifier: Apache-2.0
//
// The `integrationTest` suite of a module: JUnit 5 tests against the live servers MNEMIC_TEST_URL, MNEMIC_TEST_TLS_URL
// and MNEMIC_TEST_TLS_FINGERPRINT name, which fail when a variable is missing. They read the client's test fixtures,
// where `Servers` names the servers, and run after the module's offline tests, never from the cache.

plugins {
    `jvm-test-suite`
}

val libs = the<VersionCatalogsExtension>().named("libs")

testing {
    suites {
        register<JvmTestSuite>("integrationTest") {
            useJUnitJupiter(libs.findVersion("junit").get().requiredVersion)
            dependencies {
                implementation(project())
                implementation(testFixtures(project(":client")))
            }
            targets {
                all {
                    testTask.configure {
                        description = "Runs the integration tests against the servers MNEMIC_TEST_URL, " +
                            "MNEMIC_TEST_TLS_URL and MNEMIC_TEST_TLS_FINGERPRINT name."
                        shouldRunAfter(tasks.named("test"))
                        // A live server's answers are never cached: every run asks it again.
                        outputs.upToDateWhen { false }
                        maxHeapSize = "256m"
                    }
                }
            }
        }
    }
}
