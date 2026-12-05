plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "org.peanuts.atmosphere.cpusmoke"
    compileSdk = 36
    defaultConfig {
        applicationId = "org.peanuts.atmosphere.cpusmoke"
        minSdk = 28
        targetSdk = 35
        versionCode = 1
        versionName = "0.57F-device-smoke"
        ndk { abiFilters += listOf("arm64-v8a") }
        externalNativeBuild { cmake { cppFlags += listOf("-std=c++20") } }
    }
    externalNativeBuild { cmake { path = file("src/main/cpp/CMakeLists.txt"); version = "3.22.1" } }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}
