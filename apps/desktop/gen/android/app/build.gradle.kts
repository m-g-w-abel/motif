import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

// The yt-dlp add-on's runtime at this version of Motif, from the add-on's own build.
val addOnProperties = Properties().apply {
    file("../../../../ytdlp-addon/gradle.properties").inputStream().use { load(it) }
}

android {
    compileSdk = 37
    namespace = "io.github.mgwabel.motif"
    defaultConfig {
        // The UI reaches its own engine at ws://127.0.0.1 and others at their LAN addresses, which
        // a network security config can't list as a range: blocked, a release build has no engine.
        manifestPlaceholders["usesCleartextTraffic"] = "true"
        applicationId = "io.github.mgwabel.motif"
        minSdk = 26
        // 37 needs ACCESS_LOCAL_NETWORK granted at run time on Android 17, else nothing on the LAN is
        // reachable: ask for it before raising this.
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        buildConfigField("String", "YOUTUBEDL_ANDROID", "\"${addOnProperties.getProperty("youtubedlAndroid")!!}\"")
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
    }
    // The release key (#431) comes from the environment (CI's secrets); without it release builds stay unsigned.
    val keystore = System.getenv("MOTIF_KEYSTORE")
    signingConfigs {
        if (keystore != null) create("release") {
            storeFile = file(keystore)
            storePassword = System.getenv("MOTIF_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("MOTIF_KEY_ALIAS")
            keyPassword = System.getenv("MOTIF_KEY_PASSWORD")
        }
    }
    buildTypes {
        getByName("debug") {
            // Tauri writes this from tauri.conf.json's debugApplicationIdSuffix: debug builds are
            // debug-signed, so they can't update the release app; their own id lets both be installed.
            applicationIdSuffix = ".dev"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            if (keystore != null) signingConfig = signingConfigs.getByName("release")
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    implementation("androidx.media:media:1.7.0")
    // A supertype of the QR scanner plugin, which MainActivity makes; the plugin itself brings it at run time.
    compileOnly("androidx.camera:camera-core:1.5.1")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))
