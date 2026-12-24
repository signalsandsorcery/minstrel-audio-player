use aethergate_android::AndroidHost;
use jni::{Env, errors::Result, objects::JObject, sys::jint};

/// Bind the actual service receiver on its dedicated Rust/Java owner thread.
pub fn bind<'local>(env: &mut Env<'local>, receiver: JObject<'local>) -> Result<jint> {
    super::registration::bind_with_host(env, receiver, Box::new(AndroidHost::default()))
}

/// Register the five playback methods on the app-selected service receiver.
///
/// The app calls this on the same serialized Java owner thread used for all playback methods.
///
/// # Safety
/// The Android VM must supply a valid JNI environment and live local receiver for this thread.
/// This symbol must be exported by only one copy of the Android bootstrap library.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn minstrel_bind_playback_receiver<'local>(
    mut env: jni::EnvUnowned<'local>,
    receiver: JObject<'local>,
) -> jint {
    env.with_env(|env| bind(env, receiver))
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}
