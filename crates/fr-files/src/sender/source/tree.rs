//! Bounded selection of a locally supplied directory descriptor. Never reopen a
//! child by an absolute/cwd path, and never follow links or open special devices.
use super::{Error, File, Identity, identity, unchanged};
use crate::receive::directory::{
    MAX_TREE_ENTRIES, MAX_TREE_NAMES_BYTES, MAX_TREE_NODES, path_components,
};
use crate::rx::fs::{self, AtFlags, FileType, Mode, OFlags};

pub(super) struct Selected {
    pub path: String,
    pub contents: Contents,
}
pub(super) enum Contents {
    File { file: File, original: Identity },
    // The directory's descriptor and identity remain in Selection::directories.
    // Structural entries never borrow a file reader or a filesystem byte size.
    Directory,
}
impl Selected {
    pub(super) fn size(&self) -> u64 {
        match &self.contents {
            Contents::File { original, .. } => original.2,
            Contents::Directory => 0,
        }
    }
}
pub(super) struct Selection {
    pub entries: Vec<Selected>,
    // Retain and recheck directory identity/mtime/ctime as well as every file.
    // A changing tree is refused, not silently described as a stable snapshot.
    directories: Vec<(File, Identity)>,
    bytes: u64,
    names: usize,
    nodes: usize,
    maximum_nodes: usize,
    roots: Option<crate::sync::SourceRoot>,
}
impl Selection {
    pub(super) fn new(
        file: File,
        name: &str,
        directory: bool,
        maximum: u64,
        check: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Self, Error> {
        Self::with_node_limit(file, name, directory, maximum, MAX_TREE_NODES, check)
    }

    pub(super) fn with_node_limit(
        file: File,
        name: &str,
        directory: bool,
        maximum: u64,
        maximum_nodes: usize,
        check: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Self, Error> {
        Self::with_node_limit_and_roots(file, name, directory, maximum, maximum_nodes, None, check)
    }

    pub(super) fn with_node_limit_and_roots(
        file: File,
        name: &str,
        directory: bool,
        maximum: u64,
        maximum_nodes: usize,
        roots: Option<&crate::sync::SourceRoot>,
        check: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Self, Error> {
        check()?;
        let m = file.metadata()?;
        let original = identity(&m);
        let mut selection = Self {
            entries: Vec::new(),
            directories: Vec::new(),
            bytes: 0,
            names: name.len(),
            nodes: 0,
            maximum_nodes: maximum_nodes.min(MAX_TREE_NODES),
            roots: roots.cloned(),
        };
        if directory {
            if !m.is_dir() {
                return Err(Error::Source);
            }
            selection.check_directory(&file)?;
            selection.directories.push((file, original));
            selection.visit(0, "", maximum, check)?;
            selection.entries.sort_by(|a, b| a.path.cmp(&b.path));
        } else {
            if !m.is_file() || m.len() > maximum {
                return Err(Error::Source);
            }
            selection.bytes = m.len();
            selection.entries.push(Selected {
                path: name.to_owned(),
                contents: Contents::File { file, original },
            });
        }
        selection.check(check)?;
        Ok(selection)
    }
    fn visit(
        &mut self,
        parent: usize,
        prefix: &str,
        maximum: u64,
        check: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let before = self.entries.len();
        let mut iterator =
            fs::Dir::read_from(&self.directories[parent].0).map_err(std::io::Error::from)?;
        while let Some(entry) = iterator.read() {
            check()?;
            let entry = entry.map_err(std::io::Error::from)?;
            let name = entry.file_name().to_str().map_err(|_| Error::Name)?;
            if matches!(name, "." | "..") {
                continue;
            }
            crate::receive::validate_name(name).map_err(|_| Error::Name)?;
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            path_components(&path).map_err(|_| Error::Limits)?;
            if self.nodes >= self.maximum_nodes {
                return Err(Error::Limits);
            }
            self.nodes += 1;
            self.names = self.names.checked_add(path.len()).ok_or(Error::Limits)?;
            if self.names > MAX_TREE_NAMES_BYTES {
                return Err(Error::Limits);
            }
            let parent_fd = &self.directories[parent].0;
            let stat = fs::statat(parent_fd, name, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(std::io::Error::from)?;
            let kind = FileType::from_raw_mode(stat.st_mode);
            if !matches!(kind, FileType::RegularFile | FileType::Directory) {
                return Err(Error::Source);
            }
            let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            if kind == FileType::Directory {
                flags |= OFlags::DIRECTORY;
            }
            let file: File = fs::openat(parent_fd, name, flags, Mode::empty())
                .map_err(std::io::Error::from)?
                .into();
            let m = file.metadata()?;
            // Detect replacement between no-follow classification and opening.
            // NONBLOCK also prevents a racing FIFO from hanging this disk owner.
            if m.dev() != device(&stat) || m.ino() != stat.st_ino {
                return Err(Error::SourceChanged);
            }
            let original = identity(&m);
            if kind == FileType::Directory {
                if !m.is_dir() {
                    return Err(Error::SourceChanged);
                }
                self.check_directory(&file)?;
                let index = self.directories.len();
                self.directories.push((file, original));
                self.visit(index, &path, maximum, check)?;
            } else {
                if !m.is_file() {
                    return Err(Error::SourceChanged);
                }
                if self.entries.len() >= MAX_TREE_ENTRIES {
                    return Err(Error::Limits);
                }
                self.bytes = self.bytes.checked_add(m.len()).ok_or(Error::Limits)?;
                if self.bytes > maximum {
                    return Err(Error::Limits);
                }
                self.entries.push(Selected {
                    path,
                    contents: Contents::File { file, original },
                });
            }
        }
        unchanged(&self.directories[parent].0, &self.directories[parent].1)?;
        // ATP's canonical zero-content Directory metadata preserves empty leaves.
        // Ancestors remain implicit; an empty selected root needs no entry.
        if parent != 0 && self.entries.len() == before {
            if self.entries.len() >= MAX_TREE_ENTRIES {
                return Err(Error::Limits);
            }
            self.entries.push(Selected {
                path: prefix.to_owned(),
                contents: Contents::Directory,
            });
        }
        Ok(())
    }
    pub(super) fn check(&self, check: &mut impl FnMut() -> Result<(), Error>) -> Result<(), Error> {
        check()?;
        for (fd, original) in &self.directories {
            self.check_directory(fd)?;
            unchanged(fd, original)?;
        }
        for entry in &self.entries {
            if let Contents::File { file, original } = &entry.contents {
                unchanged(file, original)?;
            }
        }
        check()
    }
    fn check_directory(&self, file: &File) -> Result<(), Error> {
        #[cfg(unix)]
        if let Some(roots) = &self.roots {
            roots.check_directory(file).map_err(|_| Error::Source)?;
        }
        #[cfg(not(unix))]
        let _ = (file, &self.roots);
        Ok(())
    }
    pub(super) fn total_bytes(&self) -> u64 {
        self.bytes
    }
    #[cfg(unix)]
    pub(super) fn inspected_entries(&self) -> usize {
        self.nodes
    }

    /// Move checked descriptors into the bounded inspection cache. Nothing is
    /// cloned: uncached files and non-root directories close when consumed.
    #[cfg(unix)]
    pub(super) fn into_entries_and_root(self) -> (Vec<Selected>, Option<File>) {
        let root = self.directories.into_iter().next().map(|(file, _)| file);
        (self.entries, root)
    }
}
use crate::rx::MetadataExt;

/// `st_dev` widened exactly as std's `MetadataExt::dev` widens it (the
/// Windows stand-in `Stat` is Linux-shaped).
#[cfg(any(target_os = "linux", windows))]
fn device(stat: &fs::Stat) -> u64 {
    stat.st_dev
}
/// `st_dev` widened exactly as std's `MetadataExt::dev` widens it (macOS
/// `dev_t` is `i32`; std sign-extends it).
#[cfg(not(any(target_os = "linux", windows)))]
#[allow(clippy::cast_sign_loss, reason = "a device number is a bit pattern")]
fn device(stat: &fs::Stat) -> u64 {
    stat.st_dev as u64
}
