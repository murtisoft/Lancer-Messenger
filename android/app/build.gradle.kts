// The Rust part (liblancer.so) is built by `android-build.sh` with cargo-ndk into target/android/jniLibs;
// Gradle only packages it. Kotlin classes (`Bridge`, later the service) are compiled here.
plugins {
    id("com.android.application") version "8.5.2"
    id("org.jetbrains.kotlin.android") version "1.9.24"
}

// `android-build.sh` passes the app version (YEAR.N, from the root Cargo.toml).
val appVersion = (project.findProperty("appVersion") as String?) ?: "2027.0"
// N restarts every year, but the version code must be positive and keep rising: YEAR * 10000 + N
val versionParts = appVersion.split(".").map { it.toIntOrNull() ?: 0 }
val appCode = versionParts[0] * 10000 + versionParts.getOrElse(1) { 0 }

// build output goes under the workspace `target/`, not `android/app/build`
layout.buildDirectory.set(rootProject.file("../target/android/build"))

android {
    namespace = "app.lancer"
    compileSdk = 34

    defaultConfig {
        applicationId = "app.lancer"
        minSdk = 26
        targetSdk = 34
        versionCode = appCode
        versionName = appVersion
        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    // liblancer.so and libc++_shared.so, put there by `android-build.sh`
    sourceSets.getByName("main").jniLibs.setSrcDirs(listOf(rootProject.file("../target/android/jniLibs")))

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // sideloaded LAN app: signed with the debug key, otherwise the release APK is unsigned and cannot be installed
            signingConfig = signingConfigs.getByName("debug")
        }
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.13.1") // FileProvider
}
