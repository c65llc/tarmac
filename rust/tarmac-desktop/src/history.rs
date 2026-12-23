// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! History: every version of a project's files the app has seen, kept on
//! the user's computer for a month, so that a change by the user, another
//! program or an agent can be looked at and put back.
//!
//! It is kept in the app's data folder, readable by the user's account
//! alone, one folder for each project:
//!
//! - `project.json`: the project's path.
//! - `blobs/<aa>/<rest>`: each text once, named by its SHA-256.
//! - `log.jsonl`: the steps, oldest first, one JSON object a line, only
//!   ever added to (but when old steps are pruned, when it is written anew).
//! - `known.json`: each file's text as last seen, by its hash, and git's
//!   HEAD then. With the steps logged since, it is what the next look at the
//!   files is compared with.
//!
//! A write of the app's own is recorded around the write ([`History::begin`],
//! [`History::finish`]): the text before it is stored and synced first, so
//! that whatever then goes wrong, the old text or the new one can be found.
//! A step that was never finished (the app or the computer stopped) is
//! settled from the files the next time the project is looked at.
//!
//! Everything else is found by looking ([`History::sync`]): a file whose
//! text is not the one last seen was changed by something else.
//!
//! History is an extra: no failure here may stop a save. The callers log
//! what fails and go on.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How long a step is kept, in milliseconds: 30 days.
pub const KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// The most the texts only steps need may take, in bytes; past it the
/// oldest steps go.
pub const KEEP_BYTES: u64 = 200 * 1024 * 1024;
/// The largest text kept; a larger file is left out of History.
pub const MAX_TEXT: usize = 8 * 1024 * 1024;
/// The longest label kept, in characters.
const LABEL_MAX: usize = 120;

/// How a step came about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The app wrote it.
    App,
    /// Another program did, while the project was open.
    Outside,
    /// An agent running on this computer did, or something else while it ran.
    Agent,
    /// It was found when the project was opened.
    Closed,
    /// Git's HEAD had moved: a branch switched, or a pull.
    Git,
}

/// One file of a step: its text's hash before and after, none where there
/// was no file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Change {
    path: String,
    before: Option<String>,
    after: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Step {
    id: u64,
    at: u64,
    kind: Kind,
    label: String,
    files: Vec<Change>,
    /// Whether what it says of the files was seen on disk.
    done: bool,
}

/// One line of the log: a step, or what became of the step `id`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Line {
    Step(Step),
    Done { finished: u64, files: Vec<Change> },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Known {
    /// The last step these texts take in.
    through: u64,
    head: Option<String>,
    files: BTreeMap<String, String>,
}

/// One file of a step, as the page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileView {
    pub path: String,
    /// "created", "changed" or "deleted".
    pub change: &'static str,
}

/// A step, as the page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepView {
    pub id: u64,
    pub at: u64,
    pub kind: Kind,
    pub label: String,
    pub files: Vec<FileView>,
}

/// A step's texts, null where there was no file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Texts {
    pub before: BTreeMap<String, Option<String>>,
    pub after: BTreeMap<String, Option<String>>,
}

/// Why the files are being looked at, which says how a change is told.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "why", rename_all = "lowercase")]
pub enum Cause {
    Opened,
    Changed,
    /// An agent by this name is at work, or was until just now.
    Agent {
        name: String,
    },
}

/// Reads a file of the project by its slash path: None when there is none.
pub type Reader<'a> = &'a dyn Fn(&str) -> io::Result<Option<String>>;

/// The app's History, for all its projects.
#[derive(Debug)]
pub struct History {
    dir: PathBuf,
    /// The app's name, as steps say it ("Changed outside Starboard").
    app: &'static str,
    lock: Mutex<()>,
}

/// now is the time in milliseconds since 1970.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn hash(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn bad(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

#[cfg(test)]
thread_local! {
    /// The folders [`sync_dir`] was asked for: no test can stop the computer.
    static SYNCED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// sync_dir puts the names in dir on the disk: a file synced or renamed may
/// be gone after a power cut without it. Some disks can't, and a text that
/// is kept there is still better than none. Windows has no such call.
fn sync_dir(dir: &Path) {
    #[cfg(test)]
    SYNCED.with_borrow_mut(|s| s.push(dir.to_path_buf()));
    #[cfg(unix)]
    let _ = File::open(dir).and_then(|d| d.sync_all());
    #[cfg(not(unix))]
    let _ = dir;
}

/// private_dir makes dir and what is above it, for the user's account alone.
fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    let made: Vec<&Path> = dir.ancestors().take_while(|d| !d.exists()).collect();
    builder.create(dir)?;
    for parent in made.iter().rev().filter_map(|d| d.parent()) {
        sync_dir(parent);
    }
    Ok(())
}

/// private has options make only files the user's account alone may read.
fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// replace writes bytes to path whole: beside it first, then over it.
fn replace(path: &Path, bytes: &[u8], sync: bool) -> io::Result<()> {
    let beside = path.with_extension(format!("tmp{}", std::process::id()));
    let written = (|| {
        let mut file = private(&mut OpenOptions::new())
            .write(true)
            .create(true)
            .truncate(true)
            .open(&beside)?;
        file.write_all(bytes)?;
        if sync {
            file.sync_data()?;
        }
        drop(file);
        fs::rename(&beside, path)?;
        if let Some(dir) = path.parent().filter(|_| sync) {
            sync_dir(dir);
        }
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&beside);
    }
    written
}

/// view says what a step did to a file.
fn view(change: &Change) -> FileView {
    FileView {
        path: change.path.clone(),
        change: match (&change.before, &change.after) {
            (None, _) => "created",
            (_, None) => "deleted",
            _ => "changed",
        },
    }
}

/// One project's folder, held by this process while it is in use.
struct Store {
    dir: PathBuf,
    steps: Vec<Step>,
    known: Known,
    /// Whether the project was ever looked at.
    is_new: bool,
    _held: File,
}

impl Store {
    fn blob(&self, hash: &str) -> PathBuf {
        self.dir.join("blobs").join(&hash[..2]).join(&hash[2..])
    }

    /// keep stores text and gives its hash. With sync, the text is on the
    /// disk once it returns: one stored before may not be, so it is written again.
    fn keep(&self, text: &str, sync: bool) -> io::Result<String> {
        let hash = hash(text);
        let path = self.blob(&hash);
        if sync || !path.exists() {
            if let Some(parent) = path.parent() {
                private_dir(parent)?;
            }
            replace(&path, text.as_bytes(), sync)?;
        }
        if sync {
            // Another window may have made these and not synced them yet.
            sync_dir(&self.dir.join("blobs"));
            sync_dir(&self.dir);
        }
        Ok(hash)
    }

    fn text(&self, hash: &str) -> io::Result<String> {
        if !is_hash(hash) {
            return Err(bad("a version has a name that is not a hash"));
        }
        let text = fs::read_to_string(self.blob(hash))?;
        if self::hash(&text) != hash {
            return Err(bad("a version is not the text it was kept as"));
        }
        Ok(text)
    }

    fn append(&self, line: &Line) -> io::Result<()> {
        let mut log = private(&mut OpenOptions::new())
            .read(true)
            .append(true)
            .create(true)
            .open(self.dir.join("log.jsonl"))?;
        let mut bytes = serde_json::to_vec(line)?;
        bytes.push(b'\n');
        // A line cut short, by a computer that stopped, is closed off first.
        let is_new = log.seek(SeekFrom::End(0))? == 0;
        if !is_new {
            log.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            log.read_exact(&mut last)?;
            if last != *b"\n" {
                bytes.insert(0, b'\n');
            }
        }
        log.write_all(&bytes)?;
        log.sync_data()?;
        if is_new {
            sync_dir(&self.dir);
        }
        Ok(())
    }

    fn next_id(&self) -> u64 {
        self.steps
            .last()
            .map_or(0, |s| s.id)
            .max(self.known.through)
            + 1
    }

    /// add logs a step and takes it in.
    fn add(
        &mut self,
        at: u64,
        kind: Kind,
        label: &str,
        files: Vec<Change>,
        done: bool,
    ) -> io::Result<u64> {
        let label: String = label
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(LABEL_MAX)
            .collect();
        let step = Step {
            id: self.next_id(),
            at,
            kind,
            label,
            files,
            done,
        };
        self.append(&Line::Step(step.clone()))?;
        let id = step.id;
        if done {
            self.see(&step.files);
        }
        self.steps.push(step);
        Ok(id)
    }

    fn see(&mut self, files: &[Change]) {
        for c in files {
            match &c.after {
                Some(hash) => self.known.files.insert(c.path.clone(), hash.clone()),
                None => self.known.files.remove(&c.path),
            };
        }
    }

    /// settle says what became of the step id, by what is on disk now.
    fn settle(&mut self, id: u64, read: Reader) -> io::Result<()> {
        let Some(at) = self.steps.iter().position(|s| s.id == id && !s.done) else {
            return Ok(());
        };
        let mut files = Vec::new();
        for c in self.steps[at].files.clone() {
            let after = match read(&c.path) {
                Ok(Some(text)) if text.len() <= MAX_TEXT => Some(self.keep(&text, false)?),
                Ok(Some(_)) => continue,
                Ok(None) => None,
                // It can't be read, so what the write gave it is the best account there is.
                Err(_) => c.after.clone(),
            };
            if after != c.before {
                files.push(Change { after, ..c });
            }
        }
        self.append(&Line::Done {
            finished: id,
            files: files.clone(),
        })?;
        self.see(&files);
        self.steps[at].files = files;
        self.steps[at].done = true;
        Ok(())
    }

    fn save_known(&mut self) -> io::Result<()> {
        self.known.through = self.next_id() - 1;
        replace(
            &self.dir.join("known.json"),
            &serde_json::to_vec(&self.known)?,
            true,
        )
    }

    /// prune drops the steps past their time, then the oldest until the
    /// texts only steps need fit in most, and the texts nothing needs.
    fn prune(&mut self, now: u64, most: u64) -> io::Result<()> {
        let current: BTreeSet<&String> = self.known.files.values().collect();
        let mut sizes: HashMap<String, u64> = HashMap::new();
        for first in fs::read_dir(self.dir.join("blobs")).into_iter().flatten() {
            let first = first?;
            for rest in fs::read_dir(first.path()).into_iter().flatten() {
                let rest = rest?;
                let name = format!(
                    "{}{}",
                    first.file_name().to_string_lossy(),
                    rest.file_name().to_string_lossy()
                );
                if is_hash(&name) {
                    sizes.insert(name, rest.metadata()?.len());
                } else {
                    // Left beside a text by a write that never ended.
                    let _ = fs::remove_file(rest.path());
                }
            }
        }
        let mut kept: BTreeSet<String> = BTreeSet::new();
        let mut size = 0;
        let mut from = self.steps.len();
        while from > 0 {
            let step = &self.steps[from - 1];
            if step.at.saturating_add(KEEP_MS) < now {
                break;
            }
            let needs: BTreeSet<&String> = step
                .files
                .iter()
                .flat_map(|c| c.before.iter().chain(&c.after))
                .filter(|h| !kept.contains(*h))
                .collect();
            let more: u64 = needs
                .iter()
                .filter(|h| !current.contains(**h))
                .map(|h| sizes.get(*h).copied().unwrap_or(0))
                .sum();
            if size + more > most {
                break;
            }
            size += more;
            let needs: Vec<String> = needs.into_iter().cloned().collect();
            kept.extend(needs);
            from -= 1;
        }
        if from > 0 {
            let mut bytes = Vec::new();
            for step in &self.steps[from..] {
                serde_json::to_writer(&mut bytes, &Line::Step(step.clone()))?;
                bytes.push(b'\n');
            }
            replace(&self.dir.join("log.jsonl"), &bytes, true)?;
        }
        for hash in sizes.keys() {
            if !kept.contains(hash) && !current.contains(hash) {
                let _ = fs::remove_file(self.blob(hash));
            }
        }
        self.steps.drain(..from);
        Ok(())
    }
}

/// steps_in reads the log. A line it can't read is passed over: a log cut
/// short still gives every step before the cut, and after it.
fn steps_in(log: &str) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    for line in log.lines() {
        match serde_json::from_str::<Line>(line) {
            Ok(Line::Step(step)) => steps.push(step),
            Ok(Line::Done { finished, files }) => {
                if let Some(step) = steps.iter_mut().rev().find(|s| s.id == finished) {
                    step.files = files;
                    step.done = true;
                }
            }
            Err(_) => {}
        }
    }
    steps
}

fn read_or_empty(path: &Path) -> io::Result<String> {
    match fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

impl History {
    /// new keeps the History of app's projects under dir.
    pub fn new(app: &'static str, dir: PathBuf) -> Self {
        Self {
            dir,
            app,
            lock: Mutex::new(()),
        }
    }

    fn project_dir(&self, root: &Path) -> PathBuf {
        self.dir.join(&hash(&root.to_string_lossy())[..32])
    }

    /// folder is root's store, made when there is none.
    fn folder(&self, root: &Path) -> io::Result<PathBuf> {
        if self.dir.as_os_str().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "this computer gives the app no folder for its data",
            ));
        }
        let dir = self.project_dir(root);
        private_dir(&dir)?;
        Ok(dir)
    }

    /// saves opens the file whose lock says a save of root is under way.
    fn saves(&self, root: &Path) -> io::Result<File> {
        private(&mut OpenOptions::new())
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.folder(root)?.join("saving"))
    }

    /// saving is held from before [`History::begin`] until after
    /// [`History::finish`], so that [`History::sync`], in any window, waits
    /// for the save rather than take it for one that was cut short. The
    /// system lets go of it when the app ends, however it ends.
    pub fn saving(&self, root: &Path) -> io::Result<File> {
        let held = self.saves(root)?;
        held.lock_shared()?;
        Ok(held)
    }

    /// with opens root's store for one use at a time, this app's other
    /// windows included.
    fn with<T>(
        &self,
        root: &Path,
        use_store: impl FnOnce(&mut Store) -> io::Result<T>,
    ) -> io::Result<T> {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let dir = self.folder(root)?;
        let held = private(&mut OpenOptions::new())
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("lock"))?;
        held.lock()?;
        let about = dir.join("project.json");
        if !about.exists() {
            let project = serde_json::json!({ "path": root.to_string_lossy() });
            replace(&about, &serde_json::to_vec(&project)?, false)?;
        }
        let steps = steps_in(&read_or_empty(&dir.join("log.jsonl"))?);
        let known: Option<Known> =
            serde_json::from_str(&read_or_empty(&dir.join("known.json"))?).ok();
        let mut store = Store {
            is_new: known.is_none(),
            known: known.unwrap_or_default(),
            dir,
            steps: Vec::new(),
            _held: held,
        };
        for step in &steps {
            if step.done && step.id > store.known.through {
                store.see(&step.files);
            }
        }
        store.steps = steps;
        use_store(&mut store)
    }

    /// begin records that the app is about to write changes to root's
    /// files, and gives the step to finish. Each file's text is stored as it
    /// is now; one that is not as it was last seen was changed by something
    /// else, which becomes a step of its own first.
    pub fn begin(
        &self,
        root: &Path,
        label: &str,
        changes: &BTreeMap<String, Option<String>>,
        read: Reader,
        now: u64,
    ) -> io::Result<Option<u64>> {
        self.with(root, |store| {
            let mut files = Vec::new();
            let mut outside = Vec::new();
            for (path, text) in changes {
                let Ok(there) = read(path) else { continue };
                if [&there, text]
                    .iter()
                    .any(|t| t.as_ref().is_some_and(|t| t.len() > MAX_TEXT))
                {
                    continue;
                }
                let before = there.as_ref().map(|t| store.keep(t, true)).transpose()?;
                let after = text.as_ref().map(|t| store.keep(t, false)).transpose()?;
                let seen = store.known.files.get(path).cloned();
                if !store.is_new && seen != before {
                    outside.push(Change {
                        path: path.clone(),
                        before: seen,
                        after: before.clone(),
                    });
                }
                if before != after {
                    files.push(Change {
                        path: path.clone(),
                        before,
                        after,
                    });
                }
            }
            if !outside.is_empty() {
                let label = format!("Changed outside {}", self.app);
                store.add(now, Kind::Outside, &label, outside, true)?;
            }
            if files.is_empty() {
                return Ok(None);
            }
            store.add(now, Kind::App, label, files, false).map(Some)
        })
    }

    /// finish says what became of the write begin recorded, whether it
    /// landed or not.
    pub fn finish(&self, root: &Path, id: u64, read: Reader) -> io::Result<()> {
        self.with(root, |store| store.settle(id, read))
    }

    /// sync looks at paths, the files the app reads whole, and at those it
    /// has seen before, and records what something else changed. The first
    /// look at a project records nothing: it only takes the texts in. head
    /// is git's HEAD, or None where it can't be told.
    pub fn sync(
        &self,
        root: &Path,
        paths: &[String],
        cause: &Cause,
        head: Option<String>,
        read: Reader,
        now: u64,
    ) -> io::Result<()> {
        self.sync_within(root, paths, cause, head, read, now, KEEP_BYTES)
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_within(
        &self,
        root: &Path,
        paths: &[String],
        cause: &Cause,
        head: Option<String>,
        read: Reader,
        now: u64,
        most: u64,
    ) -> io::Result<()> {
        // With no save under way, a step still open is one that was cut short.
        let no_saves = self.saves(root)?;
        no_saves.lock()?;
        self.with(root, |store| {
            let open: Vec<u64> = store
                .steps
                .iter()
                .filter(|s| !s.done)
                .map(|s| s.id)
                .collect();
            for id in open {
                store.settle(id, read)?;
            }
            let all: BTreeSet<String> = paths
                .iter()
                .cloned()
                .chain(store.known.files.keys().cloned())
                .collect();
            let mut files = Vec::new();
            for path in all {
                let Ok(text) = read(&path) else { continue };
                if text.as_ref().is_some_and(|t| t.len() > MAX_TEXT) {
                    continue;
                }
                let after = text.as_ref().map(|t| store.keep(t, false)).transpose()?;
                let before = store.known.files.get(&path).cloned();
                if before != after {
                    files.push(Change {
                        path,
                        before,
                        after,
                    });
                }
            }
            if store.is_new {
                store.see(&files);
                store.is_new = false;
            } else if !files.is_empty() {
                let moved =
                    store.known.head.is_some() && head.is_some() && store.known.head != head;
                let (kind, label) = match cause {
                    _ if moved => (
                        Kind::Git,
                        "Git moved to another commit (a pull, a commit or another branch)"
                            .to_string(),
                    ),
                    Cause::Opened => (
                        Kind::Closed,
                        format!("Changed while {} was closed", self.app),
                    ),
                    Cause::Changed => (Kind::Outside, format!("Changed outside {}", self.app)),
                    Cause::Agent { name } => {
                        (Kind::Agent, format!("Changed while {name} was working"))
                    }
                };
                store.add(now, kind, &label, files, true)?;
            }
            if head.is_some() {
                store.known.head = head;
            }
            store.save_known()?;
            store.prune(now, most)
        })
    }

    /// steps is root's steps, the newest first, at most limit of them.
    pub fn steps(&self, root: &Path, limit: usize) -> io::Result<Vec<StepView>> {
        self.with(root, |store| {
            Ok(store
                .steps
                .iter()
                .rev()
                .filter(|s| !s.files.is_empty())
                .take(limit)
                .map(|s| StepView {
                    id: s.id,
                    at: s.at,
                    kind: s.kind,
                    label: s.label.clone(),
                    files: s.files.iter().map(view).collect(),
                })
                .collect())
        })
    }

    /// texts is each file's text before and after the step id.
    pub fn texts(&self, root: &Path, id: u64) -> io::Result<Texts> {
        self.with(root, |store| {
            let step = store.steps.iter().find(|s| s.id == id).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "that step is no longer kept")
            })?;
            let mut texts = Texts {
                before: BTreeMap::new(),
                after: BTreeMap::new(),
            };
            for c in &step.files {
                let text = |h: &Option<String>| h.as_ref().map(|h| store.text(h)).transpose();
                texts.before.insert(c.path.clone(), text(&c.before)?);
                texts.after.insert(c.path.clone(), text(&c.after)?);
            }
            Ok(texts)
        })
    }

    /// clear forgets every project's History. The projects' own files are
    /// not touched.
    pub fn clear(&self) -> io::Result<()> {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.dir.as_os_str().is_empty() {
            return Ok(());
        }
        match fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// The files the app created since it started, with the text it last gave
/// each. An app deletes only files it generates; undoing the edit that made
/// a file deletes that one too, and only while it holds exactly this text.
#[derive(Debug, Default)]
pub struct Created(Mutex<HashMap<PathBuf, String>>);

impl Created {
    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// wrote notes that the app gave path text (None: deleted it), where
    /// there was a file (existed) or not.
    pub fn wrote(&self, path: &Path, existed: bool, text: Option<&str>) {
        let mut held = self.held();
        match text {
            None => {
                held.remove(path);
            }
            Some(text) => {
                if !existed || held.contains_key(path) {
                    held.insert(path.to_path_buf(), hash(text));
                }
            }
        }
    }

    /// may_delete reports whether the app created path, and it still holds
    /// what the app wrote; or nothing is there, as when a save that deleted
    /// it is made again because the rest of it failed.
    pub fn may_delete(&self, path: &Path) -> bool {
        if fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return true;
        }
        let Some(wrote) = self.held().get(path).cloned() else {
            return false;
        };
        let is_file = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
        is_file && fs::read_to_string(path).is_ok_and(|text| hash(&text) == wrote)
    }
}

#[cfg(test)]
#[path = "history_test.rs"]
mod tests;
