// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! Updates (tauri-plugin-updater). At launch, and from the app's Check for
//! Updates… menu entry, the app reads the newest release's `latest.json` on
//! GitHub (tauri.conf.json's `plugins.updater.endpoints`). If it names a
//! newer version, a native dialog asks before anything is downloaded; on
//! yes, the update is downloaded and its signature checked against the
//! public key in tauri.conf.json (bound to the version it announces:
//! `requireSignedVersion`). A second dialog then asks to restart, saying to
//! save any unsaved work first, as quitting would; only on yes is it
//! installed and the app restarted. So nothing is installed unasked, nothing
//! unsigned is installed, and the app never closes while the user may still
//! be typing in it. The check gives up after CHECK_TIMEOUT and the download
//! after DOWNLOAD_TIMEOUT, so a stalled connection ends in an error, not a
//! check that never finishes. A download whose connection fails or breaks
//! off part way (reqwest says "error decoding response body") is tried
//! again, up to DOWNLOAD_TRIES times, before the user is told; what they are
//! told names the cause beneath that message (explain), such as a reset
//! connection or a timeout.
//!
//! The page has no part in it: no command, event or permission. Rust makes
//! the request, shows the dialogs and runs the installer, which on Windows
//! is the release's own NSIS setup and on macOS and Linux a swap of the
//! .app or the AppImage in place.
//!
//! A development build (version 0.0.0…), a Linux build that is not the
//! AppImage (only the AppImage can replace itself), and, at launch only,
//! a run with the app's opt-out variable (App::opt_out) set to anything but
//! 0 or empty do not check.
//!
//! What differs between the apps is an App value, which each app declares
//! once as a `static` and passes to check.

use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::UpdaterExt;

/// The id of the app's Check for Updates… menu entry.
pub const ID_CHECK: &str = "check-updates";

/// What the update dialogs say that differs from app to app.
#[derive(Debug)]
pub struct App {
    /// The app's name, as the dialogs say it ("Starboard").
    pub name: &'static str,
    /// Where the user checks again, as the end of "try again …" says it,
    /// starting with "from" ("from File → Check for Updates…").
    pub check_again: &'static str,
    /// Where every release can be downloaded by hand.
    pub releases: &'static str,
    /// The environment variable that turns off the check at launch
    /// ("STARBOARD_NO_UPDATE_CHECK").
    pub opt_out: &'static str,
}

/// How long reading latest.json may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long downloading the update may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How many times the download is tried before the user is told it failed.
const DOWNLOAD_TRIES: u32 = 3;

/// How long to wait before trying the download again.
const RETRY_PAUSE: Duration = Duration::from_secs(2);

/// Set while a check, its question or its install is under way, so a second
/// check (the menu while the launch check runs) never asks twice.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Why this run does not check for updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// A development build: it has no release to update from.
    Dev,
    /// Linux, but not the AppImage, which is the only bundle that updates itself.
    NotAppImage,
    /// The launch check, with the opt-out variable set.
    OptedOut,
}

impl Skip {
    /// What the menu's check says when this run of app does not check.
    pub fn message(self, app: &App) -> String {
        let name = app.name;
        match self {
            Skip::Dev => {
                format!("This is a development build of {name}, which does not update itself.")
            }
            Skip::NotAppImage => format!(
                "Only the AppImage of {name} updates itself. Download the newest release from GitHub."
            ),
            Skip::OptedOut => "Checking for updates is turned off.".to_string(),
        }
    }
}

/// opted_out is whether the opt-out variable's value turns the launch check
/// off: set, and neither empty nor 0.
pub fn opted_out(value: Option<OsString>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0")
}

/// skip is why a run of version on os (as std::env::consts::OS names it)
/// does not check, if it does not. appimage is whether it runs as an
/// AppImage (APPIMAGE is set), manual whether the user asked from the menu.
pub fn skip(
    version: &str,
    os: &str,
    appimage: bool,
    opted_out: bool,
    manual: bool,
) -> Option<Skip> {
    if version.starts_with("0.0.0") {
        return Some(Skip::Dev);
    }
    if os == "linux" && !appimage {
        return Some(Skip::NotAppImage);
    }
    if opted_out && !manual {
        return Some(Skip::OptedOut);
    }
    None
}

/// offer is the question asked when version of app is out and current runs.
pub fn offer(app: &App, version: &str, current: &str) -> String {
    let name = app.name;
    format!(
        "{name} {version} is available. You have {current}.\n\n\
         Download it now? {name} asks again before it closes to install it."
    )
}

/// ready is the question asked once version of app is downloaded and
/// verified.
pub fn ready(app: &App, version: &str) -> String {
    let name = app.name;
    format!(
        "{name} {version} is downloaded and ready to install.\n\n\
         Save any unsaved work first: {name} closes to install it, as when you \
         quit, and opens again when it is done."
    )
}

/// failed is what a dialog of app says when doing ("check for updates",
/// ...) failed with error: what failed, why, and what to do next.
pub fn failed(app: &App, doing: &str, error: &str) -> String {
    format!(
        "Could not {doing}: {error}\n\n\
         Check your internet connection and try again {}, \
         or download the newest release from {}.",
        app.check_again, app.releases
    )
}

/// explain is error followed by the causes beneath it, each said once, as
/// "error: cause: cause". reqwest's own message says only where a request
/// failed ("error decoding response body" for any break while reading the
/// download); its causes say why.
pub fn explain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(e) = cause {
        let said = e.to_string();
        if !said.is_empty() && !text.contains(&said) {
            text.push_str(": ");
            text.push_str(&said);
        }
        cause = e.source();
    }
    text
}

/// retryable is whether a download that failed with error may work if
/// tried again: its connection failed or broke off. A refused request, a
/// bad signature or the whole DOWNLOAD_TIMEOUT running out is not tried
/// again.
fn retryable(error: &tauri_plugin_updater::Error) -> bool {
    matches!(error, tauri_plugin_updater::Error::Reqwest(e) if !e.is_timeout())
}

/// log is what the app writes to stderr: its name in lower case, then text.
fn log(app: &App, text: &str) {
    eprintln!("{}: {text}", app.name.to_lowercase());
}

fn tell<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    kind: MessageDialogKind,
    text: impl Into<String>,
) {
    handle
        .dialog()
        .message(text)
        .title(app.name)
        .kind(kind)
        .show(|_| {});
}

fn done() {
    BUSY.store(false, Ordering::SeqCst);
}

/// check looks for an update of app without waiting for it. manual is
/// whether the user asked (the menu): only then does it say there is none,
/// or why it could not look. At launch, a failure is only logged.
pub fn check<R: Runtime>(app: &'static App, handle: &AppHandle<R>, manual: bool) {
    let current = handle.package_info().version.to_string();
    if let Some(why) = skip(
        &current,
        std::env::consts::OS,
        std::env::var_os("APPIMAGE").is_some(),
        opted_out(std::env::var_os(app.opt_out)),
        manual,
    ) {
        if manual {
            tell(handle, app, MessageDialogKind::Info, why.message(app));
        }
        return;
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        let found = match handle.updater_builder().timeout(CHECK_TIMEOUT).build() {
            Ok(updater) => updater.check().await,
            Err(e) => Err(e),
        };
        match found {
            Ok(Some(update)) => ask(app, handle, update, current),
            Ok(None) => {
                done();
                if manual {
                    tell(
                        &handle,
                        app,
                        MessageDialogKind::Info,
                        format!("You have the newest {}, {current}.", app.name),
                    );
                }
            }
            Err(e) => {
                done();
                log(app, &format!("could not check for updates: {e}"));
                if manual {
                    tell(
                        &handle,
                        app,
                        MessageDialogKind::Warning,
                        failed(app, "check for updates", &explain(&e)),
                    );
                }
            }
        }
    });
}

fn ask<R: Runtime>(
    app: &'static App,
    handle: AppHandle<R>,
    mut update: tauri_plugin_updater::Update,
    current: String,
) {
    handle
        .dialog()
        .message(offer(app, &update.version, &current))
        .title(format!("Update {}", app.name))
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Download".to_string(),
            "Later".to_string(),
        ))
        .show(move |yes| {
            if !yes {
                done();
                return;
            }
            update.timeout = Some(DOWNLOAD_TIMEOUT);
            tauri::async_runtime::spawn(async move {
                // download checks the signature: what it returns is verified.
                let mut tries = 1;
                let downloaded = loop {
                    match update.download(|_, _| {}, || {}).await {
                        Err(e) if tries < DOWNLOAD_TRIES && retryable(&e) => {
                            log(
                                app,
                                &format!(
                                    "download {tries} of {DOWNLOAD_TRIES} failed, trying again: {}",
                                    explain(&e)
                                ),
                            );
                            tries += 1;
                            let _ = tauri::async_runtime::spawn_blocking(|| {
                                std::thread::sleep(RETRY_PAUSE)
                            })
                            .await;
                        }
                        other => break other,
                    }
                };
                match downloaded {
                    Ok(bytes) => restart(app, handle, update, bytes),
                    Err(e) => fail(app, &handle, "download the update", &explain(&e)),
                }
            });
        });
}

fn restart<R: Runtime>(
    app: &'static App,
    handle: AppHandle<R>,
    update: tauri_plugin_updater::Update,
    bytes: Vec<u8>,
) {
    handle
        .dialog()
        .message(ready(app, &update.version))
        .title(format!("Update {}", app.name))
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Restart Now".to_string(),
            "Later".to_string(),
        ))
        .show(move |yes| {
            if !yes {
                done();
                return;
            }
            // On Windows this runs the setup and the app exits here.
            match update.install(bytes) {
                Ok(()) => handle.restart(),
                Err(e) => fail(app, &handle, "install the update", &explain(&e)),
            }
        });
}

fn fail<R: Runtime>(app: &App, handle: &AppHandle<R>, doing: &str, error: &str) {
    done();
    log(app, &format!("could not {doing}: {error}"));
    tell(
        handle,
        app,
        MessageDialogKind::Error,
        failed(app, doing, error),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    static APP: App = App {
        name: "Example",
        check_again: "from File → Check for Updates…",
        releases: "https://github.com/c65llc/example/releases",
        opt_out: "EXAMPLE_NO_UPDATE_CHECK",
    };

    #[test]
    fn a_development_build_never_checks() {
        for v in ["0.0.0-dev", "0.0.0"] {
            for manual in [false, true] {
                assert_eq!(
                    skip(v, "macos", false, false, manual),
                    Some(Skip::Dev),
                    "{v}"
                );
            }
        }
    }

    #[test]
    fn on_linux_only_the_appimage_checks() {
        assert_eq!(
            skip("0.7.0", "linux", false, false, true),
            Some(Skip::NotAppImage)
        );
        assert_eq!(skip("0.7.0", "linux", true, false, true), None);
        assert_eq!(skip("0.7.0", "macos", false, false, false), None);
        assert_eq!(skip("0.7.0", "windows", false, false, false), None);
    }

    #[test]
    fn opting_out_stops_the_launch_check_but_not_the_menus() {
        assert_eq!(
            skip("0.7.0", "windows", false, true, false),
            Some(Skip::OptedOut)
        );
        assert_eq!(skip("0.7.0", "windows", false, true, true), None);
    }

    #[test]
    fn the_opt_out_is_any_value_but_empty_or_zero() {
        assert!(!opted_out(None));
        assert!(!opted_out(Some(OsString::from(""))));
        assert!(!opted_out(Some(OsString::from("0"))));
        assert!(opted_out(Some(OsString::from("1"))));
        assert!(opted_out(Some(OsString::from("yes"))));
    }

    #[test]
    fn a_skip_names_the_app() {
        assert_eq!(
            Skip::Dev.message(&APP),
            "This is a development build of Example, which does not update itself."
        );
        assert!(Skip::NotAppImage
            .message(&APP)
            .starts_with("Only the AppImage of Example updates itself."));
        assert_eq!(
            Skip::OptedOut.message(&APP),
            "Checking for updates is turned off."
        );
    }

    #[test]
    fn restarting_says_to_save_first() {
        let text = ready(&APP, "0.8.0");
        assert!(text.starts_with("Example 0.8.0 is downloaded"), "{text}");
        assert!(text.contains("Save any unsaved work first"), "{text}");
        assert!(text.contains("Example closes to install it"), "{text}");
    }

    #[test]
    fn a_failure_says_what_failed_why_and_what_to_do() {
        let text = failed(&APP, "download the update", "timed out");
        assert!(
            text.starts_with("Could not download the update: timed out"),
            "{text}"
        );
        assert!(
            text.contains("try again from File → Check for Updates…, "),
            "{text}"
        );
        assert!(
            text.ends_with("from https://github.com/c65llc/example/releases."),
            "{text}"
        );
    }

    #[derive(Debug)]
    struct Cause(&'static str, Option<Box<Cause>>);

    impl std::fmt::Display for Cause {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Cause {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|c| c as _)
        }
    }

    #[test]
    fn an_error_is_explained_by_its_causes_each_said_once() {
        let error = Cause(
            "error decoding response body",
            Some(Box::new(Cause(
                "request or response body error",
                Some(Box::new(Cause("connection reset by peer", None))),
            ))),
        );
        assert_eq!(
            explain(&error),
            "error decoding response body: request or response body error: connection reset by peer"
        );
        let repeated = Cause("timed out", Some(Box::new(Cause("timed out", None))));
        assert_eq!(explain(&repeated), "timed out");
        assert_eq!(explain(&Cause("plain", None)), "plain");
    }

    #[test]
    fn only_a_broken_connection_is_tried_again() {
        let refused =
            tauri_plugin_updater::Error::Network("Download request failed with status: 404".into());
        assert!(!retryable(&refused));
    }

    #[test]
    fn the_offer_names_both_versions() {
        let text = offer(&APP, "0.8.0", "0.7.1");
        assert!(
            text.starts_with("Example 0.8.0 is available. You have 0.7.1."),
            "{text}"
        );
        assert!(text.contains("Example asks again"), "{text}");
    }
}
