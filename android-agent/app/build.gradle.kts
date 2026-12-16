plugins {
    id("com.android.application")
}

android {
    namespace = "com.edgeflow.agent"
    compileSdk = 34

    defaultConfig {
        applicationId = "com.edgeflow.agent"
        minSdk = 29
        targetSdk = 34
        versionCode = 1
        versionName = "1.0.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
}
