plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}
android {
    namespace = "org.peanuts.atmosphere"
    compileSdk = 36
    // Match the NDK installed by the unified GitHub Actions workflow.
    ndkVersion = "27.2.12479018"
    buildFeatures {
        // MainActivity displays the generated app version in runtime diagnostics.
        buildConfig = true
    }
    defaultConfig {
        applicationId = "org.peanuts.atmosphere"
        minSdk = 28
        targetSdk = 35
        versionCode = 119
        versionName = "0.76.42-phase-3.33-title-gpu-va-android-bridge"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk { abiFilters += listOf("arm64-v8a") }
        externalNativeBuild {
            cmake {
                cppFlags += listOf("-std=c++17")
                arguments += listOf("-DCMAKE_SHARED_LINKER_FLAGS=-Wl,-z,max-page-size=16384")
            }
        }
    }
    externalNativeBuild { cmake { path = file("src/main/cpp/CMakeLists.txt"); version = "3.22.1" } }
    // libadrenotools loads its hook DSOs from ApplicationInfo.nativeLibraryDir.
    // Legacy extraction is required; direct-from-APK JNI loading is incompatible.
    packaging { jniLibs { useLegacyPackaging = true } }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
    testOptions { unitTests.isReturnDefaultValues = true }
}
kotlin {
    compilerOptions {
        jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
    }
}
dependencies { testImplementation("junit:junit:4.13.2") }
