// jni 0.22.4's native_method macro uses AtomicBool::fetch_update.
#![allow(deprecated)]

use std::cell::RefCell;

use aethergate::{Direction, Host, OpenError, OpenRequest, Want};
use jni::{
    Env, NativeMethod,
    errors::Result,
    jni_sig, jni_str, native_method,
    objects::{Global, JByteArray, JLongArray, JObject, JString},
    refs::Reference,
    sys::{jint, jlong},
};
use minstrel_engine::android_play::AndroidSafSnapshotRequest;
use minstrel_native::{
    RATE,
    android::{AndroidFocus, AndroidMinstrelSession, AndroidOpenError, AndroidStreamError},
};

const MAX_SNAPSHOT_BYTES: usize = minstrel_engine::song::PHONE.stored_bytes as usize;

#[repr(i32)]
enum Status {
    Ok = 0,
    StaleOwner = 1,
    InvalidInput = 2,
    NotReady = 3,
    Unsupported = 4,
    Failed = 5,
}

struct Selection {
    request: AndroidSafSnapshotRequest,
    bytes: Vec<u8>,
}

struct Binding {
    receiver: Global<JObject<'static>>,
    session: AndroidMinstrelSession,
    selection: Option<Selection>,
    host: Box<dyn Host>,
}

thread_local! {
    static BINDING: RefCell<Option<Binding>> = const { RefCell::new(None) };
}

const ADMIT: NativeMethod = native_method! {
    fn = admit,
    name = "nativeAdmitSelectedSaf",
    sig = (jlong, [jbyte], JString, JString, jlong, JString, JString, [jlong]) -> jint,
};
const FOCUS: NativeMethod = native_method! {
    fn focus(owner: jlong, focus_code: jint) -> jint,
    name = "nativeFocusChanged",
};
const START: NativeMethod = native_method! {
    fn start(owner: jlong) -> jint,
    name = "nativeStartOrReopenStream",
};
const STOP: NativeMethod = native_method! {
    fn stop(owner: jlong) -> jint,
    name = "nativeStopStream",
};
const UNBIND: NativeMethod = native_method! {
    fn unbind() -> jint,
    name = "nativeCloseOwner",
};

pub(crate) fn bind_with_host<'local>(
    env: &mut Env<'local>,
    receiver: JObject<'local>,
    host: Box<dyn Host>,
) -> Result<jint> {
    BINDING.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return Ok(Status::NotReady as jint);
        }
        let class = env.get_object_class(&receiver)?;
        let receiver = env.new_global_ref(receiver)?;
        // Confirm actual instance methods before using a table of instance functions.
        env.get_method_id(
            &class,
            jni_str!("nativeAdmitSelectedSaf"),
            jni_sig!(
                "(J[BLjava/lang/String;Ljava/lang/String;JLjava/lang/String;Ljava/lang/String;[J)I"
            ),
        )?;
        env.get_method_id(&class, jni_str!("nativeFocusChanged"), jni_sig!("(JI)I"))?;
        env.get_method_id(
            &class,
            jni_str!("nativeStartOrReopenStream"),
            jni_sig!("(J)I"),
        )?;
        env.get_method_id(&class, jni_str!("nativeStopStream"), jni_sig!("(J)I"))?;
        env.get_method_id(&class, jni_str!("nativeCloseOwner"), jni_sig!("()I"))?;
        // SAFETY: the JNI macro type-checks the instance thunks. The method lookup above
        // requires the actual receiver's class to expose the exact instance signatures.
        unsafe { env.register_native_methods(class, &[ADMIT, FOCUS, START, STOP, UNBIND])? };
        *slot = Some(Binding {
            receiver,
            session: AndroidMinstrelSession::default(),
            selection: None,
            host,
        });
        Ok(Status::Ok as jint)
    })
}

fn with_binding(
    env: &Env,
    receiver: &JObject,
    operation: impl FnOnce(&mut Binding) -> Result<Status>,
) -> Result<jint> {
    BINDING.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(binding) = slot.as_mut() else {
            return Ok(Status::StaleOwner as jint);
        };
        if !env.is_same_object(&binding.receiver, receiver)? {
            return Ok(Status::StaleOwner as jint);
        }
        operation(binding).map(|status| status as jint)
    })
}

fn optional_string(env: &mut Env, value: JString) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(value.try_to_string(env)?))
}

#[allow(clippy::too_many_arguments)] // The JVM descriptor specifies these arguments.
fn admit<'local>(
    env: &mut Env<'local>,
    receiver: JObject<'local>,
    expected_owner: jlong,
    bytes: JByteArray<'local>,
    uri: JString<'local>,
    name: JString<'local>,
    reported_bytes: jlong,
    observed: JString<'local>,
    expected: JString<'local>,
    output_owner: JLongArray<'local>,
) -> Result<jint> {
    let Ok(length) = usize::try_from(reported_bytes) else {
        return Ok(Status::InvalidInput as jint);
    };
    if !(1..=MAX_SNAPSHOT_BYTES).contains(&length)
        || bytes.is_null()
        || bytes.len(env)? != length
        || uri.is_null()
        || observed.is_null()
        || output_owner.is_null()
        || output_owner.len(env)? != 1
    {
        return Ok(Status::InvalidInput as jint);
    }
    let request = AndroidSafSnapshotRequest {
        content_uri: uri.try_to_string(env)?,
        display_name: optional_string(env, name)?,
        reported_bytes: length as u64,
        sha256_hex: observed.try_to_string(env)?,
        expected_sha256_hex: optional_string(env, expected)?,
    };
    with_binding(env, &receiver, |binding| {
        if binding.owner_token() != expected_owner {
            return Ok(Status::StaleOwner);
        }
        let selection = Selection {
            request,
            bytes: env.convert_byte_array(&bytes)?,
        };
        match binding.session.admit_selected_saf(
            expected_owner,
            &selection.request,
            &selection.bytes,
        ) {
            Ok(owner) => {
                binding.selection = Some(selection);
                output_owner.set_region(env, 0, &[owner.jni_token()])?;
                Ok(Status::Ok)
            }
            Err(AndroidOpenError::SupersededCandidate) => Ok(Status::StaleOwner),
            Err(AndroidOpenError::GenerationExhausted | AndroidOpenError::Read(_)) => {
                Ok(Status::Failed)
            }
            Err(_) => Ok(Status::InvalidInput),
        }
    })
}

impl Binding {
    fn owner_token(&self) -> i64 {
        self.session
            .generation()
            .map_or(0, |owner| owner.jni_token())
    }

    fn start_stream(&mut self, expected_owner: i64) -> Status {
        let Some(owner) = self
            .session
            .generation()
            .filter(|owner| owner.jni_token() == expected_owner)
        else {
            return Status::StaleOwner;
        };
        self.session.poll_stopped_stream(owner);
        let Some(attempt) = self.session.request_stream_start(owner) else {
            return Status::NotReady;
        };
        let Some(selection) = self.selection.as_ref() else {
            return Status::Failed;
        };
        let prepared = match self
            .session
            .prepare(&selection.request, selection.bytes.as_slice())
        {
            Ok(prepared) => prepared,
            Err(_) => return Status::Failed,
        };
        let mut request = OpenRequest::new(Direction::Output);
        request.rate = Want::Require(RATE);
        request.channels = Want::Require(2);
        stream_status(self.session.open_stream(
            attempt,
            self.host.as_ref(),
            &request,
            prepared.into_process(),
        ))
    }
}

fn stream_status(result: std::result::Result<(), AndroidStreamError>) -> Status {
    match result {
        Ok(()) => Status::Ok,
        Err(AndroidStreamError::SupersededOwner | AndroidStreamError::SupersededAttempt) => {
            Status::StaleOwner
        }
        Err(AndroidStreamError::Audio(OpenError::Unsupported { .. })) => Status::Unsupported,
        Err(AndroidStreamError::Audio(_)) => Status::Failed,
    }
}

fn focus<'local>(
    env: &mut Env<'local>,
    receiver: JObject<'local>,
    token: jlong,
    code: jint,
) -> Result<jint> {
    with_binding(env, &receiver, |binding| {
        let Some(owner) = binding
            .session
            .generation()
            .filter(|owner| owner.jni_token() == token)
        else {
            return Ok(Status::StaleOwner);
        };
        let focus = match code {
            0 => AndroidFocus::Granted,
            1 => AndroidFocus::Duck,
            2 => AndroidFocus::LostTransiently,
            3 => AndroidFocus::LostPermanently,
            _ => return Ok(Status::InvalidInput),
        };
        let accepted = binding.session.focus_changed(owner, focus);
        Ok(if accepted {
            Status::Ok
        } else {
            Status::NotReady
        })
    })
}

fn start<'local>(env: &mut Env<'local>, receiver: JObject<'local>, token: jlong) -> Result<jint> {
    with_binding(env, &receiver, |binding| Ok(binding.start_stream(token)))
}

fn stop<'local>(env: &mut Env<'local>, receiver: JObject<'local>, token: jlong) -> Result<jint> {
    with_binding(env, &receiver, |binding| {
        Ok(stream_status(binding.session.stop_stream(token)))
    })
}

fn unbind<'local>(env: &mut Env<'local>, receiver: JObject<'local>) -> Result<jint> {
    BINDING.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(binding) = slot.as_ref() else {
            return Ok(Status::StaleOwner as jint);
        };
        if !env.is_same_object(&binding.receiver, &receiver)? {
            return Ok(Status::StaleOwner as jint);
        }
        if let Some(binding) = slot.take() {
            drop(binding);
        }
        Ok(Status::Ok as jint)
    })
}
