//! Rust-owned ContentResolver ingress for NSP/XCI files opened by Android.
//!
//! NativeActivity receives a provider-owned content URI in its launch Intent.
//! This module detaches the provider descriptor into an OwnedFd, then hands the
//! file to the safe Rust package parser. It never copies a whole package,
//! requests broad storage permissions, or logs a URI/path or key material.

use android_activity::AndroidApp;
use jni::{
    jni_sig,
    jni_str,
    objects::JObject,
    JValue,
    JavaVM,
};
use crate::package_fd::{
    inspect_owned_file,
    PeanutsPackageInspectionReport,
    PACKAGE_FORMAT_PFS0,
    PACKAGE_FORMAT_XCI,
    PACKAGE_INSPECTION_ABI_VERSION,
    PACKAGE_INSPECTION_OK,
};
use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};

#[derive(Clone, Copy, Debug)]
pub struct LaunchPackageInspection {
    pub status: i32,
    pub report: PeanutsPackageInspectionReport,
}

fn detach_launch_content_fd(app: &AndroidApp) -> Result<Option<OwnedFd>, String> {
    // The app's NativeActivity supplies a valid JVM pointer. attach_current_thread
    // scopes JNI local references and is safe if this worker was newly spawned.
    let jvm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    jvm.attach_current_thread(|env| -> jni::errors::Result<Option<OwnedFd>> {
        let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
        if activity_raw.is_null() {
            return Ok(None);
        }

        // SAFETY: activity_as_ptr is an unowned global reference whose lifetime
        // is bounded by AndroidApp. This closure runs before the Activity exits.
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
        let intent = env
            .call_method(
                &activity,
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
            // A normal launcher start has no external URI.
            return Ok(None);
        }

        // Restrict this entry point to ContentResolver-backed content URIs.
        let scheme = env
            .call_method(
                &uri,
                jni_str!("getScheme"),
                jni_sig!(() -> java.lang.String),
                &[],
            )?
            .l()?;
        if scheme.is_null() {
            return Err(jni::errors::Error::NullPtr("Uri.getScheme"));
        }
        let content_scheme = env.new_string("content")?;
        let is_content = env
            .call_method(
                &scheme,
                jni_str!("equals"),
                jni_sig!((other: java.lang.Object) -> boolean),
                &[JValue::Object(content_scheme.as_ref())],
            )?
            .z()?;
        if !is_content {
            return Err(jni::errors::Error::NullPtr("unsupported URI scheme"));
        }

        let resolver = env
            .call_method(
                &activity,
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

        // SAFETY: detachFd transfers a new, exclusively owned descriptor.
        Ok(Some(unsafe { OwnedFd::from_raw_fd(raw_fd) }))
    })
    .map_err(|error| format!("Android content provider open failed: {error:?}"))
}

/// Read and structurally inspect the package without crossing an application
/// JNI/FFI bridge. The package parser owns and closes the detached file.
pub fn inspect_launch_package(app: &AndroidApp) -> Result<Option<LaunchPackageInspection>, String> {
    // A SAF document-tree URI is a library root, not a single package file.
    if crate::android_saf::is_tree_launch_intent(app)? {
        return Ok(None);
    }
    let Some(owned_fd) = detach_launch_content_fd(app)? else {
        return Ok(None);
    };

    let file = File::from(owned_fd);
    let (status, report) = match inspect_owned_file(file) {
        Ok(report) => (PACKAGE_INSPECTION_OK, report),
        Err(status) => {
            let report = PeanutsPackageInspectionReport {
                abi_version: PACKAGE_INSPECTION_ABI_VERSION,
                status,
                ..PeanutsPackageInspectionReport::default()
            };
            (status, report)
        }
    };
    Ok(Some(LaunchPackageInspection { status, report }))
}

/// Open a provider-owned SAF document and inspect it with the bounded parser.
/// The descriptor is transferred into inspect_owned_file and closed on all paths.
pub fn inspect_saf_package_document(
    app: &AndroidApp,
    role: crate::android_saf::SafTreeRole,
    document_id: &str,
) -> Result<LaunchPackageInspection, String> {
    let file = crate::android_saf::open_package_document(app, role, document_id)?;
    let (status, report) = match inspect_owned_file(file) {
        Ok(report) => (PACKAGE_INSPECTION_OK, report),
        Err(status) => {
            let report = PeanutsPackageInspectionReport {
                abi_version: PACKAGE_INSPECTION_ABI_VERSION,
                status,
                ..PeanutsPackageInspectionReport::default()
            };
            (status, report)
        }
    };
    Ok(LaunchPackageInspection { status, report })
}

pub fn log_launch_package_result(result: LaunchPackageInspection) {
    if result.status != PACKAGE_INSPECTION_OK {
        eprintln!(
            "Rust package ingress rejected content: status={} format={} size={}",
            result.status,
            result.report.format,
            result.report.source_size_bytes
        );
        return;
    }

    let format = match result.report.format {
        PACKAGE_FORMAT_PFS0 => "PFS0",
        PACKAGE_FORMAT_XCI => "XCI",
        _ => "unknown",
    };
    eprintln!(
        "Rust package ingress inspected package structure: format={format} size={} entries={} nca_entries={} root_hashes={} secure_hashes={}",
        result.report.source_size_bytes,
        result.report.entry_count,
        result.report.nca_count,
        result.report.root_hashes_verified,
        result.report.secure_hashes_verified
    );
}
