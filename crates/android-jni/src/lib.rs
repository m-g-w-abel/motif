//! Why this crate may use `unsafe` although the workspace forbids it (it has no
//! `[lints] workspace = true`): plugin calls (`run_mobile_plugin`) go through wry's activity
//! event pipe. Once the app is swiped away there is no activity, so the call is dropped and its
//! caller waits forever. Reaching the JavaVM and the context directly (`JavaVM::from_raw`,
//! `JObject::from_raw`) is the only path that works with no window, and it needs `unsafe`.
//! Keep every `unsafe` block here, each with its SAFETY comment.

#[cfg(target_os = "android")]
pub use imp::show_downloads;

#[cfg(target_os = "android")]
mod imp {
    use jni::objects::{JClass, JObject, JValue};

    /// Calls `Downloads.show(context, waiting, percent, paused, failed)` (`DownloadService.kt`).
    pub fn show_downloads(
        waiting: i32,
        percent: i32,
        paused: bool,
        failed: bool,
    ) -> jni::errors::Result<()> {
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
        let loader = env
            .call_method(&context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
            .l()?;
        let name = env.new_string("io.github.mgwabel.motif.Downloads")?;
        let class = env
            .call_method(
                &loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&name)],
            )?
            .l()?;
        env.call_static_method(
            JClass::from(class),
            "show",
            "(Landroid/content/Context;IIZZ)V",
            &[
                JValue::Object(&context),
                JValue::Int(waiting),
                JValue::Int(percent),
                JValue::Bool(paused.into()),
                JValue::Bool(failed.into()),
            ],
        )?;
        Ok(())
    }
}
