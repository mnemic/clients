// SPDX-License-Identifier: Apache-2.0
//
// Maven Central's requirements for a library of this build: a POM with the licence, the developers and the source
// repository, sources and Javadoc jars, and signatures. `publish` writes the publication to a local staging repository,
// build/staging-deploy, which a release uploads to Central; nothing here uploads. Signing runs only when the
// in-memory key `signingKey` (with `signingPassword`) is given, as a release does through ORG_GRADLE_PROJECT_ variables.

plugins {
    `maven-publish`
    signing
}

group = "io.mnemic"
base.archivesName = "mnemic-" + project.name
version = providers.gradleProperty("releaseVersion").getOrElse("0.1.0-SNAPSHOT")

// Each artifact's name in its POM.
val artifactNames = mapOf(
    "client" to "Mnemic client for Java",
    "client-opentelemetry" to "Mnemic client for Java: OpenTelemetry",
    "client-kotlin" to "Mnemic client for Kotlin",
    "codegen" to "Mnemic code generator for Java",
)

publishing {
    publications {
        register<MavenPublication>("maven") {
            from(components["java"])
            artifactId = "mnemic-" + project.name
            pom {
                name = artifactNames.getValue(project.name)
                description = provider { project.description }
                url = "https://github.com/mnemic/clients"
                inceptionYear = "2026"
                licenses {
                    license {
                        name = "Apache-2.0"
                        url = "https://www.apache.org/licenses/LICENSE-2.0.txt"
                        distribution = "repo"
                    }
                }
                developers {
                    developer {
                        id = "mnemic"
                        name = "Mnemic"
                        organization = "Mnemic"
                        organizationUrl = "https://mnemic.io"
                    }
                }
                scm {
                    url = "https://github.com/mnemic/clients"
                    connection = "scm:git:https://github.com/mnemic/clients.git"
                    developerConnection = "scm:git:ssh://git@github.com/mnemic/clients.git"
                }
                issueManagement {
                    system = "GitHub"
                    url = "https://github.com/mnemic/clients/issues"
                }
            }
        }
    }
    repositories {
        maven {
            name = "staging"
            url = uri(rootProject.layout.buildDirectory.dir("staging-deploy"))
        }
    }
}

val signingKey = providers.gradleProperty("signingKey")
val signingPassword = providers.gradleProperty("signingPassword")

signing {
    isRequired = signingKey.isPresent
    if (signingKey.isPresent) {
        useInMemoryPgpKeys(signingKey.get(), signingPassword.orNull)
    }
    sign(publishing.publications["maven"])
}
