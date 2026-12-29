//! JNI helpers for Android: attach the calling thread to the JVM and call static methods of the
//! Kotlin class `app.lancer.Bridge`. Every `Bridge` method takes the Android
//! `Context` as its first argument; `call_bridge` passes it in.

use std::sync::OnceLock;

use anyhow::{anyhow, Result};
use ::jni::{
    objects::{GlobalRef, JClass, JObject, JString, JValue, JValueOwned},
    JNIEnv, JavaVM,
};

static CLASS: OnceLock<GlobalRef> = OnceLock::new();

const BRIDGE_CLASS: &str = "app.lancer.Bridge";

/// Run `f` on this thread attached to the JVM, with the activity (as `Context`).
pub fn with_env<R>(f: impl FnOnce(&mut JNIEnv, &JObject) -> Result<R>) -> Result<R> {
    let ctx = ndk_context::android_context();
    // SAFETY: the pointers come from the activity glue and stay valid for the life of the process.
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }?;
    let mut env = vm.attach_current_thread()?;
    let activity = unsafe { JObject::from_raw(ctx.context().cast()) };
    // a thread that stays attached (the UI thread) never frees local references by itself
    let result = env.with_local_frame(16, |env| f(env, &activity));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
        return Err(result.err().unwrap_or_else(|| anyhow!("a Java exception was thrown")));
    }
    result
}

/// `Bridge` through the activity's class loader (`FindClass` on a native thread cannot see app
/// classes), looked up once.
fn bridge_class(env: &mut JNIEnv, activity: &JObject) -> Result<&'static JClass<'static>> {
    if let Some(class) = CLASS.get() {
        return Ok(class.as_obj().into());
    }
    let loader = env.call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
    let name = env.new_string(BRIDGE_CLASS)?;
    let class = env.call_method(&loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?.l()?;
    let global = env.new_global_ref(class)?;
    Ok(CLASS.get_or_init(|| global).as_obj().into())
}

/// Call `Bridge.<method>(Context, args...)`; `sig` is the full JNI signature including the `Context`.
pub fn call_bridge<'a>(env: &mut JNIEnv<'a>, activity: &JObject, method: &str, sig: &str, args: &[JValue]) -> Result<JValueOwned<'a>> {
    let class = bridge_class(env, activity)?;
    let mut all = Vec::with_capacity(args.len() + 1);
    all.push(JValue::Object(activity));
    all.extend_from_slice(args);
    Ok(env.call_static_method(class, method, sig, &all)?)
}

/// `Bridge.<method>(Context)` returning a `String`, from any thread; `None` for Java `null`.
pub fn call_string(method: &str) -> Result<Option<String>> {
    with_env(|env, activity| {
        let value = call_bridge(env, activity, method, "(Landroid/content/Context;)Ljava/lang/String;", &[])?.l()?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(String::from(env.get_string(&JString::from(value))?)))
    })
}

/// `Bridge.<method>(Context)` returning nothing, from any thread.
pub fn call_void(method: &str) -> Result<()> {
    with_env(|env, activity| {
        call_bridge(env, activity, method, "(Landroid/content/Context;)V", &[])?;
        Ok(())
    })
}

/// Ask for a runtime permission (`Bridge.requestPermission`); returns before the user answers.
pub fn request_permission(permission: &str) -> Result<()> {
    with_env(|env, activity| {
        let name = env.new_string(permission)?;
        call_bridge(env, activity, "requestPermission", "(Landroid/content/Context;Ljava/lang/String;)V", &[JValue::Object(&name)])?;
        Ok(())
    })
}

/// `Bridge.<method>(Context, String)` returning nothing (open a file or link).
pub fn call_with_string(method: &str, arg: &str) -> Result<()> {
    with_env(|env, activity| {
        let text = env.new_string(arg)?;
        call_bridge(env, activity, method, "(Landroid/content/Context;Ljava/lang/String;)V", &[JValue::Object(&text)])?;
        Ok(())
    })
}
