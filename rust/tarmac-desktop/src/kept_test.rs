// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

use super::*;
use crate::git_access::App;
use crate::history::Kind;
use std::fs;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};

const APP: App = App {
    name: "Tool",
    env: "TOOL_DENY_GIT",
};

struct Fixture {
    top: PathBuf,
    root: PathBuf,
    kept: Kept,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.top);
    }
}

impl Fixture {
    fn new(denied: bool, has_folder: bool) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let top = std::env::temp_dir().join(format!(
            "tarmac-kept-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let root = top.join("project");
        fs::create_dir_all(&root).unwrap();
        let git = Arc::new(GitAccess::from_parts(
            APP,
            top.join("settings.json"),
            denied,
        ));
        let kept = Kept::new("Tool", has_folder.then(|| top.join("history")), git);
        Self { top, root, kept }
    }

    fn read(&self, path: &str) -> io::Result<Option<String>> {
        match fs::read_to_string(self.root.join(path)) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// save writes text to path as the app does, keeping it when is_kept.
    fn save(&self, path: &str, text: Option<&str>, is_kept: bool) {
        let about = About {
            label: "Edit".into(),
            kept: is_kept.then(|| path.to_string()).into_iter().collect(),
        };
        let changes = BTreeMap::from([(path.to_string(), text.map(String::from))]);
        let result: io::Result<()> = self.kept.write(
            &self.root,
            &about,
            &changes,
            &|p| self.read(p),
            || match text {
                Some(text) => fs::write(self.root.join(path), text),
                None => fs::remove_file(self.root.join(path)),
            },
        );
        result.unwrap();
    }
}

#[test]
fn a_save_is_a_step_with_its_label_and_generated_files_are_left_out() {
    let f = Fixture::new(false, true);
    f.save("a.md", Some("one"), true);
    f.save("made.md", Some("x"), false);
    let steps = f.kept.steps(&f.root).unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(
        (steps[0].label.as_str(), steps[0].kind),
        ("Edit", Kind::App)
    );
    let texts = f.kept.texts(&f.root, steps[0].id).unwrap();
    assert_eq!(texts.before["a.md"], None);
    assert_eq!(texts.after["a.md"].as_deref(), Some("one"));
    f.kept.clear().unwrap();
    assert!(f.kept.steps(&f.root).unwrap().is_empty());
}

#[test]
fn a_file_the_app_made_may_be_deleted_while_it_is_as_the_app_left_it() {
    let f = Fixture::new(false, true);
    fs::write(f.root.join("theirs.md"), "x").unwrap();
    f.save("theirs.md", Some("y"), true);
    f.save("mine.md", Some("one"), true);
    f.save("mine.md", Some("two"), true);
    assert!(!f.kept.may_delete(&f.root, "theirs.md"));
    assert!(f.kept.may_delete(&f.root, "mine.md"));
    fs::write(f.root.join("mine.md"), "typed").unwrap();
    assert!(!f.kept.may_delete(&f.root, "mine.md"));
}

#[test]
fn a_file_a_failed_write_never_made_is_not_the_apps() {
    let f = Fixture::new(false, true);
    let changes = BTreeMap::from([("a.md".to_string(), Some("one".to_string()))]);
    let result: Result<(), &str> =
        f.kept
            .write(&f.root, &About::default(), &changes, &|p| f.read(p), || {
                Err("disk full")
            });
    assert_eq!(result, Err("disk full"));
    fs::write(f.root.join("a.md"), "one").unwrap();
    assert!(!f.kept.may_delete(&f.root, "a.md"));
}

#[test]
fn a_look_at_the_project_during_a_save_waits_for_it() {
    let f = Fixture::new(false, true);
    f.save("a.md", Some("one"), true);
    let about = About {
        label: "Second".into(),
        kept: vec!["a.md".into()],
    };
    let changes = BTreeMap::from([("a.md".to_string(), Some("two".to_string()))]);
    std::thread::scope(|threads| {
        let result: io::Result<()> =
            f.kept.write(&f.root, &about, &changes, &|p| f.read(p), || {
                let look = threads.spawn(|| {
                    f.kept
                        .sync(&f.root, &["a.md".into()], &Cause::Changed, &|p| f.read(p))
                });
                std::thread::sleep(std::time::Duration::from_millis(100));
                assert!(!look.is_finished(), "it waits");
                fs::write(f.root.join("a.md"), "two")
            });
        result.unwrap();
    });
    let steps = f.kept.steps(&f.root).unwrap();
    let labels: Vec<&str> = steps.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["Second", "Edit"]);
    let texts = f.kept.texts(&f.root, steps[0].id).unwrap();
    assert_eq!(texts.before["a.md"].as_deref(), Some("one"));
}

#[test]
fn a_save_works_with_no_folder_for_history_and_the_rest_says_why() {
    let f = Fixture::new(false, false);
    f.save("a.md", Some("one"), true);
    assert_eq!(f.read("a.md").unwrap().as_deref(), Some("one"));
    let said = f.kept.steps(&f.root).unwrap_err();
    assert!(said.contains("no folder for its data"), "{said}");
    let said = f
        .kept
        .sync(&f.root, &[], &Cause::Opened, &|p| f.read(p))
        .unwrap_err();
    assert!(said.contains("Your files are saved as usual"), "{said}");
    f.kept.clear().unwrap();
}

#[test]
fn a_change_by_something_else_is_found_and_a_missing_step_is_told_of() {
    let f = Fixture::new(false, true);
    fs::write(f.root.join("a.md"), "one").unwrap();
    let paths = ["a.md".to_string()];
    f.kept
        .sync(&f.root, &paths, &Cause::Opened, &|p| f.read(p))
        .unwrap();
    fs::write(f.root.join("a.md"), "two").unwrap();
    f.kept
        .sync(&f.root, &paths, &Cause::Changed, &|p| f.read(p))
        .unwrap();
    assert_eq!(f.kept.steps(&f.root).unwrap()[0].kind, Kind::Outside);
    let said = f.kept.texts(&f.root, 99).unwrap_err();
    assert!(said.contains("no longer kept"), "{said}");
}

#[test]
fn git_is_not_read_while_git_access_is_off() {
    let f = Fixture::new(true, true);
    assert_eq!(
        f.kept.look(&f.root, &["a.md".to_string()], &|p| f.read(p)),
        None
    );
    assert!(f
        .kept
        .versions(&f.root, "a.md")
        .unwrap_err()
        .contains("TOOL_DENY_GIT"));
    assert!(f.kept.version_text(&f.root, "a.md", "abc").is_err());
}

#[test]
fn a_file_that_cannot_be_read_is_one_git_cannot_be_asked_about() {
    let f = Fixture::new(false, true);
    fs::create_dir(f.root.join("folder.md")).unwrap();
    let look = f
        .kept
        .look(&f.root, &["folder.md".to_string()], &|p| f.read(p))
        .unwrap();
    assert_eq!(look.files["folder.md"], Held::Unknown);
    assert!(f.kept.versions(&f.root, "a.md").is_err());
    assert!(f.kept.version_text(&f.root, "a.md", "abc").is_err());
}
