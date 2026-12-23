// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! What an app keeps and can tell of a project's older texts: its History
//! ([`crate::history`]) and git's ([`crate::project_git`]), behind the Git
//! access setting. Each app's own commands are one call here; what a path
//! may name, and how it is read, stays the app's.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;

use crate::git_access::GitAccess;
use crate::history::{now, Cause, Created, History, Reader, StepView, Texts};
use crate::project_git::{self, Held, Look, Version};

/// The most steps the page lists at once.
const LISTED: usize = 500;

/// What the page says of a write: what History calls it, and which of its
/// files History keeps (not those the app makes from the others).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct About {
    pub label: String,
    pub kept: Vec<String>,
}

/// See the module.
#[derive(Debug)]
pub struct Kept {
    app: &'static str,
    history: History,
    created: Created,
    git: Arc<GitAccess>,
}

impl Kept {
    /// new keeps the History of app's projects under dir; with none, the
    /// app works as it does otherwise and says why there is no History.
    pub fn new(app: &'static str, dir: Option<PathBuf>, git: Arc<GitAccess>) -> Self {
        Self {
            app,
            history: History::new(app, dir.unwrap_or_default()),
            created: Created::default(),
            git,
        }
    }

    /// write runs a write of changes to root's files, keeping their texts
    /// from before and after it, and notes the files it created. What the
    /// write gives is given back, whatever becomes of the History.
    pub fn write<T, E>(
        &self,
        root: &Path,
        about: &About,
        changes: &BTreeMap<String, Option<String>>,
        read: Reader,
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let kept: BTreeMap<String, Option<String>> = changes
            .iter()
            .filter(|(path, _)| about.kept.contains(path))
            .map(|(path, text)| (path.clone(), text.clone()))
            .collect();
        let existed: BTreeMap<&String, bool> = changes
            .keys()
            .map(|path| (path, !matches!(read(path), Ok(None))))
            .collect();
        // Held to the end, so that a look at the project waits for the save.
        let begun = if kept.is_empty() {
            None
        } else {
            self.history
                .saving(root)
                .and_then(|held| {
                    let step = self.history.begin(root, &about.label, &kept, read, now())?;
                    Ok(step.map(|id| (held, id)))
                })
                .unwrap_or_else(|e| self.log("could not keep the texts before a save", &e))
        };
        let result = write();
        for (path, text) in changes {
            // Only what landed: a write can fail part way.
            if read(path).is_ok_and(|there| there == *text) {
                let existed = existed.get(path).copied().unwrap_or(true);
                self.created
                    .wrote(&root.join(path), existed, text.as_deref());
            }
        }
        if let Some((_held, id)) = begun {
            if let Err(e) = self.history.finish(root, id, read) {
                self.log::<()>("could not keep the texts after a save", &e);
            }
        }
        result
    }

    /// log tells of a failure that must not stop what the user asked for.
    fn log<T>(&self, what: &str, e: &std::io::Error) -> Option<T> {
        eprintln!("{}: {what}: {e}", self.app.to_lowercase());
        None
    }

    /// may_delete reports whether the app created path, one of root's
    /// files, and it still holds what the app wrote there, or nothing is
    /// there to delete.
    pub fn may_delete(&self, root: &Path, path: &str) -> bool {
        self.created.may_delete(&root.join(path))
    }

    /// sync looks at paths for changes made by something else.
    pub fn sync(
        &self,
        root: &Path,
        paths: &[String],
        cause: &Cause,
        read: Reader,
    ) -> Result<(), String> {
        let head = (!self.git.denied())
            .then(|| project_git::find(root))
            .flatten()
            .and_then(|repo| repo.head());
        self.history
            .sync(root, paths, cause, head, read, now())
            .map_err(|e| {
                format!("History could not be updated: {e}. Your files are saved as usual.")
            })
    }

    /// steps is root's History, the newest step first.
    pub fn steps(&self, root: &Path) -> Result<Vec<StepView>, String> {
        self.history
            .steps(root, LISTED)
            .map_err(|e| format!("History could not be read: {e}. Close it and open it again."))
    }

    /// texts is the texts of one step.
    pub fn texts(&self, root: &Path, id: u64) -> Result<Texts, String> {
        self.history.texts(root, id).map_err(|e| {
            format!("That version could not be read: {e}. Choose another, or look in git.")
        })
    }

    /// clear forgets the History of every project.
    pub fn clear(&self) -> Result<(), String> {
        self.history
            .clear()
            .map_err(|e| format!("History could not be cleared: {e}. Try again."))
    }

    /// look tells what git has of paths, or None with Git access off.
    pub fn look(&self, root: &Path, paths: &[String], read: Reader) -> Option<Look> {
        if self.git.denied() {
            return None;
        }
        let mut files = BTreeMap::new();
        let mut unread = Vec::new();
        for path in paths {
            match read(path) {
                Ok(text) => {
                    files.insert(path.clone(), text.map(String::into_bytes));
                }
                Err(_) => unread.push(path.clone()),
            }
        }
        let mut look = project_git::look(root, &files);
        look.files
            .extend(unread.into_iter().map(|path| (path, Held::Unknown)));
        Some(look)
    }

    /// versions lists the commits that changed path.
    pub fn versions(&self, root: &Path, path: &str) -> Result<Vec<Version>, String> {
        self.git.check("Show versions in git")?;
        project_git::versions(root, path)
    }

    /// version_text is path as commit has it, or None where it has none.
    pub fn version_text(
        &self,
        root: &Path,
        path: &str,
        commit: &str,
    ) -> Result<Option<String>, String> {
        self.git.check("Show versions in git")?;
        project_git::version_text(root, path, commit)
    }
}

#[cfg(test)]
#[path = "kept_test.rs"]
mod tests;
