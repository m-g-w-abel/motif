import java.net.URI
import java.security.MessageDigest
import java.util.zip.ZipFile

plugins {
    id("com.android.application")
}

// youtubedl-android's Python 3.12 and QuickJS, built for Android (Termux packages). Pinned, and
// checked against this SHA-256 before anything of it is packed. The version is in gradle.properties.
val youtubedlAndroid = providers.gradleProperty("youtubedlAndroid").get()
val aarUrl = "https://repo1.maven.org/maven2/io/github/junkfood02/youtubedl-android/library/" +
    "$youtubedlAndroid/library-$youtubedlAndroid.aar"
val aarSha256 = "579b5fb480892b1abc2b218c2089699d52759cc8d7ba256bf876453f0365faef"
// shortcut: arm64 only, as Motif's APK; add ABIs here and to Motif together.
val abis = listOf("arm64-v8a")
val libs = listOf("libpython.so", "libpython.zip.so", "libqjs.so")
val jniDir = layout.buildDirectory.dir("jniLibs")

val unpackPython by tasks.registering {
    val out = jniDir
    inputs.property("sha256", aarSha256)
    outputs.dir(out)
    doLast {
        val aar = temporaryDir.resolve("library.aar")
        if (!aar.exists() || sha256(aar.readBytes()) != aarSha256) {
            aar.writeBytes(URI(aarUrl).toURL().readBytes())
        }
        val got = sha256(aar.readBytes())
        check(got == aarSha256) { "youtubedl-android's aar has SHA-256 $got, not $aarSha256" }
        ZipFile(aar).use { zip ->
            for (abi in abis) for (lib in libs) {
                val entry = zip.getEntry("jni/$abi/$lib") ?: error("no $lib for $abi in the aar")
                val to = out.get().asFile.resolve("$abi/$lib")
                to.parentFile.mkdirs()
                zip.getInputStream(entry).use { input -> to.outputStream().use { input.copyTo(it) } }
            }
        }
    }
}

fun sha256(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

val motifVersion = (groovy.json.JsonSlurper().parse(file("../../desktop/tauri.conf.json")) as Map<*, *>)["version"] as String

android {
    namespace = "io.github.mgwabel.motif.ytdlp"
    compileSdk = 37
    defaultConfig {
        // Motif finds it by this id, and uses it only if signed with Motif's own key.
        applicationId = "io.github.mgwabel.motif.ytdlp"
        minSdk = 26
        targetSdk = 37
        // Motif's version, coded as Tauri codes Motif's (major * 1000000 + minor * 1000 + patch), so each
        // release's add-on is newer than the last.
        versionCode = motifVersion.split(".").map(String::toInt).let { (a, b, c) -> a * 1_000_000 + b * 1000 + c }
        // Motif reads the runtime's version out of this (apps/ui/src/lib/updates.svelte.ts).
        versionName = "$motifVersion (youtubedl-android $youtubedlAndroid)"
        ndk { abiFilters += abis }
    }
    // Signed like Motif (#431): the same environment as its build.gradle.kts.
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
        // Debug Motif (io.github.mgwabel.motif.dev) looks for this id (YtDlpAddOn.PACKAGE).
        getByName("debug") { applicationIdSuffix = ".dev" }
        getByName("release") { if (keystore != null) signingConfig = signingConfigs.getByName("release") }
    }
    sourceSets["main"].jniLibs.directories += jniDir.get().asFile.path
    packaging {
        // Unpacked on install into the app's native library folder, where Motif runs them.
        jniLibs.useLegacyPackaging = true
        // They are programs and data, not libraries to strip.
        jniLibs.keepDebugSymbols += "**/*.so"
    }
}

tasks.named("preBuild") { dependsOn(unpackPython) }
