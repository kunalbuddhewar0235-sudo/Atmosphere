//! Rust-only ingress for files opened from Android's document/file providers.
//!
//! NativeActivity cannot rely on a Kotlin/Java ActivityResult callback. Instead,
//! Android delivers a content URI in the launch Intent when the user chooses
//! "Open with" from a file manager. This module opens the provider descriptor
//! with ContentResolver and hands ownership to the bounded Rust NSP/XCI reader.
//! It never materializes the package in memory and never logs URI/path data.

use android_activity::AndroidApp;
use jni::{
    jni_sig, jni_str,
    objects::JObject,
    JavaVM, JValue,
};
use peanuts_graphics_core::package_fd::{
    peanuts_package_inspect_owned_fd, PeanutsPackageInspectionReport,
    PACKAGE_FORMAT_PFS0, PACKAGE_FORMAT_XCI, PACKAGE_INSPECTION_OK,
};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};

/// Outcome of inspecting a content URI delivered to the Rust NativeActivity.
#[derive(Clone, Copy, Debug)]
pub struct LaunchPackageInspection {
    pub status: i32,
    pub report: PeanutsPackageInspectionReport,
}

fn detach_launch_content_fd(app: &AndroidApp) -> Result<Option<OwnedFd>, String> {
    // AndroidApp exposes an unowned JavaVM and global Activity reference. The
    // NativeActivity thread is already attached, but attach_current_thread is
    // safe here and also scopes all JNI local references to this operation.
    let jvm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    jvm.attach_current_thread(|env| -> jni::errors::Result<Option<OwnedFd>> {
        let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
        if activity_raw.is_null() {
            return Ok(None);
        }
        // SAFETY: AndroidApp documents activity_as_ptr as an unowned global
        // reference that remains valid for the lifetime of this AndroidApp.
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };

        let intent = env
            .call_method(
                activity,
                jni_str!("getIntent"),
                jni_sig!(() -> android.content.Intent),
                &[],
            )?
            .l()?;
        if intent.is_null() {
            return Ok(None);
        }

        let uri = env
            .call_method(
                &intent,
                jni_str!("getData"),
                jni_sig!(() -> android.net.Uri),
                &[],
            )?
            .l()?;
        if uri.is_null() {
            // Ordinary launcher start: no external package was supplied.
            return Ok(None);
        }

        let resolver = env
            .call_method(
                activity,
                jni_str!("getContentResolver"),
                jni_sig!(() -> android.content.ContentResolver),
                &[],
            )?
            .l()?;
        if resolver.is_null() {
            return Err(jni::errors::Error::NullPtr("Activity.getContentResolver"));
        }

        let mode = env.new_string("r")?;
        let parcel_descriptor = env
            .call_method(
                &resolver,
                jni_str!("openFileDescriptor"),
                jni_sig!(
                    (uri: android.net.Uri, mode: java.lang.String)
                        -> android.os.ParcelFileDescriptor
                ),
                &[JValue::Object(&uri), JValue::Object(mode.as_ref())],
            )?
            .l()?;
        if parcel_descriptor.is_null() {
            return Err(jni::errors::Error::NullPtr(
                "ContentResolver.openFileDescriptor",
            ));
        }

        let raw_fd = env
            .call_method(
                &parcel_descriptor,
                jni_str!("detachFd"),
                jni_sig!(() -> i32),
                &[],
            )?
            .i()?;
        if raw_fd < 0 {
            return Err(jni::errors::Error::NullPtr(
                "ParcelFileDescriptor.detachFd",
            ));
        }

        // SAFETY: detachFd transfers a newly opened descriptor to this caller.
        Ok(Some(unsafe { OwnedFd::from_raw_fd(raw_fd) }))
    })
    .map_err(|error| format!("Android content URI open failed: {error:?}"))
}

/// Inspect an externally opened package using the existing Rust PFS0/XCI
/// parser. The descriptor is consumed on every parser return path.
pub fn inspect_launch_package(
    app: &AndroidApp,
) -> Result<Option<LaunchPackageInspection>, String> {
    let Some(owned_fd) = detach_launch_content_fd(app)? else {
        return Ok(None);
    };

    let mut report = PeanutsPackageInspectionReport::default();
    let status = unsafe {
        // Transfer FD ownership into the core API. It closes the descriptor on
        // success and every error path, including a malformed package.
        peanuts_package_inspect_owned_fd(owned_fd.into_raw_fd(), &mut report)
    };

    Ok(Some(LaunchPackageInspection { status, report }))
}

/// Emit only non-identifying package metadata. Do not log the user URI, file
/// path, key material, title keys or package contents.
pub fn log_launch_package_result(result: LaunchPackageInspection) {
    if result.status != PACKAGE_INSPECTION_OK {
        eprintln!(
            "Rust package ingress rejected content: status={} format={} size={}",
            result.status, result.report.format, result.report.source_size_bytes
        );
        return;
    }

    let format = match result.report.format {
        PACKAGE_FORMAT_PFS0 => "PFS0",
        PACKAGE_FORMAT_XCI => "XCI",
        _ => "unknown",
    };
    eprintln!(
        "Rust package ingress verified structural metadata: format={format} size={} entries={} nca_entries={} root_hashes={} secure_hashes={}",
        result.report.source_size_bytes,
        result.report.entry_count,
        result.report.nca_count,
        result.report.root_hashes_verified,
        result.report.secure_hashes_verified
    );
}
