#[cfg(any(
    all(target_os = "android", feature = "android-jni"),
    feature = "host-verification"
))]
mod registration;

#[cfg(all(target_os = "android", feature = "android-jni"))]
mod android;

#[cfg(all(target_os = "android", feature = "android-jni"))]
pub use android::bind;

#[cfg(all(target_os = "linux", feature = "host-verification"))]
mod linux;
