//! Rust-owned Storage Access Framework tree-grant and package-library layer.
//!
//! A tree URI must arrive with a persistable read grant. Android's built-in
//! NativeActivity does not expose Activity.onActivityResult through the NDK
//! callback table, so this module deliberately does not fake a folder-picker
//! result. It accepts a tree URI delivered to NativeActivity as launch data,
//! persists only a confirmed grant, and owns subsequent provider operations.

use core::fmt;

pub const SAF_TREE_ROLE_EXTRA: &str = "org.peanuts.atmosphere.saf.role";
pub const SAF_DIRECTORY_MIME_TYPE: &str = "vnd.android.document/directory";
pub const SAF_MAX_CHILDREN: usize = 1024;
pub const SAF_MAX_DOCUMENT_ID_BYTES: usize = 1024;
pub const SAF_MAX_DISPLAY_NAME_CHARS: usize = 512;

const FLAG_GRANT_READ_URI_PERMISSION: i32 = 0x0000_0001;
const FLAG_GRANT_WRITE_URI_PERMISSION: i32 = 0x0000_0002;
const FLAG_GRANT_PERSISTABLE_URI_PERMISSION: i32 = 0x0000_0040;
const URI_PERMISSION_FLAGS: i32 =
    FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_WRITE_URI_PERMISSION;

const PREFS_NAME: &str = "peanuts_rust_saf";
const GAMES_URI_KEY: &str = "games.tree_uri";
const UPDATES_URI_KEY: &str = "updates.tree_uri";
const DLC_URI_KEY: &str = "dlc.tree_uri";
const GAMES_FLAGS_KEY: &str = "games.grant_flags";
const UPDATES_FLAGS_KEY: &str = "updates.grant_flags";
const DLC_FLAGS_KEY: &str = "dlc.grant_flags";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SafTreeRole {
    Games,
    Updates,
    Dlc,
}

impl SafTreeRole {
    pub const ALL: [Self; 3] = [Self::Games, Self::Updates, Self::Dlc];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Games => "games",
            Self::Updates => "updates",
            Self::Dlc => "dlc",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Games => 0,
            Self::Updates => 1,
            Self::Dlc => 2,
        }
    }

    pub const fn uri_preference_key(self) -> &'static str {
        match self {
            Self::Games => GAMES_URI_KEY,
            Self::Updates => UPDATES_URI_KEY,
            Self::Dlc => DLC_URI_KEY,
        }
    }

    pub const fn flags_preference_key(self) -> &'static str {
        match self {
            Self::Games => GAMES_FLAGS_KEY,
            Self::Updates => UPDATES_FLAGS_KEY,
            Self::Dlc => DLC_FLAGS_KEY,
        }
    }

    pub fn from_intent_extra(value: Option<&str>) -> Option<Self> {
        match value {
            None | Some("") | Some("games") => Some(Self::Games),
            Some("updates") => Some(Self::Updates),
            Some("dlc") => Some(Self::Dlc),
            Some(_) => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafTreeGrant {
    pub role: SafTreeRole,
    /// Opaque provider URI. Never treat this as a filesystem path or log it.
    pub uri: String,
    pub read_granted: bool,
    pub write_granted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafPackageDocument {
    pub display_name: String,
    pub document_id: String,
    pub mime_type: String,
    pub size_bytes: Option<u64>,
}

/// Bounded package listing for one persisted folder role.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SafFolderLibrary {
    pub connected: bool,
    pub write_granted: bool,
    pub package_documents: Vec<SafPackageDocument>,
    /// Provider errors are display-safe; never include opaque URIs or paths.
    pub error: Option<String>,
}

/// Snapshot shared from a Rust provider worker to the Vulkan launcher UI.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SafLibrarySnapshot {
    pub folders: [SafFolderLibrary; 3],
}

impl SafLibrarySnapshot {
    pub fn folder(&self, role: SafTreeRole) -> &SafFolderLibrary {
        &self.folders[role.index()]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SafError {
    InvalidRole,
    InvalidTreeUri,
    MissingReadGrant,
    MissingPersistableGrant,
    PersistedGrantUnavailable,
    InvalidDocumentId,
    TooManyChildren,
    AllocationFailed,
    ProviderFailure,
}

impl fmt::Display for SafError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

pub fn package_extension_is_supported(name: &str) -> bool {
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    extension.is_some_and(|extension| {
        extension.eq_ignore_ascii_case("nsp") || extension.eq_ignore_ascii_case("xci")
    })
}

pub fn sanitize_display_name(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(SAF_MAX_DISPLAY_NAME_CHARS)
        .collect()
}

pub fn persistable_read_flags(intent_flags: i32) -> Result<i32, SafError> {
    if intent_flags & FLAG_GRANT_READ_URI_PERMISSION == 0 {
        return Err(SafError::MissingReadGrant);
    }
    if intent_flags & FLAG_GRANT_PERSISTABLE_URI_PERMISSION == 0 {
        return Err(SafError::MissingPersistableGrant);
    }
    let flags = intent_flags & URI_PERMISSION_FLAGS;
    if flags & FLAG_GRANT_READ_URI_PERMISSION == 0 {
        return Err(SafError::MissingReadGrant);
    }
    Ok(flags)
}

pub fn valid_document_id(document_id: &str) -> bool {
    !document_id.is_empty()
        && document_id.len() <= SAF_MAX_DOCUMENT_ID_BYTES
        && !document_id.chars().any(char::is_control)
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        package_extension_is_supported, persistable_read_flags, sanitize_display_name,
        valid_document_id, SafError, SafFolderLibrary, SafLibrarySnapshot,
        SafPackageDocument, SafTreeGrant, SafTreeRole, SAF_MAX_CHILDREN,
        SAF_TREE_ROLE_EXTRA, PREFS_NAME,
    };
    use android_activity::AndroidApp;
    use jni::{
        jni_sig,
        jni_str,
        objects::{JObject, JString},
        JValue,
        JavaVM,
    };
    use std::{
        fs::File,
        os::fd::{FromRawFd, OwnedFd},
    };

    macro_rules! read_java_string {
        ($env:expr, $object:expr) => {{
            let java_string = JString::cast_local($env, $object)?;
            java_string.try_to_string($env)?
        }};
    }

    fn activity_object<'local>(
        env: &mut jni::Env<'local>,
        app: &AndroidApp,
    ) -> jni::errors::Result<JObject<'local>> {
        let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
        if activity_raw.is_null() {
            return Err(jni::errors::Error::NullPtr("NativeActivity"));
        }
        // SAFETY: AndroidApp owns this global Activity reference for the
        // duration of the operation. Borrow it as a typed reference, then
        // create a local reference in this thread's current JNI frame.
        let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
        env.new_local_ref(&activity)
    }

    fn resolver_for_activity<'local>(
        env: &mut jni::Env<'local>,
        activity: &JObject<'local>,
    ) -> jni::errors::Result<JObject<'local>> {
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
        Ok(resolver)
    }

    fn preferences_for_activity<'local>(
        env: &mut jni::Env<'local>,
        activity: &JObject<'local>,
    ) -> jni::errors::Result<JObject<'local>> {
        let name = env.new_string(PREFS_NAME)?;
        let preferences = env
            .call_method(
                activity,
                jni_str!("getSharedPreferences"),
                jni_sig!(
                    (name: java.lang.String, mode: i32)
                        -> android.content.SharedPreferences
                ),
                &[JValue::Object(name.as_ref()), JValue::Int(0)],
            )?
            .l()?;
        if preferences.is_null() {
            return Err(jni::errors::Error::NullPtr("Activity.getSharedPreferences"));
        }
        Ok(preferences)
    }

    fn parse_uri<'local>(
        env: &mut jni::Env<'local>,
        value: &str,
    ) -> jni::errors::Result<JObject<'local>> {
        let encoded = env.new_string(value)?;
        env.call_static_method(
            jni_str!("android/net/Uri"),
            jni_str!("parse"),
            jni_sig!((value: java.lang.String) -> android.net.Uri),
            &[JValue::Object(encoded.as_ref())],
        )?
        .l()
    }

    fn is_tree_uri(
        env: &mut jni::Env<'_>,
        uri: &JObject<'_>,
    ) -> jni::errors::Result<bool> {
        env.call_static_method(
            jni_str!("android/provider/DocumentsContract"),
            jni_str!("isTreeUri"),
            jni_sig!((uri: android.net.Uri) -> boolean),
            &[JValue::Object(uri)],
        )?
        .z()
    }

    fn persisted_uri_flags(
        env: &mut jni::Env<'_>,
        resolver: &JObject<'_>,
        uri: &JObject<'_>,
    ) -> jni::errors::Result<i32> {
        let permissions = env
            .call_method(
                resolver,
                jni_str!("getPersistedUriPermissions"),
                jni_sig!(() -> java.util.List),
                &[],
            )?
            .l()?;
        if permissions.is_null() {
            return Err(jni::errors::Error::NullPtr(
                "ContentResolver.getPersistedUriPermissions",
            ));
        }
        let count = env
            .call_method(&permissions, jni_str!("size"), jni_sig!(() -> i32), &[])?
            .i()?
            .clamp(0, 256);
        for index in 0..count {
            let permission = env
                .call_method(
                    &permissions,
                    jni_str!("get"),
                    jni_sig!((index: i32) -> java.lang.Object),
                    &[JValue::Int(index)],
                )?
                .l()?;
            if permission.is_null() {
                continue;
            }
            let permission_uri = env
                .call_method(
                    &permission,
                    jni_str!("getUri"),
                    jni_sig!(() -> android.net.Uri),
                    &[],
                )?
                .l()?;
            if permission_uri.is_null() {
                continue;
            }
            let same_uri = env
                .call_method(
                    &permission_uri,
                    jni_str!("equals"),
                    jni_sig!((other: java.lang.Object) -> boolean),
                    &[JValue::Object(uri)],
                )?
                .z()?;
            if !same_uri {
                continue;
            }
            let read = env
                .call_method(
                    &permission,
                    jni_str!("isReadPermission"),
                    jni_sig!(() -> boolean),
                    &[],
                )?
                .z()?;
            let write = env
                .call_method(
                    &permission,
                    jni_str!("isWritePermission"),
                    jni_sig!(() -> boolean),
                    &[],
                )?
                .z()?;
            return Ok((if read { 1 } else { 0 }) | (if write { 2 } else { 0 }));
        }
        Ok(0)
    }

    fn persist_tree_grant(
        env: &mut jni::Env<'_>,
        resolver: &JObject<'_>,
        uri: &JObject<'_>,
        flags: i32,
    ) -> jni::errors::Result<()> {
        env.call_method(
            resolver,
            jni_str!("takePersistableUriPermission"),
            jni_sig!((uri: android.net.Uri, modeFlags: i32) -> void),
            &[JValue::Object(uri), JValue::Int(flags)],
        )?;
        Ok(())
    }

    fn release_tree_grant(
        env: &mut jni::Env<'_>,
        resolver: &JObject<'_>,
        uri: &JObject<'_>,
        flags: i32,
    ) -> jni::errors::Result<()> {
        env.call_method(
            resolver,
            jni_str!("releasePersistableUriPermission"),
            jni_sig!((uri: android.net.Uri, modeFlags: i32) -> void),
            &[JValue::Object(uri), JValue::Int(flags)],
        )?;
        Ok(())
    }

    fn persist_grant_metadata<'local>(
        env: &mut jni::Env<'local>,
        activity: &JObject<'local>,
        role: SafTreeRole,
        uri_text: &str,
        flags: i32,
    ) -> jni::errors::Result<bool> {
        let preferences = preferences_for_activity(env, activity)?;
        let editor = env
            .call_method(
                &preferences,
                jni_str!("edit"),
                jni_sig!(() -> android.content.SharedPreferences::Editor),
                &[],
            )?
            .l()?;
        let uri_key = env.new_string(role.uri_preference_key())?;
        let uri_value = env.new_string(uri_text)?;
        let flags_key = env.new_string(role.flags_preference_key())?;
        env.call_method(
            &editor,
            jni_str!("putString"),
            jni_sig!(
                (key: java.lang.String, value: java.lang.String)
                    -> android.content.SharedPreferences::Editor
            ),
            &[JValue::Object(uri_key.as_ref()), JValue::Object(uri_value.as_ref())],
        )?;
        env.call_method(
            &editor,
            jni_str!("putInt"),
            jni_sig!(
                (key: java.lang.String, value: i32)
                    -> android.content.SharedPreferences::Editor
            ),
            &[JValue::Object(flags_key.as_ref()), JValue::Int(flags)],
        )?;
        env.call_method(&editor, jni_str!("commit"), jni_sig!(() -> boolean), &[])?.z()
    }

    fn remove_grant_metadata<'local>(
        env: &mut jni::Env<'local>,
        activity: &JObject<'local>,
        role: SafTreeRole,
    ) -> jni::errors::Result<()> {
        let preferences = preferences_for_activity(env, activity)?;
        let editor = env
            .call_method(
                &preferences,
                jni_str!("edit"),
                jni_sig!(() -> android.content.SharedPreferences::Editor),
                &[],
            )?
            .l()?;
        let uri_key = env.new_string(role.uri_preference_key())?;
        let flags_key = env.new_string(role.flags_preference_key())?;
        env.call_method(
            &editor,
            jni_str!("remove"),
            jni_sig!((key: java.lang.String) -> android.content.SharedPreferences::Editor),
            &[JValue::Object(uri_key.as_ref())],
        )?;
        env.call_method(
            &editor,
            jni_str!("remove"),
            jni_sig!((key: java.lang.String) -> android.content.SharedPreferences::Editor),
            &[JValue::Object(flags_key.as_ref())],
        )?;
        let committed = env
            .call_method(&editor, jni_str!("commit"), jni_sig!(() -> boolean), &[])?
            .z()?;
        if committed { Ok(()) } else {
            Err(jni::errors::Error::NullPtr("SAF preference commit failed"))
        }
    }

    fn saved_uri_text<'local>(
        env: &mut jni::Env<'local>,
        activity: &JObject<'local>,
        role: SafTreeRole,
    ) -> jni::errors::Result<Option<String>> {
        let preferences = preferences_for_activity(env, activity)?;
        let key = env.new_string(role.uri_preference_key())?;
        let null = JObject::null();
        let saved = env
            .call_method(
                &preferences,
                jni_str!("getString"),
                jni_sig!(
                    (key: java.lang.String, defaultValue: java.lang.String)
                        -> java.lang.String
                ),
                &[JValue::Object(key.as_ref()), JValue::Object(&null)],
            )?
            .l()?;
        if saved.is_null() {
            Ok(None)
        } else {
            Ok(Some(read_java_string!(env, saved)))
        }
    }

    fn intent_tree_uri<'local>(
        env: &mut jni::Env<'local>,
        activity: &JObject<'local>,
    ) -> jni::errors::Result<Option<(JObject<'local>, i32, SafTreeRole)>> {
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
        if uri.is_null() || !is_tree_uri(env, &uri)? {
            return Ok(None);
        }
        let flags = env
            .call_method(&intent, jni_str!("getFlags"), jni_sig!(() -> i32), &[])?
            .i()?;
        let role_extra_key = env.new_string(SAF_TREE_ROLE_EXTRA)?;
        let role_object = env
            .call_method(
                &intent,
                jni_str!("getStringExtra"),
                jni_sig!((name: java.lang.String) -> java.lang.String),
                &[JValue::Object(role_extra_key.as_ref())],
            )?
            .l()?;
        let role_text = if role_object.is_null() {
            None
        } else {
            Some(read_java_string!(env, role_object))
        };
        let role = SafTreeRole::from_intent_extra(role_text.as_deref())
            .ok_or_else(|| jni::errors::Error::NullPtr("Invalid SAF tree role"))?;
        Ok(Some((uri, flags, role)))
    }

    pub fn is_tree_launch_intent(app: &AndroidApp) -> Result<bool, String> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> jni::errors::Result<bool> {
            let activity = activity_object(env, app)?;
            Ok(intent_tree_uri(env, &activity)?.is_some())
        })
        .map_err(|error| format!("SAF tree URI detection failed: {error:?}"))
    }

    /// Take and persist the tree URI delivered as this Activity's launch data.
    /// None means this is an ordinary launcher/package intent.
    pub fn ingest_launch_tree_intent(
        app: &AndroidApp,
    ) -> Result<Option<SafTreeGrant>, String> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> jni::errors::Result<Option<SafTreeGrant>> {
            let activity = activity_object(env, app)?;
            let Some((uri, intent_flags, role)) = intent_tree_uri(env, &activity)? else {
                return Ok(None);
            };
            let persist_flags =
                persistable_read_flags(intent_flags).map_err(|_| {
                    jni::errors::Error::NullPtr("SAF tree URI lacks persistable read grant")
                })?;
            let resolver = resolver_for_activity(env, &activity)?;
            persist_tree_grant(env, &resolver, &uri, persist_flags)?;

            let uri_object = env
                .call_method(&uri, jni_str!("toString"), jni_sig!(() -> java.lang.String), &[])?
                .l()?;
            let uri_text = read_java_string!(env, uri_object);
            let saved = persist_grant_metadata(env, &activity, role, &uri_text, persist_flags)?;
            if !saved {
                let _ = release_tree_grant(env, &resolver, &uri, persist_flags);
                return Err(jni::errors::Error::NullPtr("SAF tree grant metadata commit failed"));
            }

            Ok(Some(SafTreeGrant {
                role,
                uri: uri_text,
                read_granted: true,
                write_granted: persist_flags & 2 != 0,
            }))
        })
        .map_err(|error| format!("SAF tree grant could not be persisted: {error:?}"))
    }

    /// Restore all three role-specific tree grants. A URI left in preferences
    /// without a matching persisted provider grant is removed immediately.
    pub fn saved_tree_grants(app: &AndroidApp) -> Result<Vec<SafTreeGrant>, String> {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> jni::errors::Result<Vec<SafTreeGrant>> {
            let activity = activity_object(env, app)?;
            let resolver = resolver_for_activity(env, &activity)?;
            let mut grants = Vec::new();
            for role in SafTreeRole::ALL {
                let Some(uri_text) = saved_uri_text(env, &activity, role)? else {
                    continue;
                };
                let uri = parse_uri(env, &uri_text)?;
                let flags = persisted_uri_flags(env, &resolver, &uri)?;
                if flags & 1 == 0 || !is_tree_uri(env, &uri)? {
                    remove_grant_metadata(env, &activity, role)?;
                    continue;
                }
                if grants.try_reserve(1).is_err() {
                    return Err(jni::errors::Error::NullPtr("SAF grant list allocation failed"));
                }
                grants.push(SafTreeGrant {
                    role,
                    uri: uri_text,
                    read_granted: true,
                    write_granted: flags & 2 != 0,
                });
            }
            Ok(grants)
        })
        .map_err(|error| format!("SAF persisted grant restore failed: {error:?}"))
    }

    /// Build one bounded snapshot for the launcher without blocking its
    /// NativeActivity/Vulkan thread. Revoked grants are already removed by
    /// saved_tree_grants; each role retains an independent provider error.
    pub fn snapshot_package_library(
        app: &AndroidApp,
    ) -> Result<SafLibrarySnapshot, String> {
        let grants = saved_tree_grants(app)?;
        let mut snapshot = SafLibrarySnapshot::default();
        for role in SafTreeRole::ALL {
            let Some(grant) = grants.iter().find(|grant| grant.role == role) else {
                continue;
            };
            let folder = &mut snapshot.folders[role.index()];
            folder.connected = true;
            folder.write_granted = grant.write_granted;
            match list_package_documents(app, role) {
                Ok(documents) => folder.package_documents = documents,
                Err(error) => folder.error = Some(error),
            }
        }
        Ok(snapshot)
    }

    /// Enumerate direct children of the selected Games/Updates/DLC folder.
    /// Provider traversal is capped and only package files are returned.
    pub fn list_package_documents(
        app: &AndroidApp,
        role: SafTreeRole,
    ) -> Result<Vec<SafPackageDocument>, String> {
        let grant = saved_tree_grants(app)?
            .into_iter()
            .find(|grant| grant.role == role)
            .ok_or_else(|| SafError::PersistedGrantUnavailable.to_string())?;
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| -> jni::errors::Result<Vec<SafPackageDocument>> {
            let activity = activity_object(env, app)?;
            let resolver = resolver_for_activity(env, &activity)?;
            let uri = parse_uri(env, &grant.uri)?;
            let flags = persisted_uri_flags(env, &resolver, &uri)?;
            if flags & 1 == 0 || !is_tree_uri(env, &uri)? {
                return Err(jni::errors::Error::NullPtr("SAF read permission was revoked"));
            }
            let tree_document_id = env
                .call_static_method(
                    jni_str!("android/provider/DocumentsContract"),
                    jni_str!("getTreeDocumentId"),
                    jni_sig!((uri: android.net.Uri) -> java.lang.String),
                    &[JValue::Object(&uri)],
                )?
                .l()?;
            if tree_document_id.is_null() {
                return Err(jni::errors::Error::NullPtr("DocumentsContract tree document ID"));
            }
            let children_uri = env
                .call_static_method(
                    jni_str!("android/provider/DocumentsContract"),
                    jni_str!("buildChildDocumentsUriUsingTree"),
                    jni_sig!(
                        (treeUri: android.net.Uri, documentId: java.lang.String)
                            -> android.net.Uri
                    ),
                    &[JValue::Object(&uri), JValue::Object(&tree_document_id)],
                )?
                .l()?;
            if children_uri.is_null() {
                return Err(jni::errors::Error::NullPtr("DocumentsContract child URI"));
            }
            let null = JObject::null();
            let cursor = env
                .call_method(
                    &resolver,
                    jni_str!("query"),
                    jni_sig!("(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Landroid/database/Cursor;"),
                    &[
                        JValue::Object(&children_uri),
                        JValue::Object(&null),
                        JValue::Object(&null),
                        JValue::Object(&null),
                        JValue::Object(&null),
                    ],
                )?
                .l()?;
            if cursor.is_null() {
                return Ok(Vec::new());
            }

            let query_result = (|| -> jni::errors::Result<Vec<SafPackageDocument>> {
                let display_name_key = env.new_string("_display_name")?;
                let id_key = env.new_string("document_id")?;
                let mime_key = env.new_string("mime_type")?;
                let size_key = env.new_string("_size")?;
                let display_column = env
                    .call_method(
                        &cursor,
                        jni_str!("getColumnIndex"),
                        jni_sig!((columnName: java.lang.String) -> i32),
                        &[JValue::Object(display_name_key.as_ref())],
                    )?
                    .i()?;
                let id_column = env
                    .call_method(
                        &cursor,
                        jni_str!("getColumnIndex"),
                        jni_sig!((columnName: java.lang.String) -> i32),
                        &[JValue::Object(id_key.as_ref())],
                    )?
                    .i()?;
                let mime_column = env
                    .call_method(
                        &cursor,
                        jni_str!("getColumnIndex"),
                        jni_sig!((columnName: java.lang.String) -> i32),
                        &[JValue::Object(mime_key.as_ref())],
                    )?
                    .i()?;
                let size_column = env
                    .call_method(
                        &cursor,
                        jni_str!("getColumnIndex"),
                        jni_sig!((columnName: java.lang.String) -> i32),
                        &[JValue::Object(size_key.as_ref())],
                    )?
                    .i()?;
                if display_column < 0 || id_column < 0 {
                    return Err(jni::errors::Error::NullPtr("SAF provider omitted document columns"));
                }

                let mut packages = Vec::new();
                let mut inspected_rows = 0usize;
                loop {
                    let next = env
                        .call_method(&cursor, jni_str!("moveToNext"), jni_sig!(() -> boolean), &[])?
                        .z()?;
                    if !next {
                        break;
                    }
                    inspected_rows = inspected_rows.saturating_add(1);
                    if inspected_rows > SAF_MAX_CHILDREN {
                        return Err(jni::errors::Error::NullPtr("SAF folder child limit exceeded"));
                    }
                    let display_object = env
                        .call_method(
                            &cursor,
                            jni_str!("getString"),
                            jni_sig!((columnIndex: i32) -> java.lang.String),
                            &[JValue::Int(display_column)],
                        )?
                        .l()?;
                    let id_object = env
                        .call_method(
                            &cursor,
                            jni_str!("getString"),
                            jni_sig!((columnIndex: i32) -> java.lang.String),
                            &[JValue::Int(id_column)],
                        )?
                        .l()?;
                    if display_object.is_null() || id_object.is_null() {
                        continue;
                    }
                    let display_name = sanitize_display_name(&read_java_string!(env, display_object));
                    let document_id = read_java_string!(env, id_object);
                    if !package_extension_is_supported(&display_name)
                        || !valid_document_id(&document_id)
                    {
                        continue;
                    }
                    let mime_type = if mime_column >= 0 {
                        let value = env
                            .call_method(
                                &cursor,
                                jni_str!("getString"),
                                jni_sig!((columnIndex: i32) -> java.lang.String),
                                &[JValue::Int(mime_column)],
                            )?
                            .l()?;
                        if value.is_null() {
                            String::new()
                        } else {
                            read_java_string!(env, value)
                        }
                    } else {
                        String::new()
                    };
                    let size_bytes = if size_column >= 0 {
                        let size = env
                            .call_method(
                                &cursor,
                                jni_str!("getLong"),
                                jni_sig!((columnIndex: i32) -> i64),
                                &[JValue::Int(size_column)],
                            )?
                            .j()?;
                        u64::try_from(size).ok()
                    } else {
                        None
                    };
                    if packages.try_reserve(1).is_err() {
                        return Err(jni::errors::Error::NullPtr("SAF package list allocation failed"));
                    }
                    packages.push(SafPackageDocument {
                        display_name,
                        document_id,
                        mime_type,
                        size_bytes,
                    });
                }
                packages.sort_by(|left, right| left.display_name.cmp(&right.display_name));
                Ok(packages)
            })();
            let close_result = env
                .call_method(&cursor, jni_str!("close"), jni_sig!(() -> void), &[])
                .map(|_| ());
            let packages = query_result?;
            close_result?;
            Ok(packages)
        })
        .map_err(|error| format!("SAF folder enumeration failed: {error:?}"))
    }

    /// Open a package document as a detached, exclusively-owned descriptor.
    /// The caller owns the returned File and passes it to the bounded parser.
    pub fn open_package_document(
        app: &AndroidApp,
        role: SafTreeRole,
        document_id: &str,
    ) -> Result<File, String> {
        if !valid_document_id(document_id) {
            return Err(SafError::InvalidDocumentId.to_string());
        }
        let grant = saved_tree_grants(app)?
            .into_iter()
            .find(|grant| grant.role == role)
            .ok_or_else(|| SafError::PersistedGrantUnavailable.to_string())?;
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        let owned_fd = vm
            .attach_current_thread(|env| -> jni::errors::Result<OwnedFd> {
                let activity = activity_object(env, app)?;
                let resolver = resolver_for_activity(env, &activity)?;
                let tree_uri = parse_uri(env, &grant.uri)?;
                let flags = persisted_uri_flags(env, &resolver, &tree_uri)?;
                if flags & 1 == 0 || !is_tree_uri(env, &tree_uri)? {
                    return Err(jni::errors::Error::NullPtr("SAF read permission was revoked"));
                }
                let document_id = env.new_string(document_id)?;
                let document_uri = env
                    .call_static_method(
                        jni_str!("android/provider/DocumentsContract"),
                        jni_str!("buildDocumentUriUsingTree"),
                        jni_sig!(
                            (treeUri: android.net.Uri, documentId: java.lang.String)
                                -> android.net.Uri
                        ),
                        &[JValue::Object(&tree_uri), JValue::Object(document_id.as_ref())],
                    )?
                    .l()?;
                if document_uri.is_null() {
                    return Err(jni::errors::Error::NullPtr("DocumentsContract document URI"));
                }
                let mode = env.new_string("r")?;
                let descriptor = env
                    .call_method(
                        &resolver,
                        jni_str!("openFileDescriptor"),
                        jni_sig!(
                            (uri: android.net.Uri, mode: java.lang.String)
                                -> android.os.ParcelFileDescriptor
                        ),
                        &[JValue::Object(&document_uri), JValue::Object(mode.as_ref())],
                    )?
                    .l()?;
                if descriptor.is_null() {
                    return Err(jni::errors::Error::NullPtr("ContentResolver.openFileDescriptor"));
                }
                let raw_fd = env
                    .call_method(&descriptor, jni_str!("detachFd"), jni_sig!(() -> i32), &[])?
                    .i()?;
                if raw_fd < 0 {
                    return Err(jni::errors::Error::NullPtr("ParcelFileDescriptor.detachFd"));
                }
                // SAFETY: detachFd transfers exclusive descriptor ownership.
                Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
            })
            .map_err(|error| format!("SAF package descriptor open failed: {error:?}"))?;
        Ok(File::from(owned_fd))
    }
}

#[cfg(target_os = "android")]
pub use android::{
    ingest_launch_tree_intent, is_tree_launch_intent, list_package_documents,
    open_package_document, saved_tree_grants, snapshot_package_library,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_mapping_is_strict_and_defaults_to_games() {
        assert_eq!(SafTreeRole::from_intent_extra(None), Some(SafTreeRole::Games));
        assert_eq!(SafTreeRole::from_intent_extra(Some("games")), Some(SafTreeRole::Games));
        assert_eq!(SafTreeRole::from_intent_extra(Some("updates")), Some(SafTreeRole::Updates));
        assert_eq!(SafTreeRole::from_intent_extra(Some("dlc")), Some(SafTreeRole::Dlc));
        assert_eq!(SafTreeRole::from_intent_extra(Some("other")), None);
        assert_eq!(SafTreeRole::ALL.len(), 3);
    }

    #[test]
    fn role_indexes_and_empty_library_snapshot_are_stable() {
        assert_eq!(SafTreeRole::Games.index(), 0);
        assert_eq!(SafTreeRole::Updates.index(), 1);
        assert_eq!(SafTreeRole::Dlc.index(), 2);
        let snapshot = SafLibrarySnapshot::default();
        for role in SafTreeRole::ALL {
            let folder = snapshot.folder(role);
            assert!(!folder.connected);
            assert!(!folder.write_granted);
            assert!(folder.package_documents.is_empty());
            assert!(folder.error.is_none());
        }
        assert_eq!(SAF_MAX_CHILDREN, 1024);
    }

    #[test]
    fn role_preference_keys_do_not_collide() {
        let uri_keys = SafTreeRole::ALL.map(SafTreeRole::uri_preference_key);
        let flags_keys = SafTreeRole::ALL.map(SafTreeRole::flags_preference_key);
        for i in 0..uri_keys.len() {
            for j in 0..uri_keys.len() {
                if i != j {
                    assert_ne!(uri_keys[i], uri_keys[j]);
                    assert_ne!(flags_keys[i], flags_keys[j]);
                }
            }
        }
    }

    #[test]
    fn package_extension_filter_is_case_insensitive() {
        assert!(package_extension_is_supported("Mario.nsp"));
        assert!(package_extension_is_supported("backup.XCI"));
        assert!(!package_extension_is_supported("Mario.nsp.tmp"));
        assert!(!package_extension_is_supported("Mario.pkg"));
        assert!(!package_extension_is_supported(""));
    }

    #[test]
    fn persistable_grants_require_read_and_persistable_flags() {
        assert_eq!(persistable_read_flags(0x41), Ok(1));
        assert_eq!(persistable_read_flags(0x43), Ok(3));
        assert_eq!(persistable_read_flags(0x40), Err(SafError::MissingReadGrant));
        assert_eq!(persistable_read_flags(0x01), Err(SafError::MissingPersistableGrant));
    }

    #[test]
    fn display_names_are_bounded_and_strip_control_characters() {
        assert_eq!(sanitize_display_name("A\nB\tC"), "ABC");
        assert_eq!(
            sanitize_display_name(&"x".repeat(SAF_MAX_DISPLAY_NAME_CHARS + 20)).len(),
            SAF_MAX_DISPLAY_NAME_CHARS
        );
    }

    #[test]
    fn document_ids_are_opaque_but_bounded() {
        assert!(valid_document_id("primary:Games/Mario.nsp"));
        assert!(!valid_document_id(""));
        assert!(!valid_document_id(&"x".repeat(SAF_MAX_DOCUMENT_ID_BYTES + 1)));
        assert!(!valid_document_id("bad\nid"));
    }
}
