// SPDX-License-Identifier: Apache-2.0
//
// io.mnemic:mnemic-codegen: the command mnemic-codegen and its library, which read a database's catalog over MQL and
// write Java records of its collections. Besides its jar, which depends on the client, it publishes a standalone jar
// holding the client too, which runs as `java -jar`. The tests generate from the catalog every client's generator is
// tested on, recorded in src/test/resources, and compare the golden file, which the integration tests compile and
// decode a live server's rows with.

import net.ltgt.gradle.errorprone.errorprone

plugins {
    id("mnemic.java-library")
    id("mnemic.publishing")
    id("mnemic.integration-test")
}

description = "The Mnemic code generator for Java: records of a database's collections, from its catalog."

dependencies {
    api(project(":client"))
    testImplementation(testFixtures(project(":client")))
}

testing {
    suites {
        named<JvmTestSuite>("test") {
            useJUnitJupiter(libs.versions.junit)
        }
    }
}

val golden = layout.projectDirectory.file("src/integrationTest/java/io/mnemic/codegen/golden/Golden.java")

tasks.named<Test>("test") {
    val path = golden.asFile.absolutePath
    inputs.file(golden).withPropertyName("golden")
    systemProperty("mnemic.codegen.golden", path)
    environment("MNEMIC_UPDATE_GOLDEN", providers.environmentVariable("MNEMIC_UPDATE_GOLDEN").getOrElse(""))
}

tasks.named<Test>("integrationTest") {
    systemProperty("mnemic.codegen.golden", golden.asFile.absolutePath)
    systemProperty(
        "mnemic.codegen.catalog",
        layout.projectDirectory.file("src/test/resources/io/mnemic/codegen/catalog.json").asFile.absolutePath,
    )
}

tasks.jar {
    manifest {
        attributes("Main-Class" to "io.mnemic.codegen.Main")
    }
}

// The jar a user downloads and runs with `java -jar`: the generator and the client, on the class path.
val standaloneJar = tasks.register<Jar>("standaloneJar") {
    description = "Packages the generator with the client as one jar that runs with java -jar."
    archiveClassifier = "standalone"
    manifest {
        attributes("Main-Class" to "io.mnemic.codegen.Main")
    }
    from(sourceSets.main.map { it.output })
    val runtime = configurations.runtimeClasspath
    from(runtime.map { classpath -> classpath.filter { it.name.endsWith(".jar") }.map { zipTree(it) } })
    exclude("module-info.class", "META-INF/versions/*/module-info.class", "META-INF/*.SF", "META-INF/*.RSA")
    duplicatesStrategy = DuplicatesStrategy.EXCLUDE
}

tasks.named("assemble") {
    dependsOn(standaloneJar)
}

val standalone = configurations.create("standalone") {
    isCanBeConsumed = true
    isCanBeResolved = false
}

artifacts {
    add("standalone", standaloneJar)
}

publishing {
    publications {
        named<MavenPublication>("maven") {
            artifact(standaloneJar)
        }
    }
}

// The golden file is written by the generator, not by hand: its formatting and header are the generator's.
spotless {
    java {
        targetExclude("src/integrationTest/java/io/mnemic/codegen/golden/**")
    }
}

tasks.named<Checkstyle>("checkstyleIntegrationTest") {
    exclude("io/mnemic/codegen/golden/**")
}

// A record holds a BYTES or a VECTOR as the client decodes it, an array.
tasks.named<JavaCompile>("compileIntegrationTestJava") {
    options.errorprone.disable("ArrayRecordComponent")
}
