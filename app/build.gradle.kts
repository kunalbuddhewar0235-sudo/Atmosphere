plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}
android {
    namespace = "org.peanuts.atmosphere"
    compileSdk = 36
    buildFeatures {
        // MainActivity displays the generated app version in runtime diagnostics.
        buildConfig = true
    }
    defaultConfig {
        applicationId = "org.peanuts.atmosphere"
        minSdk = 28
        targetSdk = 35
        versionCode = 45
        versionName = "0.45.0-present-mode-image-count-experiments"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk { abiFilters += listOf("arm64-v8a") }
        externalNativeBuild { cmake { cppFlags += listOf("-std=c++17") } }
    }
    externalNativeBuild { cmake { path = file("src/main/cpp/CMakeLists.txt"); version = "3.22.1" } }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
    kotlinOptions { jvmTarget = "17" }
    testOptions { unitTests.isReturnDefaultValues = true }
}
dependencies { testImplementation("junit:junit:4.13.2") }
