// SPDX-License-Identifier: Apache-2.0

pluginManagement {
    includeBuild("build-logic")
}

// Each project's plugins resolve to what its buildscript-gradle.lockfile holds.
gradle.lifecycle.beforeProject {
    buildscript.configurations.named("classpath") {
        resolutionStrategy.activateDependencyLocking()
    }
}

dependencyResolutionManagement {
    repositoriesMode = RepositoriesMode.FAIL_ON_PROJECT_REPOS
    repositories {
        mavenCentral()
    }
}

rootProject.name = "mnemic-java"

include("client", "client-opentelemetry", "client-kotlin", "codegen", "guide")
