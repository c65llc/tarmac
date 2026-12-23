// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! What git has of a project's files, read and never written.
//!
//! [`look`] runs nothing: it finds the repository the project is in (at the
//! project's folder or one above it), reads HEAD, and tells from git's index
//! whether git has each file as it is now. The index lists every tracked
//! file with the hash of the text git holds for it, committed or staged, so
//! when that is the hash of the file, git can give it back.
//!
//! [`versions`] and [`version_text`] run git, only when the user asks for a
//! file's versions, with the rules of Airframe's internal/gitfs: read-only
//! commands with an argument list, no pager, no prompt, no fsmonitor, no
//! hooks, no lazy fetch or any transport, no replace objects, no signature
//! check, and none of the environment that would point git elsewhere.
//!
//! The caller asks its Git access setting first; nothing here does.
//! The index's format: <https://git-scm.com/docs/index-format>

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use sha1::{Digest, Sha1};

/// The largest index read: about half a million files.
const MAX_INDEX: u64 = 64 * 1024 * 1024;
/// The largest of git's small files read (HEAD, a ref, a worktree's pointer).
const MAX_POINTER: u64 = 4096;
/// The largest git config read for where a submodule is checked out.
const MAX_CONFIG: u64 = 1024 * 1024;
/// The largest packed-refs read.
const MAX_REFS: u64 = 16 * 1024 * 1024;
/// The most versions listed, and the largest one read.
const MAX_VERSIONS: &str = "--max-count=100";
const MAX_TEXT: u64 = 8 * 1024 * 1024;

/// What git holds for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Held {
    /// The text it has now, committed or staged.
    Saved,
    /// An earlier text.
    Changed,
    /// None.
    Untracked,
    /// It can't be told: the index can't be read, or is in a form this does not read.
    Unknown,
}

/// What [`look`] found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Look {
    /// Whether the project is in a repository.
    pub repository: bool,
    /// HEAD's commit, when it can be told.
    pub head: Option<String>,
    pub files: BTreeMap<String, Held>,
}

/// One commit that changed a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Version {
    pub commit: String,
    /// When it was committed, in milliseconds since 1970.
    pub at: u64,
    pub author: String,
    pub subject: String,
}

/// The repository a project is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The folder of HEAD and the index.
    git: PathBuf,
    /// The folder of the refs, which linked worktrees share.
    common: PathBuf,
    /// The project's slash path in the repository, with a trailing slash; "" at its top.
    prefix: String,
}

/// read_whole is the file at path when it is a plain file of at most most bytes.
fn read_whole(path: &Path, most: u64) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > most {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(most + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= most).then_some(bytes)
}

fn read_line(path: &Path) -> Option<String> {
    let text = String::from_utf8(read_whole(path, MAX_POINTER)?).ok()?;
    Some(text.trim().to_string())
}

/// worktree is the core.worktree a git config file gives, as git writes it.
fn worktree(config: &str) -> Option<String> {
    let mut is_core = false;
    let mut named = None;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            is_core = line.eq_ignore_ascii_case("[core]");
        } else if let Some((key, value)) = line.split_once('=').filter(|_| is_core) {
            if key.trim().eq_ignore_ascii_case("worktree") {
                named = Some(value.trim());
            }
        }
    }
    let named = named?;
    let Some(quoted) = named.strip_prefix('"').and_then(|n| n.strip_suffix('"')) else {
        return Some(named.to_string());
    };
    Some(quoted.replace("\\\"", "\"").replace("\\\\", "\\"))
}

/// names_back reports whether git, the folder top's `.git` file names, is
/// top's: a linked worktree's holds a file that names that `.git`, and a
/// submodule's config names top itself.
fn names_back(git: &Path, top: &Path) -> bool {
    let is_same = |a: &Path, b: &Path| match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if let Some(back) = read_line(&git.join("gitdir")) {
        return is_same(&git.join(back), &top.join(".git"));
    }
    // config.worktree has it once a submodule is given a sparse checkout.
    ["config.worktree", "config"].iter().any(|file| {
        read_whole(&git.join(file), MAX_CONFIG)
            .and_then(|bytes| worktree(&String::from_utf8_lossy(&bytes)))
            .is_some_and(|named| is_same(&git.join(named), top))
    })
}

/// git_folder is the folder top's `.git` is or names. A linked worktree's
/// and a submodule's `.git` is a file that names it; it is followed only
/// where that folder names top back (names_back), so that a file in a
/// project cannot pass another folder off as its repository.
fn git_folder(top: &Path) -> Option<PathBuf> {
    let dot = top.join(".git");
    let meta = fs::symlink_metadata(&dot).ok()?;
    if meta.is_dir() {
        // As git asks: a folder that only has the name is no repository.
        return dot.join("HEAD").is_file().then_some(dot);
    }
    let git = top.join(read_line(&dot)?.strip_prefix("gitdir: ")?);
    names_back(&git, top).then_some(git)
}

fn is_commit(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// slashed is a relative path with slashes, or None when it is not plain names.
fn slashed(path: &Path) -> Option<String> {
    let mut out = String::new();
    for part in path.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        out.push_str(name.to_str()?);
        out.push('/');
    }
    Some(out)
}

/// find is the repository root (canonical) is in: at root, or at the
/// nearest folder above it that has one.
pub fn find(root: &Path) -> Option<Repo> {
    let top = root
        .ancestors()
        .find(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())?;
    let git = git_folder(top)?;
    let common = read_line(&git.join("commondir")).map_or_else(|| git.clone(), |c| git.join(c));
    let prefix = slashed(root.strip_prefix(top).ok()?)?;
    Some(Repo {
        git,
        common,
        prefix,
    })
}

impl Repo {
    /// head is HEAD's commit; None on a branch with no commit, or where the
    /// refs are kept in a form this does not read (reftable).
    pub fn head(&self) -> Option<String> {
        let head = read_line(&self.git.join("HEAD"))?;
        let Some(name) = head.strip_prefix("ref: ") else {
            return is_commit(&head).then_some(head);
        };
        if !name.starts_with("refs/") || slashed(Path::new(name)).is_none() {
            return None;
        }
        if let Some(commit) = read_line(&self.common.join(name)).filter(|c| is_commit(c)) {
            return Some(commit);
        }
        let packed = read_whole(&self.common.join("packed-refs"), MAX_REFS)?;
        String::from_utf8_lossy(&packed).lines().find_map(|line| {
            let (commit, at) = line.split_once(' ')?;
            (at == name && is_commit(commit)).then(|| commit.to_string())
        })
    }

    /// held says what git has of each file, whose bytes are given (none for
    /// one that is not there).
    pub fn held(&self, files: &BTreeMap<String, Option<Vec<u8>>>) -> BTreeMap<String, Held> {
        let wanted: HashMap<String, &str> = files
            .keys()
            .map(|p| (format!("{}{p}", self.prefix), p.as_str()))
            .collect();
        let path = self.git.join("index");
        // A repository nothing was added to yet has no index.
        let entries = if fs::symlink_metadata(&path).is_err() {
            Some(HashMap::new())
        } else {
            read_whole(&path, MAX_INDEX).and_then(|index| entries(&index, &wanted))
        };
        files
            .iter()
            .map(|(path, bytes)| {
                let held = match &entries {
                    None => Held::Unknown,
                    Some(entries) => match entries.get(path.as_str()) {
                        None => Held::Untracked,
                        Some(entry) => {
                            let is_same = entry.is_merged
                                && bytes.as_ref().is_some_and(|b| is_blob(b, entry.hash));
                            if is_same {
                                Held::Saved
                            } else {
                                Held::Changed
                            }
                        }
                    },
                };
                (path.clone(), held)
            })
            .collect()
    }
}

/// look says what git has of root's files, as [`Repo::held`] does.
pub fn look(root: &Path, files: &BTreeMap<String, Option<Vec<u8>>>) -> Look {
    match find(root) {
        Some(repo) => Look {
            repository: true,
            head: repo.head(),
            files: repo.held(files),
        },
        None => Look {
            repository: false,
            head: None,
            files: files.keys().map(|p| (p.clone(), Held::Untracked)).collect(),
        },
    }
}

fn blob_hash(bytes: &[u8]) -> [u8; 20] {
    let mut sha = Sha1::new();
    sha.update(format!("blob {}\0", bytes.len()));
    sha.update(bytes);
    sha.finalize().into()
}

/// is_blob reports whether hash is of bytes, or of them with LF line ends:
/// with core.autocrlf the file has CRLF where git holds LF.
fn is_blob(bytes: &[u8], hash: [u8; 20]) -> bool {
    if blob_hash(bytes) == hash {
        return true;
    }
    if !bytes.windows(2).any(|w| w == b"\r\n") {
        return false;
    }
    let mut lf = Vec::with_capacity(bytes.len());
    for (i, b) in bytes.iter().enumerate() {
        if *b != b'\r' || bytes.get(i + 1) != Some(&b'\n') {
            lf.push(*b);
        }
    }
    blob_hash(&lf) == hash
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    hash: [u8; 20],
    /// Not while a merge of the file is unresolved.
    is_merged: bool,
}

/// An entry's fixed part, in a repository of SHA-1 objects: ten 32-bit fields, the hash, the flags.
const FIXED: usize = 62;

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// entries is the index's entries for the wanted paths, by what wanted
/// calls them; None for an index in a form this does not know: a newer
/// version, SHA-256 objects, a split index.
fn entries<'a>(index: &[u8], wanted: &HashMap<String, &'a str>) -> Option<HashMap<&'a str, Entry>> {
    let version = u32_at(index, 4)?;
    if index.get(..4)? != b"DIRC" || !(2..=4).contains(&version) {
        return None;
    }
    let mut found = HashMap::new();
    let mut name: Vec<u8> = Vec::new();
    let mut at = 12;
    for _ in 0..u32_at(index, 8)? {
        let mode = u32_at(index, at + 24)?;
        if ![0o100644, 0o100755, 0o120000, 0o160000, 0o040000].contains(&mode) {
            return None;
        }
        let flags = u16::from_be_bytes(index.get(at + 60..at + FIXED)?.try_into().ok()?);
        let is_extended = version >= 3 && flags & 0x4000 != 0;
        let mut from = at + FIXED + if is_extended { 2 } else { 0 };
        let mut kept = 0;
        if version == 4 {
            // A name is stored as how much to cut from the end of the one before it, then what to add.
            let mut byte = *index.get(from)?;
            from += 1;
            let mut cut = usize::from(byte & 0x7f);
            while byte & 0x80 != 0 {
                byte = *index.get(from)?;
                from += 1;
                cut = cut
                    .checked_add(1)?
                    .checked_mul(128)?
                    .checked_add(usize::from(byte & 0x7f))?;
            }
            kept = name.len().checked_sub(cut)?;
        }
        let end = from + index.get(from..)?.iter().position(|b| *b == 0)?;
        name.truncate(kept);
        name.extend_from_slice(&index[from..end]);
        if let Some(path) = std::str::from_utf8(&name).ok().and_then(|n| wanted.get(n)) {
            let hash = index.get(at + 40..at + 60)?.try_into().ok()?;
            let is_merged = (flags >> 12) & 3 == 0;
            found.insert(*path, Entry { hash, is_merged });
        }
        // Before version 4, zeros pad an entry to a multiple of eight bytes.
        at = if version == 4 {
            end + 1
        } else {
            at + ((end - at + 8) & !7)
        };
    }
    // A split index keeps most entries in another file, named by this extension.
    while at + 8 <= index.len().saturating_sub(20) {
        if &index[at..at + 4] == b"link" {
            return None;
        }
        at = at
            .checked_add(8)?
            .checked_add(u32_at(index, at + 4)? as usize)?;
    }
    Some(found)
}

/// The variables that would point git at another repository, another
/// configuration, or inject one; with every GIT_CONFIG_KEY_n and _VALUE_n.
const SCRUBBED: [&str; 13] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG",
];

/// The variables every git command runs with. GIT_ALLOW_PROTOCOL=none
/// refuses every transport, so a partial clone never fetches, even with a
/// git too old for GIT_NO_LAZY_FETCH.
const SET: [(&str, &str); 8] = [
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_PAGER", "cat"),
    ("PAGER", "cat"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_LITERAL_PATHSPECS", "1"),
    ("GIT_NO_REPLACE_OBJECTS", "1"),
    ("GIT_ALLOW_PROTOCOL", "none"),
];

fn is_scrubbed(name: &str) -> bool {
    SCRUBBED.contains(&name)
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

fn environment(from: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    from.filter(|(k, _)| !is_scrubbed(&k.to_string_lossy()))
        .chain(
            SET.iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        )
        .collect()
}

/// binary is git on PATH, or None.
fn binary() -> Option<PathBuf> {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// plain is path without Windows' verbatim prefix (`\\?\C:\x`), which not
/// every git understands.
fn plain(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// What [`run`] says of a git that failed and printed nothing.
const NOT_SAID: &str = "it did not say why";

/// run runs git in root and gives what it printed, or why it failed.
fn run(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let git = binary().ok_or("git is not installed, or is not on this app's PATH")?;
    let hooks = if cfg!(windows) {
        "core.hooksPath=NUL"
    } else {
        "core.hooksPath=/dev/null"
    };
    let out = Command::new(git)
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            hooks,
            "-C",
        ])
        .arg(plain(root))
        .args(args)
        .env_clear()
        .envs(environment(std::env::vars_os()))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git could not be run: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let line: String = said
        .lines()
        .next()
        .unwrap_or(NOT_SAID)
        .chars()
        .take(300)
        .collect();
    Err(format!("git failed: {line}"))
}

/// versions is the commits that changed root's file at path, the newest
/// first, up to a hundred. It does not follow a file through renames.
pub fn versions(root: &Path, path: &str) -> Result<Vec<Version>, String> {
    let repo = find(root).ok_or("this project is not in a git repository")?;
    if repo.head().is_none() {
        // Either there is no commit yet, or git keeps its refs in a way only
        // git reads. Asked quietly, git fails without a word for the first.
        match run(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) {
            Ok(_) => {}
            Err(e) if e.ends_with(NOT_SAID) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }
    }
    let out = run(
        root,
        &[
            "log",
            "-z",
            MAX_VERSIONS,
            "--no-show-signature",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--format=%H%x1f%ct%x1f%an%x1f%s",
            "HEAD",
            "--",
            path,
        ],
    )?;
    Ok(String::from_utf8_lossy(&out)
        .split('\0')
        .filter_map(|record| {
            let mut parts = record.trim_start_matches('\n').splitn(4, '\u{1f}');
            let commit = parts.next().filter(|c| is_commit(c))?.to_string();
            let at = parts.next()?.parse::<u64>().ok()?.saturating_mul(1000);
            Some(Version {
                commit,
                at,
                author: parts.next()?.to_string(),
                subject: parts.next()?.trim_end().to_string(),
            })
        })
        .collect())
}

/// version_text is the text root's file at path had in commit, one
/// [`versions`] listed; None when that commit deleted it.
pub fn version_text(root: &Path, path: &str, commit: &str) -> Result<Option<String>, String> {
    if !is_commit(commit) {
        return Err("that is not a commit".to_string());
    }
    let repo = find(root).ok_or("this project is not in a git repository")?;
    let object = format!("{commit}:{}{path}", repo.prefix);
    if run(root, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_err() {
        return Err("git no longer has that commit".to_string());
    }
    let Ok(size) = run(root, &["cat-file", "-s", &object]) else {
        // Not there in that commit, or there and left out of this clone.
        let whole = format!("{}{path}", repo.prefix);
        let listed = run(
            root,
            &["ls-tree", "-z", "--full-tree", commit, "--", &whole],
        )?;
        if listed.is_empty() {
            return Ok(None);
        }
        // The app never fetches; git does, for a text it is asked to show.
        return Err(format!(
            "this clone does not have that version's text; run git show \"{}:{whole}\" in a terminal to fetch it, then try again",
            &commit[..12]
        ));
    };
    let size = String::from_utf8_lossy(&size).trim().parse::<u64>();
    if size.map_or(true, |s| s > MAX_TEXT) {
        return Err("that version is too large to show".to_string());
    }
    String::from_utf8(run(root, &["cat-file", "blob", &object])?)
        .map(Some)
        .map_err(|_| "that version is not text".to_string())
}

#[cfg(test)]
#[path = "project_git_test.rs"]
mod tests;
