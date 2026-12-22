# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile
# Rust loads Motif's own classes by name over JNI (crates/android-jni) and Tauri reads plugin
# arguments by reflection, so R8 keeps the app's own code as written and shrinks only libraries.
-keep class io.github.mgwabel.motif.** { *; }
# ML Kit (the QR scanner) makes its registrars by reflection; its own rule keeps the classes but
# not their constructors, which R8 then removes.
-keep class * implements com.google.firebase.components.ComponentRegistrar { <init>(); }
