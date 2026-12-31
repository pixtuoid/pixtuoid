//! A directory no watch covers, shared with `native_watch.rs` by `#[path]`.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Opened again on drop, a failed wait's included, or its `TempDir` can't
/// remove it.
pub(crate) struct Sealed(PathBuf);

impl Sealed {
    /// `None` for a root, which reads the directory anyway.
    pub(crate) fn within(dir: &Path) -> Option<Self> {
        let sealed = Self(dir.join("sealed"));
        std::fs::create_dir(&sealed.0).unwrap();
        std::fs::set_permissions(&sealed.0, Permissions::from_mode(0o000)).unwrap();
        std::fs::read_dir(&sealed.0).is_err().then_some(sealed)
    }
}

impl Drop for Sealed {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, Permissions::from_mode(0o755));
    }
}
