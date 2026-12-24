// jni 0.22.4's native_method macro uses AtomicBool::fetch_update.
#![allow(deprecated)]

use aethergate::FakeHost;
use jni::{
    Env, NativeMethod,
    errors::Result,
    native_method,
    objects::{JClass, JObject},
    sys::jint,
};

const _: NativeMethod = native_method! {
    java_type = ".SafNativeBridgeTest",
    static extern fn bind_fake(receiver: JObject) -> jint,
};

fn bind_fake<'local>(
    env: &mut Env<'local>,
    _class: JClass<'local>,
    receiver: JObject<'local>,
) -> Result<jint> {
    super::registration::bind_with_host(env, receiver, Box::new(FakeHost::default()))
}
