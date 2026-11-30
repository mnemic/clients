// SPDX-License-Identifier: Apache-2.0
//
// Writes the CycloneDX SBOM of every artifact the Java build publishes, without the build depending on the plugin:
// the Java release workflow runs `./gradlew --init-script <this file> cyclonedxDirectBom`. Each SBOM names its artifact
// as its POM does and lists the runtime dependencies an application resolves with it, at
// <project>/build/reports/cyclonedx-direct/bom.json.

import org.cyclonedx.gradle.CyclonedxDirectTask
import org.cyclonedx.gradle.CyclonedxPlugin
import org.cyclonedx.model.Component

initscript {
    repositories {
        gradlePluginPortal()
    }
    dependencies {
        classpath("org.cyclonedx.bom:org.cyclonedx.bom.gradle.plugin:3.6.0")
    }
}

rootProject {
    apply<CyclonedxPlugin>()
}

allprojects {
    afterEvaluate {
        val publication = extensions.findByType<PublishingExtension>()?.publications?.findByName("maven") as MavenPublication?
        tasks.withType<CyclonedxDirectTask>().configureEach {
            // A project that publishes nothing, the root among them, has no SBOM of its own.
            enabled = publication != null
            if (publication != null) {
                componentGroup = publication.groupId
                componentName = publication.artifactId
                componentVersion = publication.version
                projectType = Component.Type.LIBRARY
                includeConfigs = listOf("runtimeClasspath")
            }
        }
    }
}
