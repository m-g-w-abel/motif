//! Why this crate may use `unsafe` although the workspace forbids it (it has no
//! `[lints] workspace = true`): plugin calls (`run_mobile_plugin`) go through wry's activity
//! event pipe. Once the app is swiped away there is no activity, so the call is dropped and its
//! caller waits forever. Reaching the JavaVM and the context directly (`JavaVM::from_raw`,
//! `JObject::from_raw`) is the only path that works with no window, and it needs `unsafe`.
//! Keep every `unsafe` block here, each with its SAFETY comment.

#[cfg(target_os = "android")]
pub use imp::{
    Error, keep_reachable, secret, set_media_volume, set_secret, show_downloads, show_media,
    ytdlp_add_on,
};

#[cfg(target_os = "android")]
mod imp {
    pub use jni::errors::Error;
    use jni::{
        JNIEnv,
        errors::Result,
        objects::{JClass, JObject, JString, JValue},
    };

    /// Runs `f` on this thread, attached to the JVM, with the app's class `name` and its context.
    fn with_class<T>(
        name: &str,
        f: impl FnOnce(&mut JNIEnv, JClass, &JObject) -> Result<T>,
    ) -> Result<T> {
        let ctx = ndk_context::android_context();
        // SAFETY: `ndk_context` holds the process's JavaVM pointer and a global reference to its
        // context, both set at startup and valid for the life of the process.
        let (vm, context) = unsafe {
            (
                jni::JavaVM::from_raw(ctx.vm().cast())?,
                JObject::from_raw(ctx.context().cast()),
            )
        };
        let mut env = vm.attach_current_thread()?;
        // A thread made here finds only the system's classes, so the app's come from its loader.
        let result = (|| {
            let loader = env
                .call_method(&context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
                .l()?;
            let name = env.new_string(format!("io.github.mgwabel.motif.{name}"))?;
            let class = env
                .call_method(
                    &loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            f(&mut env, JClass::from(class), &context)
        })();
        if result.is_err() {
            // A pending Java exception would fail the thread's next call, and its detaching.
            let _ = env.exception_clear();
        }
        result
    }

    /// Calls `Downloads.show(context, waiting, percent, paused, failed)` (`DownloadService.kt`).
    pub fn show_downloads(waiting: i32, percent: i32, paused: bool, failed: bool) -> Result<()> {
        with_class("Downloads", |env, class, context| {
            env.call_static_method(
                class,
                "show",
                "(Landroid/content/Context;IIZZ)V",
                &[
                    JValue::Object(context),
                    JValue::Int(waiting),
                    JValue::Int(percent),
                    JValue::Bool(paused.into()),
                    JValue::Bool(failed.into()),
                ],
            )
            .map(drop)
        })
    }

    /// Calls `Reach.keep(context, on)` (`ReachService.kt`).
    pub fn keep_reachable(on: bool) -> Result<()> {
        with_class("Reach", |env, class, context| {
            env.call_static_method(
                class,
                "keep",
                "(Landroid/content/Context;Z)V",
                &[JValue::Object(context), JValue::Bool(on.into())],
            )
            .map(drop)
        })
    }

    /// Calls `Media.show(context, update)` (`MediaPlugin.kt`); `update` is an
    /// `integrations::media_controls::Update` as JSON.
    pub fn show_media(update: &str) -> Result<()> {
        with_class("Media", |env, class, context| {
            let update = env.new_string(update)?;
            env.call_static_method(
                class,
                "show",
                "(Landroid/content/Context;Ljava/lang/String;)V",
                &[JValue::Object(context), JValue::Object(&update)],
            )
            .map(drop)
        })
    }

    /// Calls `Media.setVolume(context, index)` (`MediaPlugin.kt`).
    pub fn set_media_volume(index: i32) -> Result<()> {
        with_class("Media", |env, class, context| {
            env.call_static_method(
                class,
                "setVolume",
                "(Landroid/content/Context;I)V",
                &[JValue::Object(context), JValue::Int(index)],
            )
            .map(drop)
        })
    }

    /// Calls `YtDlpAddOn.find(context)` (`YtDlpAddOn.kt`): the add-on app's native library
    /// folder, its version, Motif's files folder and its cache folder, if it is installed.
    pub fn ytdlp_add_on() -> Result<Option<[String; 4]>> {
        with_class("YtDlpAddOn", |env, class, context| {
            let found = env
                .call_static_method(
                    class,
                    "find",
                    "(Landroid/content/Context;)Ljava/lang/String;",
                    &[JValue::Object(context)],
                )?
                .l()?;
            if found.is_null() {
                return Ok(None);
            }
            let found: String = env.get_string(&JString::from(found))?.into();
            let parts: Vec<String> = found.split('\n').map(str::to_owned).collect();
            Ok(parts.try_into().ok())
        })
    }

    /// Calls `Secrets.get(context, key)` (`Secrets.kt`).
    pub fn secret(key: &str) -> Result<Option<String>> {
        with_class("Secrets", |env, class, context| {
            let key = env.new_string(key)?;
            let value = env
                .call_static_method(
                    class,
                    "get",
                    "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(context), JValue::Object(&key)],
                )?
                .l()?;
            if value.is_null() {
                return Ok(None);
            }
            Ok(Some(env.get_string(&JString::from(value))?.into()))
        })
    }

    /// Calls `Secrets.set(context, key, value)`, which forgets the secret for `None`.
    pub fn set_secret(key: &str, value: Option<&str>) -> Result<()> {
        with_class("Secrets", |env, class, context| {
            let key = env.new_string(key)?;
            let value = match value {
                Some(value) => JObject::from(env.new_string(value)?),
                None => JObject::null(),
            };
            env.call_static_method(
                class,
                "set",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)V",
                &[
                    JValue::Object(context),
                    JValue::Object(&key),
                    JValue::Object(&value),
                ],
            )
            .map(drop)
        })
    }
}
