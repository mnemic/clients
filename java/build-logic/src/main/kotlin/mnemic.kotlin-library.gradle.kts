// SPDX-License-Identifier: Apache-2.0
//
// The conventions of every Kotlin library in this build: Kotlin compiled by a JDK 21 toolchain to Java 21 bytecode in
// explicit-API mode, with every warning an error and JSpecify's nullness read strictly; formatting by ktfmt through
// Spotless and a check of what ktfmt cannot decide (the SPDX line, a block around every control-flow body); JUnit 5 tests
// on the JDK `-PtestJdk` names (21 by default); and the sources jar and a Javadoc jar of Dokka's pages Maven Central
// requires.

import io.mnemic.build.KotlinSourceRules
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    `java-library`
    id("org.jetbrains.kotlin.jvm")
    id("org.jetbrains.dokka")
    id("com.diffplug.spotless")
}

val libs = the<VersionCatalogsExtension>().named("libs")

fun version(name: String): String = libs.findVersion(name).get().requiredVersion

val javaRelease = version("java").toInt()
val testJdk = providers.gradleProperty("testJdk").map(String::toInt).orElse(javaRelease)

java {
    toolchain {
        languageVersion = JavaLanguageVersion.of(javaRelease)
    }
    withSourcesJar()
    withJavadocJar()
}

// The versions gradle.lockfile holds are the only ones a configuration resolves to (AGENTS.md says how to renew them).
dependencyLocking {
    lockAllConfigurations()
    lockMode = LockMode.STRICT
}

kotlin {
    explicitApi()
    compilerOptions {
        jvmTarget = JvmTarget.fromTarget(javaRelease.toString())
        allWarningsAsErrors = true
        freeCompilerArgs.addAll("-Xjdk-release=$javaRelease", "-Xjspecify-annotations=strict")
    }
}

// A Kotlin library's Javadoc jar holds Dokka's pages, since javadoc reads no Kotlin.
tasks.named<Jar>("javadocJar") {
    from(tasks.named("dokkaGeneratePublicationHtml"))
}

tasks.withType<Test>().configureEach {
    useJUnitPlatform()
    javaLauncher = javaToolchains.launcherFor {
        languageVersion = testJdk.map(JavaLanguageVersion::of)
    }
    testLogging {
        events("failed", "skipped")
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
    }
}

spotless {
    kotlin {
        target("src/*/kotlin/**/*.kt")
        ktfmt(version("ktfmt")).kotlinlangStyle().configure {
            it.setMaxWidth(120)
        }
        trimTrailingWhitespace()
        endWithNewline()
    }
}

val kotlinSourceRules = tasks.register<KotlinSourceRules>("kotlinSourceRules") {
    description = "Checks every Kotlin file starts with the SPDX line and every control-flow body is a block."
    group = LifecycleBasePlugin.VERIFICATION_GROUP
    sources.from(fileTree("src") { include("*/kotlin/**/*.kt") })
}

tasks.named("check") {
    dependsOn(kotlinSourceRules)
}
