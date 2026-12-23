// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! The app-wide "Git access" setting: when it is off, the app runs no git
//! and reads nothing in a `.git` folder, and every program it starts (its
//! bundled CLI, a local agent) is told the same through an environment
//! variable the CLIs honour.
//!
//! The setting is the user's, for every project: a repository's own
//! configuration can make git run programs of its choosing, and some people
//! want an app that never touches their repositories at all. So it lives in
//! the app's config folder (a `settings.json` other settings can share, whose
//! other keys are kept), not in a project.
//!
//! Three things decide it, strongest first:
//!
//! - The environment variable (the app passes its name) set to a non-empty
//!   value other than `0` in the environment the app started from: denied,
//!   and the switch is locked, since the app cannot unset its own parent's
//!   environment.
//! - A settings file the app cannot read or parse, or whose `denyGit` is
//!   not true or false: denied, with the cause
//!   kept so Settings can show it. Failing open would run git for a user who
//!   turned it off.
//! - Otherwise the file's `denyGit`, false when the file or key is missing.
//!
//! Nothing here runs git or a process; callers ask [`GitAccess::check`]
//! before an action that needs git and pass every child process through
//! [`GitAccess::apply`].

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::Value;

/// The key in settings.json.
const KEY: &str = "denyGit";

/// What differs between the apps.
#[derive(Debug, Clone)]
pub struct App {
    /// The app's name, as messages show it ("Starboard").
    pub name: &'static str,
    /// The environment variable the app's CLI honours (all three use the
    /// same one, so a user can set it once in a shell for every CLI).
    pub env: &'static str,
}

/// What Settings shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    /// Whether git is denied now.
    pub denied: bool,
    /// Why the switch cannot be changed (the environment variable is set),
    /// or None when it can.
    pub locked: Option<String>,
    /// Why the settings file could not be read, when it could not.
    pub problem: Option<String>,
}

/// The setting, loaded once at start and changed only through [`GitAccess::set`].
#[derive(Debug)]
pub struct GitAccess {
    app: App,
    file: PathBuf,
    forced: bool,
    state: Mutex<State>,
}

/// is_forced reports whether an environment value denies git: set, not
/// empty and not `0`.
pub fn is_forced(value: Option<OsString>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

/// read is the settings file's keys: empty when the file is missing, or
/// the cause when it cannot be read or is not a JSON object.
fn read(file: &Path) -> Result<BTreeMap<String, Value>, String> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("could not read {}: {e}", file.display())),
    };
    serde_json::from_str(&text).map_err(|e| format!("{} is not a JSON object: {e}", file.display()))
}

impl GitAccess {
    /// load reads the setting from file (the app's `settings.json`) and the
    /// app's own environment.
    pub fn load(app: App, file: PathBuf) -> Self {
        let forced = is_forced(std::env::var_os(app.env));
        Self::from_parts(app, file, forced)
    }

    /// from_parts is load with the environment's answer given, for tests.
    pub fn from_parts(app: App, file: PathBuf, forced: bool) -> Self {
        let read = read(&file).and_then(|keys| match keys.get(KEY) {
            None => Ok(false),
            Some(Value::Bool(denied)) => Ok(*denied),
            Some(other) => Err(format!(
                "{KEY} in {} is {other}, not true or false",
                file.display()
            )),
        });
        let (denied, problem) = match read {
            Ok(denied) => (denied, None),
            Err(cause) => (true, Some(format!("Git access is off because {cause}. Fix or delete that file, then change the setting to save it again."))),
        };
        let locked = forced.then(|| {
            format!(
                "{} is set in the environment {} started from, so git stays off. Unset it and restart {} to change this setting.",
                app.env, app.name, app.name
            )
        });
        let state = State {
            denied: denied || forced,
            locked,
            problem,
        };
        Self {
            app,
            file,
            forced,
            state: Mutex::new(state),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// state is what Settings shows.
    pub fn state(&self) -> State {
        self.lock().clone()
    }

    /// denied reports whether git is denied now.
    pub fn denied(&self) -> bool {
        self.lock().denied
    }

    /// set turns git access off (denied true) or on, saving it to the
    /// settings file and keeping the file's other keys. It refuses while
    /// the environment variable locks the setting; when the file cannot be
    /// written the setting stays as it was and the cause is returned.
    pub fn set(&self, denied: bool) -> Result<State, String> {
        let mut state = self.lock();
        if let Some(why) = &state.locked {
            return Err(why.clone());
        }
        // A file that could not be read is replaced, not merged: its keys
        // are unknown, and the user has seen the problem in Settings.
        let mut keys = read(&self.file).unwrap_or_default();
        keys.insert(KEY.to_string(), Value::Bool(denied));
        let text = serde_json::to_string_pretty(&keys).map_err(|e| e.to_string())? + "\n";
        save(&self.file, &text).map_err(|cause| {
            format!(
                "{} could not save the Git access setting to {}: {cause}. Check that folder can be written, then retry.",
                self.app.name,
                self.file.display()
            )
        })?;
        state.denied = denied || self.forced;
        state.problem = None;
        Ok(state.clone())
    }

    /// check is Ok when git is allowed, or the message to show when an
    /// action (named, "Fetch base") needs git and git is denied.
    pub fn check(&self, action: &str) -> Result<(), String> {
        let state = self.lock();
        if !state.denied {
            return Ok(());
        }
        Err(match &state.locked {
            Some(_) => format!(
                "{action} needs git, and git access is off because {} is set in the environment {} started from. Unset it and restart {}, then retry.",
                self.app.env, self.app.name, self.app.name
            ),
            None => format!(
                "{action} needs git, and git access is turned off in {} Settings. Turn on Git access in Settings, then retry.",
                self.app.name
            ),
        })
    }

    /// apply tells a child process (the bundled CLI, an agent) that git is
    /// denied, by setting the environment variable, when it is. When git is
    /// allowed the variable is removed, so a stale value cannot leak in.
    pub fn apply(&self, cmd: &mut Command) {
        if self.denied() {
            cmd.env(self.app.env, "1");
        } else {
            cmd.env_remove(self.app.env);
        }
    }
}

/// save writes text to file through a temporary file in the same folder,
/// so a crash never leaves half a settings file.
fn save(file: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("json.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, file).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: App = App {
        name: "Starboard",
        env: "UIJIG_DENY_GIT",
    };

    fn dir() -> PathBuf {
        // Counted, not timed: two tests can start within one tick of the clock.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "tarmac-git-access-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn env_of(cmd: &Command, name: &str) -> Option<Option<OsString>> {
        cmd.get_envs()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.map(|v| v.to_os_string()))
    }

    #[test]
    fn missing_file_allows_git() {
        let d = dir();
        let g = GitAccess::from_parts(APP, d.join("settings.json"), false);
        assert_eq!(
            g.state(),
            State {
                denied: false,
                locked: None,
                problem: None
            }
        );
        assert!(g.check("Fetch base").is_ok());
        let mut cmd = Command::new("x");
        g.apply(&mut cmd);
        assert_eq!(env_of(&cmd, "UIJIG_DENY_GIT"), Some(None));
    }

    #[test]
    fn set_saves_and_keeps_other_keys() {
        let d = dir();
        let file = d.join("nested/settings.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, r#"{"other": 3}"#).unwrap();
        let g = GitAccess::from_parts(APP, file.clone(), false);
        assert!(!g.denied());
        let s = g.set(true).unwrap();
        assert!(s.denied);
        let saved: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved, serde_json::json!({"denyGit": true, "other": 3}));
        assert!(!file.with_extension("json.tmp").exists());

        let again = GitAccess::from_parts(APP, file.clone(), false);
        assert!(again.denied());
        let err = again.check("Fetch base").unwrap_err();
        assert!(err.starts_with("Fetch base needs git"), "{err}");
        assert!(err.contains("Turn on Git access in Settings"), "{err}");
        let mut cmd = Command::new("x");
        again.apply(&mut cmd);
        assert_eq!(env_of(&cmd, "UIJIG_DENY_GIT"), Some(Some("1".into())));

        assert!(!again.set(false).unwrap().denied);
        assert!(!GitAccess::from_parts(APP, file, false).denied());
    }

    #[test]
    fn unreadable_file_denies_and_set_replaces_it() {
        let d = dir();
        let file = d.join("settings.json");
        fs::write(&file, "not json").unwrap();
        let g = GitAccess::from_parts(APP, file.clone(), false);
        let s = g.state();
        assert!(s.denied);
        assert!(
            s.problem
                .as_deref()
                .unwrap()
                .contains("is not a JSON object"),
            "{s:?}"
        );
        let s = g.set(false).unwrap();
        assert_eq!(s.problem, None);
        assert!(!s.denied);
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(&file).unwrap()).unwrap(),
            serde_json::json!({"denyGit": false})
        );
    }

    #[test]
    fn a_deny_git_that_is_not_a_boolean_denies() {
        let d = dir();
        let file = d.join("settings.json");
        fs::write(&file, r#"{"denyGit": "false", "other": 1}"#).unwrap();
        let g = GitAccess::from_parts(APP, file.clone(), false);
        let s = g.state();
        assert!(s.denied);
        assert!(
            s.problem.as_deref().unwrap().contains("not true or false"),
            "{s:?}"
        );
        assert!(g.check("Fetch base").is_err());
        assert!(!g.set(false).unwrap().denied);
        assert_eq!(
            serde_json::from_str::<Value>(&fs::read_to_string(&file).unwrap()).unwrap(),
            serde_json::json!({"denyGit": false, "other": 1})
        );
    }

    #[test]
    fn a_settings_folder_in_place_of_the_file_is_a_problem() {
        let d = dir();
        let file = d.join("settings.json");
        fs::create_dir_all(&file).unwrap();
        let g = GitAccess::from_parts(APP, file, false);
        assert!(g.denied());
        assert!(g.state().problem.unwrap().contains("could not read"));
        let err = g.set(false).unwrap_err();
        assert!(
            err.contains("could not save the Git access setting"),
            "{err}"
        );
        assert!(g.denied(), "a failed save keeps the old value");
    }

    #[test]
    fn the_environment_forces_and_locks_denial() {
        let d = dir();
        let file = d.join("settings.json");
        fs::write(&file, r#"{"denyGit": false}"#).unwrap();
        let g = GitAccess::from_parts(APP, file.clone(), true);
        let s = g.state();
        assert!(s.denied);
        assert!(
            s.locked
                .as_deref()
                .unwrap()
                .contains("UIJIG_DENY_GIT is set"),
            "{s:?}"
        );
        assert!(g.set(false).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"denyGit": false}"#);
        let err = g.check("Compare git refs").unwrap_err();
        assert!(err.contains("Unset it and restart Starboard"), "{err}");
    }

    #[test]
    fn forced_values() {
        assert!(!is_forced(None));
        assert!(!is_forced(Some("".into())));
        assert!(!is_forced(Some("0".into())));
        assert!(is_forced(Some("1".into())));
        assert!(is_forced(Some("yes".into())));
    }
}
