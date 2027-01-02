// SPDX-License-Identifier: Apache-2.0
//
// The conventions of every Java library in this build: Java 21 bytecode compiled by a JDK 21 toolchain under Error Prone
// and NullAway, formatting by palantir-java-format through Spotless, Checkstyle for what a formatter cannot decide (a
// block around every control-flow body, the SPDX line), JUnit 5 tests on the JDK `-PtestJdk` names (21 by default), and
// the sources and Javadoc jars Maven Central requires.

import net.ltgt.gradle.errorprone.CheckSeverity
import net.ltgt.gradle.errorprone.errorprone

plugins {
    `java-library`
    checkstyle
    id("com.diffplug.spotless")
    id("net.ltgt.errorprone")
}

val libs = the<VersionCatalogsExtension>().named("libs")

fun version(name: String): String = libs.findVersion(name).get().requiredVersion

fun library(name: String): Provider<MinimalExternalModuleDependency> = libs.findLibrary(name).get()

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

dependencies {
    errorprone(library("errorprone-core"))
    errorprone(library("nullaway"))
    compileOnly(library("jspecify"))
    testCompileOnly(library("jspecify"))
}

// A module records its release, which OpenTelemetry reports as the instrumentation scope's version.
tasks.named<JavaCompile>("compileJava") {
    options.javaModuleVersion = provider { project.version.toString() }
}

// A jar on the class path, which carries no module version, records its release in its manifest.
tasks.named<Jar>("jar") {
    manifest {
        attributes(mapOf("Implementation-Version" to provider { project.version.toString() }))
    }
}

tasks.withType<JavaCompile>().configureEach {
    options.release = javaRelease
    options.encoding = "UTF-8"
    options.compilerArgs.addAll(listOf("-Xlint:all,-processing,-requires-automatic", "-Werror", "-parameters"))
    options.errorprone {
        disableWarningsInGeneratedCode = true
        allErrorsAsWarnings = false
        error("NullAway")
        option("NullAway:OnlyNullMarked", "true")
        option("NullAway:JSpecifyMode", "true")
        option("NullAway:CheckOptionalEmptiness", "true")
    }
}

// NullAway holds the published code to its annotations; tests, test fixtures and integration tests hand nulls to the
// API on purpose, to check it refuses them.
tasks.withType<JavaCompile>().matching { it.name != "compileJava" }.configureEach {
    options.errorprone.check("NullAway", CheckSeverity.OFF)
}

tasks.withType<Javadoc>().configureEach {
    (options as StandardJavadocDocletOptions).apply {
        encoding = "UTF-8"
        addBooleanOption("Xdoclint:all,-missing", true)
        addBooleanOption("html5", true)
    }
}

tasks.withType<Test>().configureEach {
    useJUnitPlatform()
    javaLauncher = javaToolchains.launcherFor {
        languageVersion = testJdk.map(JavaLanguageVersion::of)
    }
    val spec = rootProject.layout.projectDirectory.dir("../spec")
    systemProperty("mnemic.spec", spec.asFile.absolutePath)
    // The tests read the pinned kit, the shared Unicode tables and the scenarios every client plays when they run, so all
    // are inputs: a moved pin, a regenerated table or a changed scenario runs them again rather than taking an earlier
    // result from the cache.
    inputs.dir(spec.dir("Protocol/Conformance"))
        .withPathSensitivity(PathSensitivity.RELATIVE)
        .withPropertyName("kit")
    inputs.dir(rootProject.layout.projectDirectory.dir("../unicode"))
        .withPathSensitivity(PathSensitivity.RELATIVE)
        .withPropertyName("unicode")
    inputs.dir(rootProject.layout.projectDirectory.dir("../scenarios"))
        .withPathSensitivity(PathSensitivity.RELATIVE)
        .withPropertyName("scenarios")
    // The stress tests race as often as MNEMIC_STRESS_ITERATIONS says, so a run asking for another count runs them again.
    inputs.property("stressIterations", providers.environmentVariable("MNEMIC_STRESS_ITERATIONS").orElse(""))
    testLogging {
        events("failed", "skipped")
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
    }
}

checkstyle {
    toolVersion = version("checkstyle")
    configDirectory = rootProject.layout.projectDirectory.dir("config/checkstyle")
    isIgnoreFailures = false
    maxWarnings = 0
}

spotless {
    java {
        target("src/*/java/**/*.java")
        palantirJavaFormat(version("palantir-java-format"))
        removeUnusedImports()
        trimTrailingWhitespace()
        endWithNewline()
    }
}
