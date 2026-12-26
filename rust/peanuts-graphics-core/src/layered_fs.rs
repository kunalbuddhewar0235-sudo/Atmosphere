//! Read-only, priority-ordered filesystem overlays.
//!
//! The first layer has highest priority. A file found there shadows lower
//! layers; a missing file falls through. Directory listings are merged in
//! priority order, while a higher-priority file/directory type wins conflicts.
//! Mutating operations are deliberately absent: this mirrors Atmosphère's
//! read-only LayeredFS contract and prevents accidental writes to game content.

use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryType {
    File,
    Directory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryEntry {
    pub name: String,
    pub entry_type: EntryType,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LayeredFsError {
    InvalidPath,
    NotFound,
    NotDirectory,
    Io(String),
}

/// One immutable filesystem participating in an overlay.
pub trait ReadOnlyLayer: Send + Sync {
    /// Return the entry type, or None when this layer does not contain the path.
    fn entry_type(&self, normalized_path: &str) -> Result<Option<EntryType>, LayeredFsError>;

    /// Return file bytes. This is called only after entry_type reports File.
    fn read_file(&self, normalized_path: &str) -> Result<Option<Vec<u8>>, LayeredFsError>;

    /// Return this layer's immediate children. An empty vector means the
    /// directory is present but empty; None means it is absent in this layer.
    fn read_directory(
        &self,
        normalized_path: &str,
    ) -> Result<Option<Vec<DirectoryEntry>>, LayeredFsError>;
}

/// A read-only filesystem composed from layers in descending priority order.
pub struct LayeredFileSystem {
    layers: Vec<Arc<dyn ReadOnlyLayer>>,
}

impl LayeredFileSystem {
    /// The first supplied layer has the highest priority.
    pub fn new(layers: Vec<Arc<dyn ReadOnlyLayer>>) -> Result<Self, LayeredFsError> {
        if layers.is_empty() {
            return Err(LayeredFsError::NotFound);
        }
        Ok(Self { layers })
    }

    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    /// Open a file by resolving the first layer that contains it.
    pub fn open_file(&self, path: &str) -> Result<Vec<u8>, LayeredFsError> {
        let path = normalize_path(path)?;
        for layer in &self.layers {
            match layer.entry_type(&path)? {
                Some(EntryType::Directory) => return Err(LayeredFsError::NotDirectory),
                Some(EntryType::File) => {
                    return layer.read_file(&path)?.ok_or_else(|| {
                        LayeredFsError::Io("layer reported a file but could not read it".into())
                    });
                }
                None => {}
            }
        }
        Err(LayeredFsError::NotFound)
    }

    /// Merge a directory listing. The first occurrence of a name determines
    /// its type; same-name directories remain mergeable by subsequent layers.
    pub fn read_directory(&self, path: &str) -> Result<Vec<DirectoryEntry>, LayeredFsError> {
        let path = normalize_path(path)?;
        let mut merged: BTreeMap<String, EntryType> = BTreeMap::new();
        let mut found = false;

        for layer in &self.layers {
            match layer.entry_type(&path)? {
                Some(EntryType::File) => return Err(LayeredFsError::NotDirectory),
                Some(EntryType::Directory) => {}
                None => continue,
            }
            let Some(entries) = layer.read_directory(&path)? else {
                return Err(LayeredFsError::Io("layer reported a directory but could not list it".into()));
            };
            found = true;
            for entry in entries {
                validate_entry_name(&entry.name)?;
                match merged.get(&entry.name) {
                    None => {
                        merged.insert(entry.name, entry.entry_type);
                    }
                    Some(EntryType::Directory) if entry.entry_type == EntryType::Directory => {}
                    Some(_) => {}
                }
            }
        }

        if !found {
            return Err(LayeredFsError::NotFound);
        }
        Ok(merged
            .into_iter()
            .map(|(name, entry_type)| DirectoryEntry { name, entry_type })
            .collect())
    }
}

/// Normalize separators and dot components; reject traversal and malformed
/// components before passing paths to an underlying storage implementation.
pub fn normalize_path(path: &str) -> Result<String, LayeredFsError> {
    if path.as_bytes().contains(&0) || path.contains('\\') {
        return Err(LayeredFsError::InvalidPath);
    }
    let mut components = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => return Err(LayeredFsError::InvalidPath),
            value if value.len() > 0 => components.push(value),
            _ => return Err(LayeredFsError::InvalidPath),
        }
    }
    Ok(components.join("/"))
}

fn validate_entry_name(name: &str) -> Result<(), LayeredFsError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.as_bytes().contains(&0)
    {
        return Err(LayeredFsError::InvalidPath);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct MemoryLayer {
        files: BTreeMap<String, Vec<u8>>,
        directories: BTreeMap<String, Vec<DirectoryEntry>>,
    }

    impl ReadOnlyLayer for MemoryLayer {
        fn entry_type(&self, path: &str) -> Result<Option<EntryType>, LayeredFsError> {
            Ok(if self.files.contains_key(path) {
                Some(EntryType::File)
            } else if self.directories.contains_key(path) {
                Some(EntryType::Directory)
            } else {
                None
            })
        }

        fn read_file(&self, path: &str) -> Result<Option<Vec<u8>>, LayeredFsError> {
            Ok(self.files.get(path).cloned())
        }

        fn read_directory(
            &self,
            path: &str,
        ) -> Result<Option<Vec<DirectoryEntry>>, LayeredFsError> {
            Ok(self.directories.get(path).cloned())
        }
    }

    fn layer(files: &[(&str, &[u8])], dirs: &[(&str, &[(&str, EntryType)])]) -> Arc<dyn ReadOnlyLayer> {
        let mut result = MemoryLayer::default();
        for (path, bytes) in files {
            result.files.insert((*path).to_owned(), bytes.to_vec());
        }
        for (path, entries) in dirs {
            result.directories.insert(
                (*path).to_owned(),
                entries
                    .iter()
                    .map(|(name, entry_type)| DirectoryEntry {
                        name: (*name).to_owned(),
                        entry_type: *entry_type,
                    })
                    .collect(),
            );
        }
        Arc::new(result)
    }

    #[test]
    fn higher_priority_file_shadows_lower_layer() {
        let fs = LayeredFileSystem::new(vec![
            layer(&[("romfs/config.bin", b"mod")], &[]),
            layer(&[("romfs/config.bin", b"base")], &[]),
        ])
        .unwrap();
        assert_eq!(fs.open_file("/romfs/config.bin").unwrap(), b"mod");
    }

    #[test]
    fn missing_file_falls_through_to_base_layer() {
        let fs = LayeredFileSystem::new(vec![
            layer(&[], &[]),
            layer(&[("romfs/data.bin", b"base")], &[]),
        ])
        .unwrap();
        assert_eq!(fs.open_file("romfs/data.bin").unwrap(), b"base");
    }

    #[test]
    fn directory_listing_merges_layers_and_keeps_first_type_on_conflict() {
        let fs = LayeredFileSystem::new(vec![
            layer(
                &[],
                &[("romfs", &[("override", EntryType::File), ("mods", EntryType::Directory)])],
            ),
            layer(
                &[],
                &[("romfs", &[("override", EntryType::Directory), ("base", EntryType::File)])],
            ),
        ])
        .unwrap();
        let entries = fs.read_directory("romfs").unwrap();
        assert_eq!(
            entries,
            vec![
                DirectoryEntry { name: "base".into(), entry_type: EntryType::File },
                DirectoryEntry { name: "mods".into(), entry_type: EntryType::Directory },
                DirectoryEntry { name: "override".into(), entry_type: EntryType::File },
            ]
        );
    }

    #[test]
    fn rejects_parent_traversal_and_windows_separators() {
        assert_eq!(normalize_path("../outside"), Err(LayeredFsError::InvalidPath));
        assert_eq!(normalize_path("romfs\\..\\outside"), Err(LayeredFsError::InvalidPath));
        assert_eq!(normalize_path("romfs/./file"), Ok("romfs/file".into()));
    }

    #[test]
    fn higher_priority_directory_shadows_lower_priority_file() {
        let fs = LayeredFileSystem::new(vec![
            layer(&[], &[("romfs/config.bin", &[])]),
            layer(&[("romfs/config.bin", b"lower file")], &[]),
        ])
        .unwrap();
        assert_eq!(fs.open_file("romfs/config.bin"), Err(LayeredFsError::NotDirectory));
    }

    #[test]
    fn higher_priority_file_shadows_lower_priority_directory() {
        let fs = LayeredFileSystem::new(vec![
            layer(&[("romfs/config.bin", b"upper file")], &[]),
            layer(&[], &[("romfs/config.bin", &[])]),
        ])
        .unwrap();
        assert_eq!(fs.read_directory("romfs/config.bin"), Err(LayeredFsError::NotDirectory));
    }

    #[test]
    fn absent_paths_fail_closed() {
        let fs = LayeredFileSystem::new(vec![layer(&[], &[])]).unwrap();
        assert_eq!(fs.open_file("missing"), Err(LayeredFsError::NotFound));
        assert_eq!(fs.read_directory("missing"), Err(LayeredFsError::NotFound));
    }

    #[test]
    fn requires_at_least_one_layer() {
        assert!(matches!(
            LayeredFileSystem::new(Vec::new()),
            Err(LayeredFsError::NotFound)
        ));
    }
}
