// SPDX-License-Identifier: Apache-2.0

plugins {
    `kotlin-dsl`
}

dependencies {
    implementation(libs.spotless.gradle)
    implementation(libs.errorprone.gradle)
    implementation(libs.kotlin.gradle)
    implementation(libs.dokka.gradle)
}
