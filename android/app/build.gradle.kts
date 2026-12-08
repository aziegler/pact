plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Release signing from the environment (CI), or a local keystore file.
val keystore = System.getenv("PACT_ANDROID_KEYSTORE") ?: "../../keys/pact-android.jks"
val keystorePassword = System.getenv("PACT_ANDROID_KEYSTORE_PASSWORD") ?: ""

android {
    namespace = "app.pact"
    compileSdk = 35

    defaultConfig {
        applicationId = "app.pact"
        minSdk = 28
        targetSdk = 35
        // CI's build number, also built into the Rust part: each build
        // installs over the one before.
        versionCode = maxOf((System.getenv("PACT_BUILD") ?: "1").toInt(), 1)
        versionName = System.getenv("PACT_COMMIT")?.take(7) ?: "dev"
        // Only the processors the Rust library is built for.
        ndk {
            abiFilters += (System.getenv("PACT_ANDROID_ABIS") ?: "arm64-v8a").split(",")
        }
    }

    signingConfigs {
        create("release") {
            storeFile = file(keystore)
            storePassword = keystorePassword
            keyAlias = "pact"
            keyPassword = keystorePassword
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = if (keystorePassword.isNotEmpty()) signingConfigs.getByName("release") else null
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    implementation("net.java.dev.jna:jna:5.14.0@aar")
}
