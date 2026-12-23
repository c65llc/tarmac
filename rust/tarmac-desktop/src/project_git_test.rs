// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tarmac-git-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(fs::canonicalize(dir).unwrap())
    }

    /// repository is a folder git was set up in.
    fn repository() -> Self {
        let f = Self::new();
        f.git(&["init", "-q", "-b", "main"]);
        f
    }

    fn put(&self, path: &str, text: &str) {
        let at = self.0.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=Ada",
                "-c",
                "user.email=ada@example.com",
                "-c",
                "commit.gpgsign=false",
                "-C",
            ])
            .arg(plain(&self.0))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn held(&self, project: &str, paths: &[&str]) -> Vec<Held> {
        let root = self.0.join(project);
        let files = paths
            .iter()
            .map(|p| (p.to_string(), fs::read(root.join(p)).ok()))
            .collect();
        let look = look(&root, &files);
        paths.iter().map(|p| look.files[*p]).collect()
    }
}

#[test]
fn a_file_is_saved_once_git_has_the_text_it_has_now() {
    let f = Folder::repository();
    f.put("docs/a.md", "one\n");
    f.put("docs/b.md", "one\n");
    assert_eq!(f.held("", &["docs/a.md"]), [Held::Untracked], "no index");
    f.git(&["add", "docs/a.md"]);
    assert_eq!(
        f.held("", &["docs/a.md", "docs/b.md", "docs/none.md"]),
        [Held::Saved, Held::Untracked, Held::Untracked]
    );
    f.put("docs/a.md", "two\n");
    assert_eq!(f.held("", &["docs/a.md"]), [Held::Changed]);
    fs::remove_file(f.0.join("docs/a.md")).unwrap();
    assert_eq!(f.held("", &["docs/a.md"]), [Held::Changed]);
}

#[test]
fn a_project_in_a_folder_of_the_repository_is_found_from_above() {
    let f = Folder::repository();
    f.put("apps/web/docs/a.md", "one\n");
    f.git(&["add", "."]);
    assert_eq!(f.held("apps/web", &["docs/a.md"]), [Held::Saved]);
    assert_eq!(
        find(&f.0.join("apps/web")).unwrap().prefix,
        "apps/web/".to_string()
    );
}

#[test]
fn every_index_version_is_read() {
    for version in ["2", "3", "4"] {
        let f = Folder::repository();
        for path in ["a", "dir/abcdefgh", "dir/abcdefghi", "dir/b", "e/f/g"] {
            f.put(path, path);
        }
        f.git(&["add", "."]);
        // An entry with the extended flags, which version 3 and up have.
        if version != "2" {
            f.put("later", "x");
            f.git(&["add", "-N", "later"]);
        }
        f.git(&["update-index", "--index-version", version]);
        f.put("dir/b", "other");
        assert_eq!(
            f.held(
                "",
                &["a", "dir/abcdefgh", "dir/abcdefghi", "dir/b", "e/f/g"]
            ),
            [
                Held::Saved,
                Held::Saved,
                Held::Saved,
                Held::Changed,
                Held::Saved
            ],
            "version {version}"
        );
    }
}

#[test]
fn an_index_it_cannot_read_says_nothing_of_a_file() {
    let f = Folder::repository();
    f.put("a", "one");
    f.git(&["add", "."]);
    f.git(&["update-index", "--split-index"]);
    assert_eq!(f.held("", &["a"]), [Held::Unknown]);
    f.put(".git/index", "nonsense");
    assert_eq!(f.held("", &["a"]), [Held::Unknown]);
    // However it is cut, it never panics.
    let g = Folder::repository();
    g.put("dir/a", "one");
    g.git(&["add", "."]);
    let whole = fs::read(g.0.join(".git/index")).unwrap();
    let wanted = HashMap::from([("dir/a".to_string(), "dir/a")]);
    for cut in 0..whole.len() {
        let _ = entries(&whole[..cut], &wanted);
    }
}

#[test]
fn line_ends_git_changed_are_the_same_text() {
    let f = Folder::repository();
    f.put("a", "one\r\ntwo\r\n");
    f.git(&["-c", "core.autocrlf=true", "add", "a"]);
    assert_eq!(f.held("", &["a"]), [Held::Saved]);
}

#[test]
fn an_unresolved_merge_is_not_saved() {
    let f = Folder::repository();
    f.put("a", "base\n");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "base"]);
    f.git(&["checkout", "-qb", "other"]);
    f.put("a", "theirs\n");
    f.git(&["commit", "-qam", "theirs"]);
    f.git(&["checkout", "-q", "main"]);
    f.put("a", "ours\n");
    f.git(&["commit", "-qam", "ours"]);
    let merge = Command::new("git")
        .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
        .arg("-C")
        .arg(plain(&f.0))
        .args(["merge", "other"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    assert_eq!(f.held("", &["a"]), [Held::Changed]);
}

#[test]
fn head_is_read_loose_packed_detached_and_unborn() {
    let f = Folder::repository();
    let head = || find(&f.0).unwrap().head();
    assert_eq!(head(), None);
    f.put("a", "one");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "one"]);
    let commit = f.git(&["rev-parse", "HEAD"]);
    assert_eq!(head().as_ref(), Some(&commit));
    f.git(&["pack-refs", "--all"]);
    assert_eq!(head().as_ref(), Some(&commit));
    f.git(&["checkout", "-q", "--detach"]);
    assert_eq!(head().as_ref(), Some(&commit));
    f.put(".git/HEAD", "ref: refs/../../outside");
    assert_eq!(head(), None);
}

#[test]
fn a_linked_worktree_is_followed_only_where_it_is_named_back() {
    let f = Folder::repository();
    f.put("repo-file", "one");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "one"]);
    let other = Folder::new();
    let tree = other.0.join("tree");
    let at = plain(&tree);
    f.git(&["worktree", "add", "-q", "-b", "side", at.to_str().unwrap()]);
    let repo = find(&tree).unwrap();
    assert_eq!(repo.head(), Some(f.git(&["rev-parse", "side"])));
    assert_eq!(other.held("tree", &["repo-file"]), [Held::Saved]);
    // A folder that copies the pointer is not that worktree.
    other.put("copy/.git", &fs::read_to_string(tree.join(".git")).unwrap());
    assert_eq!(find(&other.0.join("copy")), None);
}

#[test]
fn a_submodule_is_followed_only_where_it_is_named_back() {
    let theirs = Folder::repository();
    theirs.put("docs/a.md", "one");
    theirs.git(&["add", "."]);
    theirs.git(&["commit", "-qm", "one"]);
    let f = Folder::repository();
    f.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
        &plain(&theirs.0).to_string_lossy(),
        "libs/theirs",
    ]);
    let module = f.0.join("libs/theirs");
    assert_eq!(
        find(&module).and_then(|r| r.head()),
        Some(theirs.git(&["rev-parse", "HEAD"]))
    );
    assert_eq!(
        f.held("libs/theirs/docs", &["a.md", "b.md"]),
        [Held::Saved, Held::Untracked]
    );
    // A folder beside it that copies the pointer is not that submodule.
    f.put(
        "libs/copy/.git",
        &fs::read_to_string(module.join(".git")).unwrap(),
    );
    assert_eq!(find(&f.0.join("libs/copy")), None);
}

#[test]
fn the_worktree_is_read_from_the_core_section_alone() {
    for (config, named) in [
        ("[core]\n\tworktree = ../../a b\n", Some("../../a b")),
        ("[CORE]\nWorkTree=\"C:\\\\a \\\"b\"\n", Some("C:\\a \"b")),
        ("[core]\n\tworktree = a\n\tworktree = b\n", Some("b")),
        ("[core]\n\tbare = false\n[other]\n\tworktree = a\n", None),
        ("[core \"x\"]\n\tworktree = a\n", None),
        ("", None),
    ] {
        assert_eq!(worktree(config).as_deref(), named, "{config}");
    }
}

#[test]
fn versions_are_listed_where_only_git_can_read_the_branch() {
    let f = Folder::repository();
    f.put("a.md", "one\n");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "First"]);
    // HEAD names a branch that is another name for main.
    f.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
    f.git(&["symbolic-ref", "HEAD", "refs/heads/alias"]);
    assert_eq!(find(&f.0).unwrap().head(), None, "not read here");
    assert_eq!(versions(&f.0, "a.md").unwrap().len(), 1);
    // A HEAD git cannot read either is not a branch without commits.
    f.put(".git/HEAD", "nonsense");
    assert!(versions(&f.0, "a.md").is_err());
}

#[test]
fn a_folder_outside_git_is_said_to_be() {
    let f = Folder::new();
    f.put("a", "one");
    let files = BTreeMap::from([("a".to_string(), Some(b"one".to_vec()))]);
    let look = look(&f.0, &files);
    assert!(!look.repository);
    assert_eq!(look.files["a"], Held::Untracked);
    f.put(".git/readme", "only the name");
    assert_eq!(find(&f.0), None);
    assert!(versions(&f.0, "a").unwrap_err().contains("not in a git"));
}

#[test]
fn a_files_versions_are_its_commits() {
    let f = Folder::repository();
    let project = f.0.join("app");
    f.put("app/a.md", "one\n");
    assert_eq!(versions(&project, "a.md"), Ok(vec![]), "no commit yet");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "First"]);
    f.put("app/other", "x");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "Not this file"]);
    f.put("app/a.md", "two\n");
    f.git(&["commit", "-qam", "Second: with | and é"]);
    fs::remove_file(project.join("a.md")).unwrap();
    f.git(&["commit", "-qam", "Gone"]);
    let list = versions(&project, "a.md").unwrap();
    let subjects: Vec<&str> = list.iter().map(|v| v.subject.as_str()).collect();
    assert_eq!(subjects, ["Gone", "Second: with | and é", "First"]);
    assert_eq!(list[0].author, "Ada");
    assert!(list[0].at > 1_600_000_000_000);
    let text = |i: usize| version_text(&project, "a.md", &list[i].commit).unwrap();
    assert_eq!(text(0), None);
    assert_eq!(text(1), Some("two\n".to_string()));
    assert_eq!(text(2), Some("one\n".to_string()));
    for bad in ["--output=x", "HEAD", &"0".repeat(40)] {
        assert!(version_text(&project, "a.md", bad).is_err(), "{bad}");
    }
}

/// A clone can leave out texts until they are wanted, and this app doesn't fetch.
#[test]
fn a_version_git_does_not_have_here_is_not_a_deletion() {
    let f = Folder::repository();
    let project = f.0.join("app");
    f.put("app/a[1].md", "one\n");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "First"]);
    let commit = versions(&project, "a[1].md").unwrap()[0].commit.clone();
    assert_eq!(version_text(&project, "a1.md", &commit), Ok(None));
    // The name git gives "one\n".
    let blob =
        f.0.join(".git/objects/56/26abf0f72e58d7a153368ba57db4c673c0e171");
    fs::rename(&blob, f.0.join("away")).unwrap();
    let why = version_text(&project, "a[1].md", &commit).unwrap_err();
    assert!(why.contains("git show \""), "{why}");
}

/// A repository's own configuration can name programs for git to run.
#[cfg(unix)]
#[test]
fn a_repositorys_own_programs_are_not_run() {
    let f = Folder::repository();
    f.put("a.md", "one\n");
    f.put(".gitattributes", "*.md diff=mine filter=mine\n");
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "First"]);
    let ran = f.0.join("ran");
    let script = format!("touch {}; cat", ran.display());
    for key in [
        "core.fsmonitor",
        "core.pager",
        "pager.log",
        "diff.external",
        "diff.mine.textconv",
        "diff.mine.command",
        "filter.mine.smudge",
        "gpg.program",
        "core.sshCommand",
    ] {
        f.git(&["config", key, &script]);
    }
    f.git(&["config", "log.showSignature", "true"]);
    let list = versions(&f.0, "a.md").unwrap();
    assert_eq!(
        version_text(&f.0, "a.md", &list[0].commit),
        Ok(Some("one\n".to_string()))
    );
    assert!(!ran.exists());
}

#[test]
fn the_environment_cannot_point_git_elsewhere() {
    let from = [
        ("GIT_DIR", "/x"),
        ("GIT_CONFIG_KEY_0", "a"),
        ("PATH", "/bin"),
    ]
    .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let got = environment(from.into_iter());
    assert!(!got
        .iter()
        .any(|(k, _)| k == "GIT_DIR" || k == "GIT_CONFIG_KEY_0"));
    assert!(got.contains(&("PATH".into(), "/bin".into())));
    assert!(got.contains(&("GIT_ALLOW_PROTOCOL".into(), "none".into())));
}
