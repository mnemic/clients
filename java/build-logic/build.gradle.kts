// SPDX-License-Identifier: Apache-2.0

// kotlin-dsl itself resolves to what buildscript-gradle.lockfile holds.
buildscript {
    configurations.classpath {
        resolutionStrategy.activateDependencyLocking()
    }
}

plugins {
    `kotlin-dsl`
}

// The versions gradle.lockfile holds are the only ones a configuration resolves to (AGENTS.md says how to renew them).
dependencyLocking {
    lockAllConfigurations()
    lockMode = LockMode.STRICT
}

dependencies {
    implementation(libs.spotless.gradle)
    implementation(libs.errorprone.gradle)
    implementation(libs.kotlin.gradle)
    implementation(libs.dokka.gradle)
}
