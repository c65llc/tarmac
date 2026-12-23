// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

const DAY: u64 = 24 * 60 * 60 * 1000;
const T: u64 = 100 * DAY;

/// A project folder and a History beside it, removed when dropped.
struct Fixture {
    top: PathBuf,
    root: PathBuf,
    history: History,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.top);
    }
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let top = std::env::temp_dir().join(format!(
            "tarmac-history-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let root = top.join("project");
        fs::create_dir_all(&root).unwrap();
        let history = History::new("Tool", top.join("data/history"));
        Self { top, root, history }
    }

    /// again is the History as another run of the app opens it.
    fn again(&self) -> History {
        History::new("Tool", self.top.join("data/history"))
    }

    fn put(&self, path: &str, text: Option<&str>) {
        match text {
            Some(text) => fs::write(self.root.join(path), text).unwrap(),
            None => fs::remove_file(self.root.join(path)).unwrap(),
        }
    }

    fn read(&self, path: &str) -> io::Result<Option<String>> {
        match fs::read_to_string(self.root.join(path)) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn sync(&self, paths: &[&str], cause: Cause, head: Option<&str>, at: u64) {
        let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        self.history
            .sync(
                &self.root,
                &paths,
                &cause,
                head.map(str::to_string),
                &|p| self.read(p),
                at,
            )
            .unwrap();
    }

    fn begin(&self, changes: &[(&str, Option<&str>)], at: u64) -> Option<u64> {
        let changes = changes
            .iter()
            .map(|(p, t)| (p.to_string(), t.map(str::to_string)))
            .collect();
        self.history
            .begin(&self.root, "Edit", &changes, &|p| self.read(p), at)
            .unwrap()
    }

    /// save writes as the app does.
    fn save(&self, changes: &[(&str, Option<&str>)], at: u64) -> u64 {
        let id = self.begin(changes, at).unwrap();
        for (path, text) in changes {
            self.put(path, *text);
        }
        self.history
            .finish(&self.root, id, &|p| self.read(p))
            .unwrap();
        id
    }

    fn steps(&self) -> Vec<StepView> {
        self.history.steps(&self.root, 1000).unwrap()
    }

    fn labels(&self) -> Vec<String> {
        self.steps().into_iter().map(|s| s.label).collect()
    }
}

fn some(text: &str) -> Option<String> {
    Some(text.to_string())
}

#[test]
fn a_save_keeps_the_text_before_and_after() {
    let f = Fixture::new();
    f.put("a", Some("one"));
    f.sync(&["a"], Cause::Opened, None, T);
    assert_eq!(f.steps(), [], "the first look only takes the files in");
    let id = f.save(&[("a", Some("two")), ("b", Some("new"))], T + 1);
    let steps = f.steps();
    assert_eq!(
        (steps[0].kind, steps[0].label.as_str()),
        (Kind::App, "Edit")
    );
    assert_eq!(
        steps[0]
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.change))
            .collect::<Vec<_>>(),
        [("a", "changed"), ("b", "created")]
    );
    let texts = f.history.texts(&f.root, id).unwrap();
    assert_eq!(texts.before["a"], some("one"));
    assert_eq!(texts.before["b"], None);
    assert_eq!(texts.after["b"], some("new"));
    // The app's own write is not something else's change.
    f.sync(&["a", "b"], Cause::Changed, None, T + 2);
    assert_eq!(f.steps().len(), 1);
    assert_eq!(
        f.again().texts(&f.root, id).unwrap(),
        texts,
        "it is there after a restart"
    );
}

#[test]
fn a_change_by_something_else_says_how_it_was_found() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, Some("c1"), T);
    f.put("a", Some("2"));
    f.sync(&["a"], Cause::Changed, Some("c1"), T + 1);
    f.put("a", Some("3"));
    f.sync(
        &["a"],
        Cause::Agent {
            name: "Claude Code".into(),
        },
        Some("c1"),
        T + 2,
    );
    f.put("a", Some("4"));
    f.sync(&["a"], Cause::Changed, Some("c2"), T + 3);
    f.put("a", None);
    f.sync(&[], Cause::Opened, None, T + 4);
    assert_eq!(
        f.labels(),
        [
            "Changed while Tool was closed",
            "Git moved to another commit (a pull, a commit or another branch)",
            "Changed while Claude Code was working",
            "Changed outside Tool",
        ]
    );
    assert_eq!(f.steps()[0].files[0].change, "deleted");
    let id = f.steps()[0].id;
    assert_eq!(
        f.history.texts(&f.root, id).unwrap().before["a"],
        some("4"),
        "a deleted file's text is kept"
    );
}

#[test]
fn a_change_first_met_at_a_save_is_a_step_of_its_own() {
    let f = Fixture::new();
    f.put("a", Some("one"));
    f.sync(&["a"], Cause::Opened, None, T);
    f.put("a", Some("theirs"));
    let id = f.save(&[("a", Some("mine"))], T + 1);
    assert_eq!(f.labels(), ["Edit", "Changed outside Tool"]);
    assert_eq!(
        f.history.texts(&f.root, id).unwrap().before["a"],
        some("theirs")
    );
}

/// Whatever point a save stops at, the old text or the new can be had, and
/// the step says what became of the files.
#[test]
fn a_save_that_stops_part_way_is_settled_from_the_files() {
    for landed in 0..=2 {
        let f = Fixture::new();
        f.put("a", Some("a1"));
        f.put("b", Some("b1"));
        f.sync(&["a", "b"], Cause::Opened, None, T);
        let changes = [("a", Some("a2")), ("b", Some("b2"))];
        let id = f.begin(&changes, T + 1).unwrap();
        for (path, text) in &changes[..landed] {
            f.put(path, *text);
        }
        // The app stops here, and starts again.
        let texts = f.again().texts(&f.root, id).unwrap();
        assert_eq!(texts.before["a"], some("a1"));
        assert_eq!(texts.before["b"], some("b1"));
        f.sync(&["a", "b"], Cause::Opened, None, T + 2);
        let files: Vec<usize> = f.steps().iter().map(|s| s.files.len()).collect();
        assert_eq!(
            files,
            if landed == 0 { vec![] } else { vec![landed] },
            "{landed} landed"
        );
    }
}

#[test]
fn a_log_cut_short_keeps_every_whole_step() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    f.save(&[("a", Some("2"))], T + 1);
    let log = f.history.project_dir(&f.root).join("log.jsonl");
    let mut file = OpenOptions::new().append(true).open(&log).unwrap();
    file.write_all(b"{\"id\":9,\"at\"").unwrap();
    f.save(&[("a", Some("3"))], T + 2);
    assert_eq!(f.labels(), ["Edit", "Edit"]);
}

#[test]
fn a_known_file_lost_is_taken_in_again() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    f.save(&[("a", Some("2"))], T + 1);
    fs::write(f.history.project_dir(&f.root).join("known.json"), "{").unwrap();
    f.sync(&["a"], Cause::Opened, None, T + 2);
    assert_eq!(f.labels(), ["Edit"]);
    f.save(&[("a", Some("3"))], T + 3);
    assert_eq!(
        f.steps().iter().map(|s| s.id).collect::<Vec<_>>(),
        [2, 1],
        "no id is used twice"
    );
}

fn blobs(f: &Fixture) -> usize {
    let blobs = f.history.project_dir(&f.root).join("blobs");
    fs::read_dir(blobs)
        .unwrap()
        .map(|d| fs::read_dir(d.unwrap().path()).unwrap().count())
        .sum()
}

#[test]
fn steps_older_than_a_month_go_with_the_texts_only_they_need() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    f.save(&[("a", Some("2"))], T);
    let later = f.save(&[("a", Some("3"))], T + 20 * DAY);
    f.sync(&["a"], Cause::Opened, None, T + 31 * DAY);
    assert_eq!(f.steps().iter().map(|s| s.id).collect::<Vec<_>>(), [later]);
    assert_eq!(blobs(&f), 2, "1 is needed by nothing now");
    assert_eq!(
        f.history.texts(&f.root, later).unwrap().before["a"],
        some("2")
    );
    f.sync(&["a"], Cause::Opened, None, T + 90 * DAY);
    assert_eq!(f.steps(), []);
    assert_eq!(blobs(&f), 1, "the text the file has stays");
    let next = f.save(&[("a", Some("4"))], T + 90 * DAY);
    assert!(next > later, "an id is not used again");
}

#[test]
fn past_the_most_kept_the_oldest_steps_go() {
    let f = Fixture::new();
    f.put("a", Some("0"));
    f.sync(&["a"], Cause::Opened, None, T);
    for i in 1..=5 {
        f.save(&[("a", Some(&format!("{i}").repeat(100)))], T + i);
    }
    f.history
        .sync_within(
            &f.root,
            &["a".into()],
            &Cause::Changed,
            None,
            &|p| f.read(p),
            T + 9,
            250,
        )
        .unwrap();
    // The newest step's text is the file's own, which does not count.
    assert_eq!(
        f.steps().iter().map(|s| s.id).collect::<Vec<_>>(),
        [5, 4],
        "4 and 3's texts are 200 bytes"
    );
}

#[test]
fn a_very_large_file_is_left_out() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    let large = "x".repeat(MAX_TEXT + 1);
    assert_eq!(f.begin(&[("a", Some(&large))], T + 1), None);
}

#[test]
fn a_write_that_changes_nothing_is_no_step() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    assert_eq!(f.begin(&[("a", Some("1"))], T + 1), None);
}

#[test]
fn a_text_that_was_altered_is_refused() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    let id = f.save(&[("a", Some("2"))], T + 1);
    let name = hash("1");
    let blob = f
        .history
        .project_dir(&f.root)
        .join("blobs")
        .join(&name[..2])
        .join(&name[2..]);
    fs::write(blob, "other").unwrap();
    assert!(f.history.texts(&f.root, id).is_err());
    assert!(f.history.texts(&f.root, 99).is_err());
}

/// The text before a save is what a lost save is put back from, so what an
/// earlier, unsynced write may have left of it is not relied on.
#[test]
fn a_save_stores_the_text_before_it_again_though_it_was_seen_already() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    let name = hash("1");
    let blobs = f.history.project_dir(&f.root).join("blobs");
    fs::write(blobs.join(&name[..2]).join(&name[2..]), "").unwrap();
    let id = f.save(&[("a", Some("2"))], T + 1);
    assert_eq!(f.history.texts(&f.root, id).unwrap().before["a"], some("1"));
}

#[test]
fn projects_are_apart_and_clear_forgets_them_all() {
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    f.save(&[("a", Some("2"))], T + 1);
    assert_eq!(f.history.steps(&f.top, 10).unwrap(), []);
    f.history.clear().unwrap();
    assert_eq!(f.steps(), []);
    assert_eq!(f.read("a").unwrap(), some("2"));
    f.history.clear().unwrap();
}

#[test]
fn a_store_that_cannot_be_written_says_so() {
    let f = Fixture::new();
    f.put("data", Some("a file where the folder would be"));
    let history = History::new("Tool", f.root.join("data/history"));
    assert!(history
        .begin(
            &f.root,
            "Edit",
            &BTreeMap::from([("a".into(), some("1"))]),
            &|_| Ok(None),
            T
        )
        .is_err());
    assert!(History::new("Tool", PathBuf::new())
        .steps(&f.root, 1)
        .is_err());
    assert!(History::new("Tool", PathBuf::new()).clear().is_ok());
}

#[cfg(unix)]
#[test]
fn only_the_users_account_can_read_it() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.put("a", Some("1"));
    f.sync(&["a"], Cause::Opened, None, T);
    f.save(&[("a", Some("2"))], T + 1);
    let mut left = vec![f.top.join("data/history")];
    let mut seen = 0;
    while let Some(path) = left.pop() {
        let meta = fs::metadata(&path).unwrap();
        assert_eq!(
            meta.permissions().mode() & 0o077,
            0,
            "{} is open to others",
            path.display()
        );
        seen += 1;
        if meta.is_dir() {
            left.extend(fs::read_dir(path).unwrap().map(|e| e.unwrap().path()));
        }
    }
    assert!(seen > 6);
}

#[test]
fn only_a_file_the_app_created_and_nothing_changed_may_be_deleted() {
    let f = Fixture::new();
    let created = Created::default();
    f.put("old", Some("1"));
    let (old, new) = (f.root.join("old"), f.root.join("new"));
    created.wrote(&old, true, Some("2"));
    f.put("old", Some("2"));
    assert!(!created.may_delete(&old));
    created.wrote(&new, false, Some("a"));
    f.put("new", Some("a"));
    assert!(created.may_delete(&new));
    created.wrote(&new, true, Some("b"));
    assert!(!created.may_delete(&new), "it holds a still");
    f.put("new", Some("b"));
    assert!(created.may_delete(&new));
    created.wrote(&new, true, None);
    assert!(!created.may_delete(&new));
    f.put("new", None);
    assert!(created.may_delete(&new), "deleting it again does nothing");
}

/// A file's name is on the disk only once its folder is synced as well.
#[cfg(unix)]
#[test]
fn the_folders_of_a_save_are_synced_before_it() {
    let f = Fixture::new();
    f.put("a.md", Some("one"));
    SYNCED.take();
    f.begin(&[("a.md", Some("two"))], 1).unwrap();
    let synced = SYNCED.take();
    let kept = f.history.project_dir(&f.root);
    let one = hash("one");
    for dir in [
        f.top.clone(),
        f.top.join("data"),
        f.top.join("data/history"),
        kept.join("blobs").join(&one[..2]),
        kept.join("blobs"),
        kept.clone(),
    ] {
        assert!(synced.contains(&dir), "{} in {synced:?}", dir.display());
    }
    assert_eq!(synced.last(), Some(&kept), "after the log is made");
}
