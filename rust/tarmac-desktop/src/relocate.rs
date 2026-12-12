// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! Where the app runs, and moving it to Applications (macOS).
//!
//! An update replaces the app where it is: the .app bundle on macOS, the
//! AppImage on Linux. That needs the folder holding it to be writable, and
//! two common ways of opening a downloaded app on macOS leave it read-only:
//!
//! - **App Translocation**: an app still flagged as downloaded (quarantined)
//!   and opened from where it was downloaded or unzipped, rather than after
//!   being moved to Applications in Finder, runs from a randomised,
//!   read-only copy (`/private/var/folders/…/AppTranslocation/…`).
//! - **The disk image**: an app opened inside its mounted .dmg (`/Volumes/…`).
//!
//! place tells these apart from a folder the user simply cannot write to
//! (where, on macOS, the updater asks for an administrator's password, and
//! an AppImage on Linux cannot be updated),
//! so the updater can say which it is before it downloads anything, and in
//! the first two cases offer to move the app to Applications and reopen it
//! from there (move_to_applications; then, once the user has had the
//! chance to save, reopen), as a user would by
//! dragging it there in Finder.
//!
//! The move copies the bundle with `ditto` (which keeps its signature and
//! metadata), clears the quarantine flag on the copy with `xattr` (Gatekeeper
//! has already let this app through, and a moved app is not translocated
//! again), and puts it in place of any copy already there, keeping the old
//! one until the new one is in. Each runs by its full system path, with every
//! path passed as an argument, never spliced into a command. The copy it was
//! opened from is left where it was.

use std::path::{Path, PathBuf};

/// Where the running app is, as far as updating it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A folder the app can replace itself in.
    Writable,
    /// macOS: a read-only copy macOS made because the app was opened from
    /// where it was downloaded (App Translocation).
    Translocated,
    /// macOS: inside its mounted disk image.
    DiskImage,
    /// A folder the user cannot write to (the folder named).
    ReadOnly(PathBuf),
}

impl Place {
    /// can_move is whether moving the app to Applications fixes it.
    pub fn can_move(&self) -> bool {
        matches!(self, Place::Translocated | Place::DiskImage)
    }
}

/// bundle_of is the .app bundle holding exe on macOS
/// (`X.app/Contents/MacOS/x`), or None if exe is not in one.
pub fn bundle_of(exe: &Path) -> Option<PathBuf> {
    exe.ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
}

/// place is where the app at bundle (the .app or the AppImage) runs from:
/// writable is whether the folder holding it can be written to.
pub fn place(bundle: &Path, writable: bool) -> Place {
    let s = bundle.to_string_lossy();
    if s.contains("/AppTranslocation/") {
        return Place::Translocated;
    }
    if s.starts_with("/Volumes/") && !writable {
        return Place::DiskImage;
    }
    if writable {
        return Place::Writable;
    }
    Place::ReadOnly(bundle.parent().unwrap_or(bundle).to_path_buf())
}

/// writable is whether a file can be made in dir. Asking the file system
/// (access(2)) is not enough: a translocated app's folder reports the
/// user's permissions but is mounted read-only.
pub fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".update-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// here is the bundle the running app would replace in an update and where
/// it is, or None where the updater does not replace a bundle in place
/// (Windows runs an installer).
pub fn here() -> Option<(PathBuf, Place)> {
    let bundle = if cfg!(target_os = "macos") {
        bundle_of(&std::env::current_exe().ok()?)?
    } else if cfg!(target_os = "linux") {
        PathBuf::from(std::env::var_os("APPIMAGE")?)
    } else {
        return None;
    };
    let dir = bundle.parent()?;
    let place = match place(&bundle, writable(dir)) {
        // On macOS the updater asks for an administrator's password where
        // the user cannot write; a read-only volume it cannot help with.
        Place::ReadOnly(_) if cfg!(target_os = "macos") => Place::Writable,
        other => other,
    };
    Some((bundle, place))
}

/// applications is the folder the app moves to: /Applications when
/// system_writable (the user can write there, as an administrator can),
/// otherwise the user's own ~/Applications, as Finder offers.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn applications(system_writable: bool, home: Option<&Path>) -> Option<PathBuf> {
    if system_writable {
        Some(PathBuf::from("/Applications"))
    } else {
        home.map(|h| h.join("Applications"))
    }
}

/// swap_in puts staging at dest, in place of whatever is at dest. The old
/// copy is set aside first and removed only once staging is in; if staging
/// cannot be put in, the old copy goes back.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn swap_in(staging: &Path, dest: &Path) -> std::io::Result<()> {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let old = dest.with_file_name(format!(".{name}.old-{}", std::process::id()));
    let had_old = dest.symlink_metadata().is_ok();
    if had_old {
        std::fs::rename(dest, &old)?;
    }
    if let Err(e) = std::fs::rename(staging, dest) {
        if had_old {
            let _ = std::fs::rename(&old, dest);
        }
        return Err(e);
    }
    if had_old {
        let _ = std::fs::remove_dir_all(&old).or_else(|_| std::fs::remove_file(&old));
    }
    Ok(())
}

/// move_to_applications copies the app at bundle into Applications and
/// returns where it now is. macOS only.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn move_to_applications(bundle: &Path) -> Result<PathBuf, String> {
    let name = bundle
        .file_name()
        .ok_or_else(|| format!("{} has no name", bundle.display()))?;
    let system = Path::new("/Applications");
    let dir = applications(writable(system), dirs::home_dir().as_deref())
        .ok_or("no home folder to put an Applications folder in")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dest = dir.join(name);
    let staging = dir.join(format!(
        ".{}.moving-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&staging);
    let copied = std::process::Command::new("/usr/bin/ditto")
        .arg(bundle)
        .arg(&staging)
        .output()
        .map_err(|e| format!("could not run ditto: {e}"))?;
    if !copied.status.success() {
        let _ = std::fs::remove_dir_all(&staging);
        let why = String::from_utf8_lossy(&copied.stderr).trim().to_string();
        return Err(if why.is_empty() {
            format!("copying it into {} failed", dir.display())
        } else {
            why
        });
    }
    // A copy that keeps the flag would be translocated again.
    let _ = std::process::Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(&staging)
        .output();
    swap_in(&staging, &dest).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("{}: {e}", dest.display())
    })?;
    Ok(dest)
}

/// reopen opens the app at bundle once this process (pid) has quit, so the
/// two never run at once. The caller quits next.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn reopen(bundle: &Path, pid: u32) -> std::io::Result<()> {
    std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"while /bin/kill -0 "$1" 2>/dev/null; do /bin/sleep 0.2; done; exec /usr/bin/open "$2""#)
        .arg("sh")
        .arg(pid.to_string())
        .arg(bundle)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TestDir is a fresh folder under the system's temporary folder,
    /// removed when it is dropped.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            use std::hash::{BuildHasher, Hasher};
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u32(std::process::id());
            let dir = std::env::temp_dir().join(format!("tarmac-desktop-test-{:016x}", h.finish()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }

        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.0.join(rel)).unwrap()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_bundle_is_the_app_folder_above_the_executable() {
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/Example.app/Contents/MacOS/example-desktop"
            )),
            Some(PathBuf::from("/Applications/Example.app"))
        );
        assert_eq!(bundle_of(Path::new("/usr/bin/example-desktop")), None);
    }

    #[test]
    fn a_translocated_app_is_told_apart_from_a_read_only_folder() {
        let translocated = Path::new(
            "/private/var/folders/2f/t0vx/T/AppTranslocation/15831961-1850-497A/d/Example.app",
        );
        assert_eq!(place(translocated, false), Place::Translocated);
        assert_eq!(
            place(Path::new("/Volumes/Example/Example.app"), false),
            Place::DiskImage
        );
        assert_eq!(
            place(Path::new("/Volumes/External/Apps/Example.app"), true),
            Place::Writable
        );
        assert_eq!(
            place(Path::new("/Applications/Example.app"), false),
            Place::ReadOnly(PathBuf::from("/Applications"))
        );
        assert_eq!(
            place(Path::new("/Applications/Example.app"), true),
            Place::Writable
        );
        assert!(Place::Translocated.can_move());
        assert!(Place::DiskImage.can_move());
        assert!(!Place::ReadOnly(PathBuf::from("/Applications")).can_move());
    }

    #[test]
    fn a_folder_is_writable_only_if_a_file_can_be_made_in_it() {
        let dir = TestDir::new();
        assert!(writable(dir.path()));
        assert!(!writable(&dir.path().join("missing")));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_app_moves_to_the_users_applications_when_it_cannot_write_the_systems() {
        let home = Path::new("/Users/me");
        assert_eq!(
            applications(true, Some(home)),
            Some(PathBuf::from("/Applications"))
        );
        assert_eq!(
            applications(false, Some(home)),
            Some(PathBuf::from("/Users/me/Applications"))
        );
        assert_eq!(applications(false, None), None);
    }

    #[test]
    fn the_new_copy_replaces_the_old_one() {
        let dir = TestDir::new();
        dir.write("new/Contents/v", "2");
        dir.write("Example.app/Contents/v", "1");
        let dest = dir.path().join("Example.app");
        swap_in(&dir.path().join("new"), &dest).unwrap();
        assert_eq!(dir.read("Example.app/Contents/v"), "2");
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("Example.app")]);
    }

    #[test]
    fn a_failed_swap_puts_the_old_copy_back() {
        let dir = TestDir::new();
        dir.write("Example.app/Contents/v", "1");
        let dest = dir.path().join("Example.app");
        assert!(swap_in(&dir.path().join("missing"), &dest).is_err());
        assert_eq!(dir.read("Example.app/Contents/v"), "1");
    }

    #[test]
    fn the_new_copy_goes_in_where_there_was_none() {
        let dir = TestDir::new();
        dir.write("new/Contents/v", "2");
        swap_in(&dir.path().join("new"), &dir.path().join("Example.app")).unwrap();
        assert_eq!(dir.read("Example.app/Contents/v"), "2");
    }
}
