//! Per-user private directories.
//!
//! Two rules drive this module:
//!
//! 1. **Never fall back to a shared location.** An earlier version put the
//!    device registry (and the OPC UA client key pair) under `std::env::temp_dir()`
//!    when `APPDATA`/`HOME` were missing. `/tmp` is world-readable on Unix, so that
//!    fallback silently downgraded the privacy of anything written there. Now the
//!    base directory is either found or the caller is told there is none.
//! 2. **Create directories 0700.** The registry and the PKI material are only for
//!    the account running DBX; on Unix the directory mode is set on creation and
//!    re-applied afterwards so an existing 0755 directory is tightened too.

use std::fs;
use std::path::PathBuf;

/// Base directory for plugin state, without the plugin name appended.
///
/// * Windows: `%LOCALAPPDATA%` (falls back to `%APPDATA%`, then `%USERPROFILE%`).
/// * Unix: `$XDG_DATA_HOME`, else `$HOME/.local/share`.
///
/// Returns `None` when the environment exposes no usable home directory; callers
/// must then keep state in memory instead of writing somewhere shared.
pub fn base_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        for key in ["LOCALAPPDATA", "APPDATA", "USERPROFILE"] {
            if let Ok(v) = std::env::var(key) {
                if !v.trim().is_empty() {
                    return Some(PathBuf::from(v));
                }
            }
        }
        return None;
    }
    for key in ["XDG_DATA_HOME", "HOME"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            let p = PathBuf::from(v);
            return Some(if key == "XDG_DATA_HOME" {
                p
            } else {
                p.join(".local").join("share")
            });
        }
    }
    None
}

/// `<base>/<sub>`, or `None` when there is no per-user base directory.
pub fn user_dir(sub: &str) -> Option<PathBuf> {
    base_dir().map(|b| b.join(sub))
}

/// Create `dir` and restrict it to the current user (0700 on Unix).
pub fn ensure_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // `create` is a no-op on an existing directory, so tighten whatever was
        // there before (e.g. a directory created by an older 0755 build).
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

/// Write `data` to `path` so that only the current user can read it (0600 on
/// Unix). The file is created fresh, so an older world-readable file at the same
/// path is replaced instead of being reused with its original mode.
pub fn write_private(path: &std::path::Path, data: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        // Both extension traits are required and neither is implied by the other:
        //   * `OpenOptionsExt`    -> `.mode(0o600)` on `OpenOptions` (create mode)
        //   * `PermissionsExt`    -> `fs::Permissions::from_mode(0o600)` below
        // `from_mode` is an *associated function of a trait*, not of the struct, so
        // without `PermissionsExt` in scope this block is E0599 on every Unix
        // target. Windows never compiles it (the `not(unix)` arm below is used
        // instead), so a missing import here only breaks the Linux/macOS runners --
        // exactly what shipped the asset-less v0.3.1 release.
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(data.as_bytes())?;
        f.sync_all()?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, data)
    }
}

/// Tighten an existing tree to owner-only: directories 0700, files 0600.
///
/// [`ensure_private_dir`] only covers directories we create. The OPC UA client
/// library writes its own application key pair, and it does so with a plain file
/// write, i.e. with the process umask (0644 on a default Linux). The 0700 parent
/// directory was therefore the *only* thing keeping the private key away from
/// other accounts — one `chmod` or one move of that directory and the key is
/// readable. This walks the tree and drops the group/other bits.
///
/// Symlinks are skipped: `set_permissions` follows them, so a link inside the
/// tree could otherwise be used to chmod a file outside it.
pub fn tighten_private_tree(root: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fn walk(dir: &std::path::Path) -> std::io::Result<()> {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let file_type = entry.file_type()?;
                let path = entry.path();
                if file_type.is_symlink() {
                    continue;
                }
                if file_type.is_dir() {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
                    walk(&path)?;
                } else if file_type.is_file() {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                }
            }
            Ok(())
        }

        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        walk(root)
    }
    #[cfg(not(unix))]
    {
        // Windows ACLs are inherited from the 0700-equivalent user profile
        // directory; there is no POSIX mode bit to tighten here.
        let _ = root;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_dir_is_never_the_temp_dir() {
        // Regression guard: the registry used to live under /tmp when the
        // environment was incomplete, which is world-readable on Unix.
        if let Some(dir) = user_dir("dbx-opcua-test") {
            let temp = std::env::temp_dir();
            assert!(
                !dir.starts_with(&temp),
                "user_dir must not resolve inside the temp dir: {}",
                dir.display()
            );
        }
    }

    #[test]
    fn private_file_round_trip() {
        let Some(dir) = user_dir("dbx-opcua-test") else {
            return;
        };
        let dir = dir.join("perm-test");
        ensure_private_dir(&dir).unwrap();
        let file = dir.join("probe.json");
        write_private(&file, "{\"a\":1}").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\"a\":1}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "file mode should be 0600, got {:o}", mode);
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "dir mode should be 0700, got {:o}", dir_mode);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// Regression guard: the OPC UA client writes its own key pair with a plain
    /// file write (0644 under a default umask), so the tree has to be tightened
    /// after the library created it.
    #[test]
    fn private_tree_is_tightened() {
        let Some(dir) = user_dir("dbx-opcua-test") else {
            return;
        };
        let dir = dir.join("tree-test");
        ensure_private_dir(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let nested = dir.join("private");
            fs::create_dir_all(&nested).unwrap();
            // Simulate what the crypto library leaves behind.
            fs::set_permissions(&nested, fs::Permissions::from_mode(0o755)).unwrap();
            let key = nested.join("client.pkey.der");
            fs::write(&key, b"secret").unwrap();
            fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();

            tighten_private_tree(&dir).unwrap();

            let key_mode = fs::metadata(&key).unwrap().permissions().mode() & 0o777;
            assert_eq!(key_mode, 0o600, "private key mode should be 0600, got {key_mode:o}");
            let nested_mode = fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
            assert_eq!(nested_mode, 0o700, "subdirectory mode should be 0700, got {nested_mode:o}");
        }
        #[cfg(not(unix))]
        {
            // Nothing to assert on Windows beyond "does not fail".
            tighten_private_tree(&dir).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
