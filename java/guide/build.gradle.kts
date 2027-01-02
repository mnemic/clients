// SPDX-License-Identifier: Apache-2.0
//
// The Java guide's examples, run as written: `integrationTest` reads the pages of the manual's Clients/Java/ (the
// pinned spec/, or the folder MNEMIC_GUIDE_DIR names) and runs every program in a Gradle project a reader makes from the
// pages, built by this build's wrapper: the README's project, a page's own, or the README's with the build lines a page
// adds, each artifact of this build resolved from a Maven repository of this build's own. It runs each program on the
// test JDK against the servers MNEMIC_TEST_URL, MNEMIC_TEST_TLS_URL and MNEMIC_TEST_TLS_FINGERPRINT name, runs each
// mnemic-codegen command and compares the generated file the page shows. Nothing here is published.

plugins {
    id("mnemic.java-library")
    id("mnemic.integration-test")
}

description = "The Java guide's examples, run against a live server."

// The command-line generator as the one jar a user downloads, which a page's mnemic-codegen command runs.
val codegenJar = configurations.create("codegenJar") {
    isCanBeConsumed = false
    isCanBeResolved = true
    isTransitive = false
}

dependencies {
    codegenJar(project(path = ":codegen", configuration = "standalone"))
}

// The artifacts as a reader's project resolves them, from a Maven repository: a project the guide test builds finds
// io.mnemic:mnemic-* in this one in place of Maven Central, which still serves every other dependency. The repository is
// the guide's own, so a guide run never writes into the staging repository a release uploads.
val guideRepository = layout.buildDirectory.dir("repository")
val repositoryFolder: File = guideRepository.get().asFile
// A snapshot's every publication adds files of its own time stamp, so each run starts from an empty repository.
val cleanGuideRepository = tasks.register<Delete>("cleanGuideRepository") {
    delete(repositoryFolder)
}
val guideArtifacts = listOf(":client", ":client-opentelemetry", ":client-kotlin", ":codegen")
for (path in guideArtifacts) {
    evaluationDependsOn(path)
    project(path).extensions.configure<PublishingExtension> {
        repositories {
            maven {
                name = "guide"
                url = uri(guideRepository)
            }
        }
    }
    project(path).tasks.named("publishMavenPublicationToGuideRepository") {
        dependsOn(cleanGuideRepository)
    }
}

tasks.named<Test>("integrationTest") {
    val generator: FileCollection = codegenJar
    inputs.files(generator).withPropertyName("codegen")
    for (path in guideArtifacts) {
        dependsOn("$path:publishMavenPublicationToGuideRepository")
    }
    val repository = repositoryFolder.absolutePath
    val version = project(":client").version.toString()
    // Every project of the guide is built by the Gradle of this build, through its wrapper.
    val wrapper = rootProject.layout.projectDirectory
        .file(if (System.getProperty("os.name").startsWith("Windows")) "gradlew.bat" else "gradlew")
        .asFile.absolutePath
    // The SHA-256 of every file the reader's projects download too, their Kotlin plugin among them.
    val verification = rootProject.layout.projectDirectory.file("gradle/verification-metadata.xml").asFile.absolutePath
    val guide = providers.environmentVariable("MNEMIC_GUIDE_DIR")
        .orElse(rootProject.layout.projectDirectory.dir("../spec/Clients/Java").asFile.absolutePath)
    jvmArgumentProviders.add(CommandLineArgumentProvider {
        listOf(
            "-Dmnemic.guide.codegen=" + generator.singleFile.absolutePath,
            "-Dmnemic.guide.dir=" + guide.get(),
            "-Dmnemic.guide.repository=" + repository,
            "-Dmnemic.guide.version=" + version,
            "-Dmnemic.guide.gradle=" + wrapper,
            "-Dmnemic.guide.verification=" + verification,
        )
    })
    maxHeapSize = "1g"
}
