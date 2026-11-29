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
    // The decisions of MediaRules.kt, on the JVM (src/test).
    testImplementation("junit:junit:4.13.2")
}
