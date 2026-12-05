pluginManagement {
    repositories {
        google()
        // Google-hosted mirror reduces Maven Central rate-limit failures in CI.
        maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2") }
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        // Keep a mirror ahead of Maven Central; Central remains the fallback.
        maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2") }
        mavenCentral()
    }
}

rootProject.name = "PeanutsAtmosphereAndroid"
include(":app", ":cpu-smoke")
