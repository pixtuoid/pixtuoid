//! A directory no watch covers, shared with `native_watch.rs` by `#[path]`.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use pixtuoid_core::harness::host::RunDir;

/// `None` for a root, which reads the directory anyway.
pub(crate) fn sealed(dir: &Path) -> Option<RunDir> {
    let sealed = RunDir::new(dir.join("sealed"));
    std::fs::create_dir(sealed.path()).unwrap();
    std::fs::set_permissions(sealed.path(), Permissions::from_mode(0o000)).unwrap();
    std::fs::read_dir(sealed.path()).is_err().then_some(sealed)
}
