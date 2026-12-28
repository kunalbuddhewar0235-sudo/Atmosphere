//! No-JNI package storage for the Android NativeActivity build.
//!
//! SAF and ContentResolver access require calls into Android framework classes.
//! This module deliberately does not use JNI. Instead, it exposes bounded
//! app-specific storage folders under Android's external-files directory.
//! Users can copy NSP/XCI files into the displayed folders using USB or a
//! file manager that can access the app-specific directory.

use core::fmt;
use std::path::{Component, Path};

pub const SAF_MAX_CHILDREN: usize = 1024;
pub const SAF_MAX_DOCUMENT_ID_BYTES: usize = 1024;
pub const SAF_MAX_DISPLAY_NAME_CHARS: usize = 512;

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
    pub uri: String,
    pub read_granted: bool,
    pub write_granted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafPackageDocument {
    pub display_name: String,
    /// A single filename relative to the role's app-specific storage directory.
    pub document_id: String,
    pub mime_type: String,
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SafFolderLibrary {
    pub connected: bool,
    pub write_granted: bool,
    pub package_documents: Vec<SafPackageDocument>,
    pub storage_path: Option<String>,
    pub error: Option<String>,
}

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
    name.rsplit_once('.').is_some_and(|(_, extension)| {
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
    const READ: i32 = 0x01;
    const WRITE: i32 = 0x02;
    const PERSISTABLE: i32 = 0x40;
    if intent_flags & READ == 0 {
        return Err(SafError::MissingReadGrant);
    }
    if intent_flags & PERSISTABLE == 0 {
        return Err(SafError::MissingPersistableGrant);
    }
    let flags = intent_flags & (READ | WRITE);
    if flags & READ == 0 {
        return Err(SafError::MissingReadGrant);
    }
    Ok(flags)
}

pub fn valid_document_id(document_id: &str) -> bool {
    !document_id.is_empty()
        && document_id.len() <= SAF_MAX_DOCUMENT_ID_BYTES
        && !document_id.chars().any(char::is_control)
}

fn valid_local_package_filename(document_id: &str) -> bool {
    if !valid_document_id(document_id) || document_id.contains('/') || document_id.contains('\\\\') {
        return false;
    }
    let mut components = Path::new(document_id).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        package_extension_is_supported, sanitize_display_name, valid_local_package_filename,
        SafError, SafFolderLibrary, SafLibrarySnapshot, SafPackageDocument, SafTreeGrant,
        SafTreeRole, SAF_MAX_CHILDREN,
    };
    use android_activity::AndroidApp;
    use std::{
        fs::{self, File, OpenOptions},
        path::PathBuf,
    };

    fn role_directory(app: &AndroidApp, role: SafTreeRole) -> Result<PathBuf, String> {
        let base = app
            .external_data_path()
            .or_else(|| app.internal_data_path())
            .ok_or_else(|| "Android app-specific storage directory is unavailable".to_owned())?;
        let directory = base.join("peanuts-atmosphere").join(role.key());
        fs::create_dir_all(&directory)
            .map_err(|error| format!("could not prepare app-specific package folder: {error}"))?;
        Ok(directory)
    }

    pub fn is_tree_launch_intent(_app: &AndroidApp) -> Result<bool, String> {
        // NativeActivity's public Rust API does not expose framework Intent
        // data without JNI. The no-JNI build intentionally rejects URI ingress.
        Ok(false)
    }

    pub fn ingest_launch_tree_intent(
        _app: &AndroidApp,
    ) -> Result<Option<SafTreeGrant>, String> {
        Ok(None)
    }

    pub fn saved_tree_grants(_app: &AndroidApp) -> Result<Vec<SafTreeGrant>, String> {
        Ok(Vec::new())
    }

    pub fn snapshot_package_library(app: &AndroidApp) -> Result<SafLibrarySnapshot, String> {
        let mut snapshot = SafLibrarySnapshot::default();
        for role in SafTreeRole::ALL {
            let folder = &mut snapshot.folders[role.index()];
            match role_directory(app, role) {
                Ok(directory) => {
                    folder.connected = true;
                    folder.write_granted = true;
                    folder.storage_path = Some(directory.display().to_string());
                    match list_package_documents(app, role) {
                        Ok(documents) => folder.package_documents = documents,
                        Err(error) => folder.error = Some(error),
                    }
                }
                Err(error) => folder.error = Some(error),
            }
        }
        Ok(snapshot)
    }

    pub fn list_package_documents(
        app: &AndroidApp,
        role: SafTreeRole,
    ) -> Result<Vec<SafPackageDocument>, String> {
        let directory = role_directory(app, role)?;
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("could not read app-specific package folder: {error}"))?;
        let mut packages = Vec::new();
        let mut inspected = 0usize;
        for entry in entries {
            inspected = inspected.saturating_add(1);
            if inspected > SAF_MAX_CHILDREN {
                return Err(SafError::TooManyChildren.to_string());
            }
            let entry = entry.map_err(|error| format!("package folder entry failed: {error}"))?;
            let file_type = entry
                .file_type()
                .map_err(|error| format!("package file type query failed: {error}"))?;
            if !file_type.is_file() {
                continue;
            }
            let document_id = entry.file_name().into_string()
                .map_err(|_| "package filename is not valid UTF-8".to_owned())?;
            if !valid_local_package_filename(&document_id)
                || !package_extension_is_supported(&document_id)
            {
                continue;
            }
            let metadata = entry.metadata()
                .map_err(|error| format!("package metadata query failed: {error}"))?;
            let extension = document_id.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
            let mime_type = if extension.eq_ignore_ascii_case("xci") {
                "application/x-nintendo-switch-xci"
            } else {
                "application/x-nintendo-switch-nsp"
            };
            packages.try_reserve(1).map_err(|_| SafError::AllocationFailed.to_string())?;
            packages.push(SafPackageDocument {
                display_name: sanitize_display_name(&document_id),
                document_id,
                mime_type: mime_type.to_owned(),
                size_bytes: Some(metadata.len()),
            });
        }
        packages.sort_by(|left, right| left.display_name.cmp(&right.display_name));
        Ok(packages)
    }

    pub fn open_package_document(
        app: &AndroidApp,
        role: SafTreeRole,
        document_id: &str,
    ) -> Result<File, String> {
        if !valid_local_package_filename(document_id)
            || !package_extension_is_supported(document_id)
        {
            return Err(SafError::InvalidDocumentId.to_string());
        }
        let path = role_directory(app, role)?.join(document_id);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("package file is unavailable: {error}"))?;
        if !metadata.file_type().is_file() {
            return Err(SafError::InvalidDocumentId.to_string());
        }
        OpenOptions::new()
            .read(true)
            .open(&path)
            .map_err(|error| format!("could not open package file: {error}"))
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
            assert!(folder.storage_path.is_none());
            assert!(folder.error.is_none());
        }
        assert_eq!(SAF_MAX_CHILDREN, 1024);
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

    #[test]
    fn local_package_filenames_cannot_escape_storage_directories() {
        assert!(valid_local_package_filename("Mario.nsp"));
        assert!(valid_local_package_filename("backup.XCI"));
        assert!(!valid_local_package_filename("../Mario.nsp"));
        assert!(!valid_local_package_filename("Games/Mario.nsp"));
        assert!(!valid_local_package_filename(".."));
    }
}
