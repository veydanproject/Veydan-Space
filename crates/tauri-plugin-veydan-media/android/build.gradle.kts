// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "net.veydan.media"
    compileSdk = 36

    defaultConfig {
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
        // The transcode on a device or an emulator (src/androidTest), with real files and the phone's codecs.
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    kotlinOptions {
        jvmTarget = "1.8"
    }
}

dependencies {
    // FileProvider of the camera's shot, ContextCompat, ActivityCompat.
    implementation("androidx.core:core-ktx:1.13.1")
    // The contracts of the system's Photo Picker (PickVisualMedia); the
    // version the app brings.
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation(project(":tauri-android"))
    // The permissions, asked from the live window (Permissions.kt of the shell, one for the plugins).
    implementation(project(":veydan-shell"))
    // A video written anew with the phone's own codecs (VideoTranscode.kt).
    // 1.10.x: 1.11 brings the Kotlin library 2.2, which the Kotlin 1.9 of
    // the apps' builds cannot read; 1.10 brings 2.0, as the apps have.
    implementation("androidx.media3:media3-transformer:1.10.1")
    implementation("androidx.media3:media3-effect:1.10.1")
    implementation("androidx.media3:media3-common:1.10.1")
    implementation("androidx.media3:media3-container:1.10.1")
    // The decisions of MediaRules.kt, on the JVM (src/test).
    testImplementation("junit:junit:4.13.2")
    // The transcode on an emulator (src/androidTest).
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("androidx.test.ext:junit:1.2.1")
}
