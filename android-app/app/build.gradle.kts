plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.edgeflow.app"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.edgeflow.app"
        minSdk = 29
        targetSdk = 34
        versionCode = 3
        versionName = "3.0.0"
    }

    // Release signing is read from environment variables so no secret lives in the repo:
    // EDGEFLOW_KEYSTORE, EDGEFLOW_KEYSTORE_PASSWORD, EDGEFLOW_KEY_ALIAS, EDGEFLOW_KEY_PASSWORD.
    val releaseKeystore = System.getenv("EDGEFLOW_KEYSTORE")
    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = file(releaseKeystore)
                storePassword = System.getenv("EDGEFLOW_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("EDGEFLOW_KEY_ALIAS")
                keyPassword = System.getenv("EDGEFLOW_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        debug {
            manifestPlaceholders["scanPairExported"] = "true"
        }
        release {
            manifestPlaceholders["scanPairExported"] = "false"
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            if (releaseKeystore != null) signingConfig = signingConfigs.getByName("release")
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
    implementation("androidx.appcompat:appcompat:1.7.0")
    // Constant-time X25519 (the platform XDH API needs API 31; minSdk is 29).
    implementation("org.bouncycastle:bcprov-jdk18on:1.79")
    // QR decoding for scan-to-pair (core only: pure Java, no Play Services).
    implementation("com.google.zxing:core:3.5.3")
    testImplementation("junit:junit:4.13.2")
}
