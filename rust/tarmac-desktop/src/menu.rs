// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! The app's native menu bar, laid out the same way in every uijig app and
//! as each OS expects it.
//!
//! macOS:
//!
//! - **‹App›**: About ‹App›, Check for Updates…, Settings… (⌘,), Install
//!   Command Line Tools…, Services, Hide ‹App›, Hide Others, Show All, Quit.
//! - **File**: Open Folder… (⌘O), Open Recent, the page's File commands
//!   (New Screen…, New Ruling…), Close Window (⌘W), Close Project (⇧⌘W).
//! - **Edit**: Undo, Redo, Cut, Copy, Paste, Select All, then the page's
//!   Edit commands.
//! - **View**: the page's View commands (its views, its panes), then Enter
//!   Full Screen.
//! - **Project**: the page's Project commands (Format Files, Generate…),
//!   the app's counterparts of its command line.
//! - **Window**: Minimize, Zoom, Bring All to Front.
//! - **Help**: the app's help links (its documentation, release notes,
//!   issue tracker, source code), which open in the browser.
//!
//! Windows and Linux have the same File, Edit, View and Project, with
//! Settings… and Quit at the end of File, no ‹App› menu, a Window menu only
//! on Windows (GTK has no window items), and Check for Updates…, Install
//! Command Line Tools… and About ‹App› at the end of Help. GTK has no Quit,
//! Undo or Redo of its own either, and shows them always greyed out: there
//! Quit is the menu's (ID_QUIT), and Undo and Redo are shown only when they
//! are the app's own (App::own_undo). The page's own keys undo text.
//!
//! The page owns its commands: it sends the list (`set_commands`, through a
//! Tauri command of the app's) whenever the list changes, and a command
//! chosen from the menu sends the page `menu-command {id}`, which runs it.
//! So the native menu and the page's own project menu are one list, and
//! show the same commands with the same names. A page that has sent nothing
//! yet has a menu without them.
//!
//! The rest are the menu's own: Open Folder… and Open Recent send the page
//! `menu-open` (`{kind: "folder"}` or `{kind: "recent", path}`), Close
//! Project sends `menu-close`, the app's own Undo and Redo (App::own_undo)
//! send `menu-undo` and `menu-redo`, and Check for Updates… and Install
//! Command Line Tools… come back to the app from on_event (Own), since the
//! app runs them. About is the native About panel with the version, the
//! copyright, the license and the website, the only place the version is
//! shown.
//!
//! What differs between the apps is an App value, which each app declares
//! once as a `static`.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::menu::{
    AboutMetadata, CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// The events the menu sends the page.
pub const MENU_OPEN: &str = "menu-open";
pub const MENU_CLOSE: &str = "menu-close";
pub const MENU_UNDO: &str = "menu-undo";
pub const MENU_REDO: &str = "menu-redo";
pub const MENU_COMMAND: &str = "menu-command";

/// The ids of the menu's own entries. ID_CHECK is update::ID_CHECK, so the
/// two cannot drift apart.
pub const ID_CHECK: &str = crate::update::ID_CHECK;
pub const ID_INSTALL_CLI: &str = "install-cli";
pub const ID_OPEN_FOLDER: &str = "open-folder";
pub const ID_OPEN_RECENT: &str = "open-recent";
pub const ID_NO_RECENT: &str = "no-recent";
pub const ID_CLOSE_PROJECT: &str = "close-project";
/// Quit where the OS has no Quit item for a menu: on Linux.
pub const ID_QUIT: &str = "app-quit";
pub const ID_UNDO: &str = "edit-undo";
pub const ID_REDO: &str = "edit-redo";
const ID_RECENT: &str = "recent:";
const ID_COMMAND: &str = "command:";
const ID_HELP: &str = "help:";

/// The window the page is in.
const MAIN_WINDOW: &str = "main";

/// The most characters of a label the menu shows.
const LABEL_MAX: usize = 48;

/// The most commands the page may put in the menu; more are left out.
const COMMANDS_MAX: usize = 100;

/// What the menu says and links to that differs from app to app.
#[derive(Debug)]
pub struct App {
    /// The app's name ("Starboard").
    pub name: &'static str,
    /// The About panel's line about the app ("Screens and flows, as plain files.").
    pub tagline: &'static str,
    /// The app's website, and how the About panel shows it.
    pub website: &'static str,
    pub website_label: &'static str,
    /// The app's source code.
    pub source: &'static str,
    pub copyright: &'static str,
    pub license: &'static str,
    /// Help's links, in order, as (label, https URL). A label of "-" is a separator.
    pub help: &'static [(&'static str, &'static str)],
    /// Whether Edit's Undo and Redo are the app's own (sending the page
    /// menu-undo and menu-redo) rather than the OS's, for a page that keeps
    /// its own undo history (a canvas) that the OS's undo cannot reach.
    pub own_undo: bool,
}

/// A recent project, as Open Recent lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recent {
    pub path: String,
    pub name: String,
}

/// The menu a page command goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    /// The ‹App› menu on macOS, the end of File elsewhere (Settings…).
    App,
    File,
    Edit,
    View,
    Project,
}

/// One of the page's commands, as it sends them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    /// The id the page knows it by; menu-command carries it back.
    pub id: String,
    pub label: String,
    pub menu: Group,
    /// Its shortcut, as a Tauri accelerator ("CmdOrCtrl+1"). One the OS
    /// does not take is left off rather than losing the item.
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// A check mark, for a command that shows or hides something.
    #[serde(default)]
    pub checked: Option<bool>,
    /// The command starts a new group within its menu: a separator before it.
    #[serde(default)]
    pub separator: bool,
}

fn yes() -> bool {
    true
}

/// What the app's own Undo and Redo would do, as the page last said
/// ("Rename Token"); none for plain Undo and Redo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UndoLabels {
    pub undo: Option<String>,
    pub redo: Option<String>,
}

/// undo_label is Undo or Redo with the name of the step it would take.
fn undo_label(verb: &str, step: Option<&str>) -> String {
    match step.map(str::trim).filter(|s| !s.is_empty()) {
        Some(step) => format!("{verb} {}", menu_label(step)),
        None => verb.to_string(),
    }
}

/// What menu-command carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Picked {
    pub id: String,
}

/// What menu-open carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MenuOpen {
    Folder,
    Recent { path: String },
}

/// The entries the app runs itself, which on_event hands back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Own {
    CheckForUpdates,
    InstallCommandLineTools,
}

/// An OS-provided entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Native {
    About,
    Services,
    Hide,
    HideOthers,
    ShowAll,
    Quit,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    CloseWindow,
    Fullscreen,
    Minimize,
    Zoom,
    BringAllToFront,
}

/// One entry of a menu, before Tauri builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Item {
        id: String,
        label: String,
        enabled: bool,
        key: Option<String>,
        checked: Option<bool>,
    },
    Submenu {
        id: String,
        label: String,
        items: Vec<Entry>,
    },
    Native(Native),
    Separator,
}

/// One menu of the menu bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Top {
    pub title: String,
    pub entries: Vec<Entry>,
}

fn item(id: &str, label: &str, key: Option<&str>) -> Entry {
    Entry::Item {
        id: id.to_string(),
        label: label.to_string(),
        enabled: true,
        key: key.map(str::to_string),
        checked: None,
    }
}

/// menu_label is a name as a menu entry: cut to LABEL_MAX characters,
/// control characters out, and `&` doubled where a menu would take it for
/// a mnemonic.
pub fn menu_label(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(LABEL_MAX)
        .collect();
    let clean = clean.trim();
    let shown = if clean.is_empty() { "(unnamed)" } else { clean };
    shown.replace('&', "&&")
}

/// page_entries is the page's commands of one group, each with a separator
/// before it where it asks for one (never first or twice).
fn page_entries(commands: &[Command], group: Group) -> Vec<Entry> {
    let mut out = Vec::new();
    for c in commands
        .iter()
        .take(COMMANDS_MAX)
        .filter(|c| c.menu == group)
    {
        if c.separator && !out.is_empty() && out.last() != Some(&Entry::Separator) {
            out.push(Entry::Separator);
        }
        out.push(Entry::Item {
            id: format!("{ID_COMMAND}{}", c.id),
            label: menu_label(&c.label),
            enabled: c.enabled,
            key: c.key.clone(),
            checked: c.checked,
        });
    }
    out
}

/// joined is the groups given, with one separator between each two that
/// are not empty.
fn joined(groups: Vec<Vec<Entry>>) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for g in groups.into_iter().filter(|g| !g.is_empty()) {
        if !out.is_empty() {
            out.push(Entry::Separator);
        }
        out.extend(g);
    }
    out
}

fn recent_entries(recents: &[Recent]) -> Vec<Entry> {
    let mut list: Vec<Entry> = recents
        .iter()
        .map(|r| {
            item(
                &format!("{ID_RECENT}{}", r.path),
                &menu_label(&r.name),
                None,
            )
        })
        .collect();
    if list.is_empty() {
        list.push(Entry::Item {
            id: ID_NO_RECENT.to_string(),
            label: "No Recent Projects".to_string(),
            enabled: false,
            key: None,
            checked: None,
        });
    }
    list
}

fn help_entries(app: &App) -> Vec<Entry> {
    app.help
        .iter()
        .enumerate()
        .map(|(i, (label, _))| {
            if *label == "-" {
                Entry::Separator
            } else {
                item(&format!("{ID_HELP}{i}"), label, None)
            }
        })
        .collect()
}

/// layout is the menu bar on os (as std::env::consts::OS names it), for
/// the recent list, the page's commands and what Undo and Redo would do.
pub fn layout(
    app: &App,
    os: &str,
    recents: &[Recent],
    commands: &[Command],
    undoing: &UndoLabels,
) -> Vec<Top> {
    let mac = os == "macos";
    let check = item(ID_CHECK, "Check for Updates…", None);
    let install = item(ID_INSTALL_CLI, "Install Command Line Tools…", None);
    let mut tops = Vec::new();

    if mac {
        tops.push(Top {
            title: app.name.to_string(),
            entries: joined(vec![
                vec![Entry::Native(Native::About), check.clone()],
                page_entries(commands, Group::App),
                vec![install.clone()],
                vec![Entry::Native(Native::Services)],
                vec![
                    Entry::Native(Native::Hide),
                    Entry::Native(Native::HideOthers),
                    Entry::Native(Native::ShowAll),
                ],
                vec![Entry::Native(Native::Quit)],
            ]),
        });
    }

    let open = vec![
        item(ID_OPEN_FOLDER, "Open Folder…", Some("CmdOrCtrl+O")),
        Entry::Submenu {
            id: ID_OPEN_RECENT.to_string(),
            label: "Open Recent".to_string(),
            items: recent_entries(recents),
        },
    ];
    let mut close = Vec::new();
    if os != "linux" {
        close.push(Entry::Native(Native::CloseWindow));
    }
    close.push(item(
        ID_CLOSE_PROJECT,
        "Close Project",
        Some("Shift+CmdOrCtrl+W"),
    ));
    let mut file = vec![open, page_entries(commands, Group::File), close];
    if !mac {
        file.push(page_entries(commands, Group::App));
        file.push(vec![if os == "linux" {
            item(ID_QUIT, "Quit", Some("CmdOrCtrl+Q"))
        } else {
            Entry::Native(Native::Quit)
        }]);
    }
    tops.push(Top {
        title: "File".to_string(),
        entries: joined(file),
    });

    let undo = if app.own_undo {
        let redo = if os == "windows" {
            "Ctrl+Y"
        } else {
            "Shift+CmdOrCtrl+Z"
        };
        vec![
            item(
                ID_UNDO,
                &undo_label("Undo", undoing.undo.as_deref()),
                Some("CmdOrCtrl+Z"),
            ),
            item(
                ID_REDO,
                &undo_label("Redo", undoing.redo.as_deref()),
                Some(redo),
            ),
        ]
    } else if os == "linux" {
        Vec::new()
    } else {
        vec![Entry::Native(Native::Undo), Entry::Native(Native::Redo)]
    };
    tops.push(Top {
        title: "Edit".to_string(),
        entries: joined(vec![
            undo,
            vec![
                Entry::Native(Native::Cut),
                Entry::Native(Native::Copy),
                Entry::Native(Native::Paste),
                Entry::Native(Native::SelectAll),
            ],
            page_entries(commands, Group::Edit),
        ]),
    });

    let mut view = vec![page_entries(commands, Group::View)];
    if mac {
        view.push(vec![Entry::Native(Native::Fullscreen)]);
    }
    let view = joined(view);
    if !view.is_empty() {
        tops.push(Top {
            title: "View".to_string(),
            entries: view,
        });
    }

    let project = page_entries(commands, Group::Project);
    if !project.is_empty() {
        tops.push(Top {
            title: "Project".to_string(),
            entries: project,
        });
    }

    if mac {
        tops.push(Top {
            title: "Window".to_string(),
            entries: vec![
                Entry::Native(Native::Minimize),
                Entry::Native(Native::Zoom),
                Entry::Separator,
                Entry::Native(Native::BringAllToFront),
            ],
        });
    } else if os == "windows" {
        tops.push(Top {
            title: "Window".to_string(),
            entries: vec![Entry::Native(Native::Minimize), Entry::Native(Native::Zoom)],
        });
    }

    let mut help = vec![help_entries(app)];
    if !mac {
        help.push(vec![check, install]);
        help.push(vec![Entry::Native(Native::About)]);
    }
    tops.push(Top {
        title: "Help".to_string(),
        entries: joined(help),
    });
    tops
}

/// What a chosen entry does, by its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Own(Own),
    /// Close the window, which ends the app as closing it by its button does.
    Quit,
    /// Send the page this event, with no payload.
    Event(&'static str),
    Open(MenuOpen),
    Command(Picked),
    /// Open this help link in the browser.
    Link(&'static str),
}

/// action is what the entry of id does, if it is one of the menu's.
pub fn action(app: &App, id: &str) -> Option<Action> {
    Some(match id {
        ID_CHECK => Action::Own(Own::CheckForUpdates),
        ID_INSTALL_CLI => Action::Own(Own::InstallCommandLineTools),
        ID_QUIT => Action::Quit,
        ID_CLOSE_PROJECT => Action::Event(MENU_CLOSE),
        ID_UNDO => Action::Event(MENU_UNDO),
        ID_REDO => Action::Event(MENU_REDO),
        ID_OPEN_FOLDER => Action::Open(MenuOpen::Folder),
        _ => {
            if let Some(path) = id.strip_prefix(ID_RECENT).filter(|p| !p.is_empty()) {
                Action::Open(MenuOpen::Recent {
                    path: path.to_string(),
                })
            } else if let Some(cmd) = id.strip_prefix(ID_COMMAND).filter(|c| !c.is_empty()) {
                Action::Command(Picked {
                    id: cmd.to_string(),
                })
            } else {
                let n = id.strip_prefix(ID_HELP)?;
                let (label, url) = app.help.get(n.parse::<usize>().ok()?)?;
                if *label == "-" || !url.starts_with("https://") {
                    return None;
                }
                Action::Link(url)
            }
        }
    })
}

/// about_metadata is what the native About panel shows.
pub fn about_metadata(app: &App, version: &str) -> AboutMetadata<'static> {
    AboutMetadata {
        name: Some(app.name.to_string()),
        version: Some(version.to_string()),
        short_version: about_build(),
        copyright: Some(app.copyright.to_string()),
        license: Some(app.license.to_string()),
        website: Some(app.website.to_string()),
        website_label: Some(app.website_label.to_string()),
        comments: Some(format!("{}\nSource: {}", app.tagline, app.source)),
        credits: Some(format!("Source: {}", app.source)),
        ..Default::default()
    }
}

/// about_build is the About panel's build, shown in brackets after the
/// version. macOS reads it from the bundle's CFBundleVersion when it is not
/// given, which Tauri sets to the version itself, so the panel said the
/// version twice ("1.2.3 (1.2.3)"); an empty build shows none. Elsewhere
/// muda puts any build in brackets after the version, so there is none.
fn about_build() -> Option<String> {
    cfg!(target_os = "macos").then(String::new)
}

/// set_undo_labels names the app's own Undo and Redo by what they would do.
/// It changes the two items where they are, so a menu that is open stays so;
/// an app without its own (App::own_undo) has none, and nothing happens. A
/// menu built later has the names too.
pub fn set_undo_labels<R: Runtime>(handle: &AppHandle<R>, labels: UndoLabels) {
    let items = [
        (ID_UNDO, undo_label("Undo", labels.undo.as_deref())),
        (ID_REDO, undo_label("Redo", labels.redo.as_deref())),
    ];
    if handle.try_state::<Undoing>().is_none() {
        handle.manage(Undoing::default());
    }
    *handle
        .state::<Undoing>()
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = labels;
    let Some(menu) = handle.menu() else { return };
    for sub in menu.items().unwrap_or_default() {
        let Some(sub) = sub.as_submenu() else {
            continue;
        };
        for (id, label) in &items {
            if let Some(item) = sub.get(*id) {
                if let Some(Err(e)) = item.as_menuitem().map(|i| i.set_text(label)) {
                    eprintln!("could not rename {id} in the menu: {e}");
                }
            }
        }
    }
}

/// The Undo and Redo names as the page last sent them, kept as Tauri state.
#[derive(Debug, Default)]
struct Undoing(Mutex<UndoLabels>);

fn undo_labels_now<R: Runtime>(handle: &AppHandle<R>) -> UndoLabels {
    handle
        .try_state::<Undoing>()
        .map(|s| s.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default()
}

/// The page's commands as it last sent them, kept as Tauri state.
#[derive(Debug, Default)]
pub struct Commands(Mutex<Vec<Command>>);

/// set_commands keeps the page's commands for the next build. The app's
/// Tauri command calls it, then rebuilds the menu.
pub fn set_commands<R: Runtime>(handle: &AppHandle<R>, mut commands: Vec<Command>) {
    commands.truncate(COMMANDS_MAX);
    if handle.try_state::<Commands>().is_none() {
        handle.manage(Commands::default());
    }
    let state = handle.state::<Commands>();
    let mut held = state.0.lock().unwrap_or_else(|e| e.into_inner());
    *held = commands;
}

fn commands_now<R: Runtime>(handle: &AppHandle<R>) -> Vec<Command> {
    handle
        .try_state::<Commands>()
        .map(|s| s.0.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default()
}

fn native<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    n: Native,
) -> tauri::Result<PredefinedMenuItem<R>> {
    match n {
        Native::About => {
            let version = handle.package_info().version.to_string();
            PredefinedMenuItem::about(
                handle,
                Some(&format!("About {}", app.name)),
                Some(about_metadata(app, &version)),
            )
        }
        Native::Services => PredefinedMenuItem::services(handle, None),
        Native::Hide => PredefinedMenuItem::hide(handle, None),
        Native::HideOthers => PredefinedMenuItem::hide_others(handle, None),
        Native::ShowAll => PredefinedMenuItem::show_all(handle, None),
        Native::Quit => PredefinedMenuItem::quit(handle, None),
        Native::Undo => PredefinedMenuItem::undo(handle, None),
        Native::Redo => PredefinedMenuItem::redo(handle, None),
        Native::Cut => PredefinedMenuItem::cut(handle, None),
        Native::Copy => PredefinedMenuItem::copy(handle, None),
        Native::Paste => PredefinedMenuItem::paste(handle, None),
        Native::SelectAll => PredefinedMenuItem::select_all(handle, None),
        Native::CloseWindow => PredefinedMenuItem::close_window(handle, None),
        Native::Fullscreen => PredefinedMenuItem::fullscreen(handle, None),
        Native::Minimize => PredefinedMenuItem::minimize(handle, None),
        Native::Zoom => PredefinedMenuItem::maximize(handle, Some("Zoom")),
        Native::BringAllToFront => PredefinedMenuItem::bring_all_to_front(handle, None),
    }
}

/// make is entry built by Tauri. A shortcut the OS refuses is dropped, so
/// the item is still there.
fn make<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    entry: &Entry,
) -> tauri::Result<Box<dyn IsMenuItem<R>>> {
    Ok(match entry {
        Entry::Item {
            id,
            label,
            enabled,
            key,
            checked: Some(checked),
        } => Box::new(
            CheckMenuItem::with_id(
                handle,
                id.as_str(),
                label,
                *enabled,
                *checked,
                key.as_deref(),
            )
            .or_else(|_| {
                CheckMenuItem::with_id(handle, id.as_str(), label, *enabled, *checked, None::<&str>)
            })?,
        ),
        Entry::Item {
            id,
            label,
            enabled,
            key,
            checked: None,
        } => Box::new(
            MenuItem::with_id(handle, id.as_str(), label, *enabled, key.as_deref()).or_else(
                |_| MenuItem::with_id(handle, id.as_str(), label, *enabled, None::<&str>),
            )?,
        ),
        Entry::Submenu { id, label, items } => {
            let sub = Submenu::with_id(handle, id.as_str(), label, true)?;
            for e in items {
                sub.append(make(handle, app, e)?.as_ref())?;
            }
            Box::new(sub)
        }
        Entry::Native(n) => Box::new(native(handle, app, *n)?),
        Entry::Separator => Box::new(PredefinedMenuItem::separator(handle)?),
    })
}

/// build is the menu bar for this OS, the recent list given and the page's
/// commands as it last sent them.
pub fn build<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    recents: &[Recent],
) -> tauri::Result<Menu<R>> {
    let menu = Menu::new(handle)?;
    let commands = commands_now(handle);
    for top in layout(
        app,
        std::env::consts::OS,
        recents,
        &commands,
        &undo_labels_now(handle),
    ) {
        let sub = Submenu::new(handle, &top.title, true)?;
        for e in &top.entries {
            sub.append(make(handle, app, e)?.as_ref())?;
        }
        #[cfg(target_os = "macos")]
        {
            // macOS adds its search field to Help, and the open windows to Window.
            if top.title == "Help" {
                sub.set_as_help_menu_for_nsapp()?;
            } else if top.title == "Window" {
                sub.set_as_windows_menu_for_nsapp()?;
            }
        }
        menu.append(&sub)?;
    }
    Ok(menu)
}

/// install sets the app's menu bar.
pub fn install<R: Runtime>(
    handle: &AppHandle<R>,
    app: &App,
    recents: &[Recent],
) -> tauri::Result<()> {
    handle.set_menu(build(handle, app, recents)?)?;
    Ok(())
}

/// open_link opens a help link in the user's browser. Only Help's own
/// https links come here, never one from the page or a project.
fn open_link(url: &str) {
    #[cfg(target_os = "macos")]
    let spawned = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let spawned = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let spawned = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = spawned {
        eprintln!("could not open {url}: {e}");
    }
}

/// on_event does what the entry of id asks: sends the page its event or
/// opens a help link, or hands back Check for Updates… and Install Command
/// Line Tools…, which the app runs.
pub fn on_event<R: Runtime>(handle: &AppHandle<R>, app: &App, id: &str) -> Option<Own> {
    let sent = match action(app, id)? {
        Action::Own(own) => return Some(own),
        Action::Link(url) => {
            open_link(url);
            return None;
        }
        Action::Quit => {
            let closed = handle.get_webview_window(MAIN_WINDOW).map(|w| w.close());
            if !matches!(closed, Some(Ok(()))) {
                handle.exit(0);
            }
            return None;
        }
        Action::Event(event) => handle.emit_to(MAIN_WINDOW, event, ()),
        Action::Open(open) => handle.emit_to(MAIN_WINDOW, MENU_OPEN, open),
        Action::Command(picked) => handle.emit_to(MAIN_WINDOW, MENU_COMMAND, picked),
    };
    if let Err(e) = sent {
        eprintln!("{}: could not send a menu event: {e}", app.name);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    static APP: App = App {
        name: "Tool",
        tagline: "A tool.",
        website: "https://tool.example",
        website_label: "tool.example",
        source: "https://github.com/example/tool",
        copyright: "© 2026 C65 LLC",
        license: "AGPL-3.0-only",
        help: &[
            ("Tool Help", "https://tool.example/docs/"),
            ("-", ""),
            ("Source Code", "https://github.com/example/tool"),
            ("Bad", "http://insecure.example"),
        ],
        own_undo: false,
    };

    fn cmd(id: &str, menu: Group) -> Command {
        Command {
            id: id.to_string(),
            label: id.to_string(),
            menu,
            key: None,
            enabled: true,
            checked: None,
            separator: false,
        }
    }

    fn titles(tops: &[Top]) -> Vec<&str> {
        tops.iter().map(|t| t.title.as_str()).collect()
    }

    fn top<'a>(tops: &'a [Top], title: &str) -> &'a [Entry] {
        &tops.iter().find(|t| t.title == title).unwrap().entries
    }

    fn ids(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| match e {
                Entry::Item { id, .. } | Entry::Submenu { id, .. } => id.clone(),
                Entry::Native(n) => format!("{n:?}"),
                Entry::Separator => "-".to_string(),
            })
            .collect()
    }

    fn all() -> Vec<Command> {
        vec![
            cmd("settings", Group::App),
            cmd("new", Group::File),
            cmd("find", Group::Edit),
            cmd("view-1", Group::View),
            cmd("format", Group::Project),
        ]
    }

    #[test]
    fn macos_has_the_standard_menus_in_order() {
        let tops = layout(&APP, "macos", &[], &all(), &UndoLabels::default());
        assert_eq!(
            titles(&tops),
            ["Tool", "File", "Edit", "View", "Project", "Window", "Help"]
        );
        assert_eq!(
            ids(top(&tops, "Tool")),
            [
                "About",
                ID_CHECK,
                "-",
                "command:settings",
                "-",
                ID_INSTALL_CLI,
                "-",
                "Services",
                "-",
                "Hide",
                "HideOthers",
                "ShowAll",
                "-",
                "Quit"
            ]
        );
        assert_eq!(
            ids(top(&tops, "File")),
            [
                ID_OPEN_FOLDER,
                ID_OPEN_RECENT,
                "-",
                "command:new",
                "-",
                "CloseWindow",
                ID_CLOSE_PROJECT
            ]
        );
        assert_eq!(
            ids(top(&tops, "Edit")),
            [
                "Undo",
                "Redo",
                "-",
                "Cut",
                "Copy",
                "Paste",
                "SelectAll",
                "-",
                "command:find"
            ]
        );
        assert_eq!(
            ids(top(&tops, "View")),
            ["command:view-1", "-", "Fullscreen"]
        );
        assert_eq!(ids(top(&tops, "Project")), ["command:format"]);
        assert_eq!(
            ids(top(&tops, "Window")),
            ["Minimize", "Zoom", "-", "BringAllToFront"]
        );
        assert_eq!(ids(top(&tops, "Help")), ["help:0", "-", "help:2", "help:3"]);
    }

    #[test]
    fn windows_and_linux_keep_settings_and_quit_in_file_and_the_rest_in_help() {
        for os in ["windows", "linux"] {
            let tops = layout(&APP, os, &[], &all(), &UndoLabels::default());
            let window = if os == "windows" {
                vec!["Window"]
            } else {
                vec![]
            };
            let mut want = vec!["File", "Edit", "View", "Project"];
            want.extend(window);
            want.push("Help");
            assert_eq!(titles(&tops), want, "{os}");
            let mut file = vec![ID_OPEN_FOLDER, ID_OPEN_RECENT, "-", "command:new", "-"];
            if os == "windows" {
                file.push("CloseWindow");
            }
            let quit = if os == "windows" { "Quit" } else { ID_QUIT };
            file.extend([ID_CLOSE_PROJECT, "-", "command:settings", "-", quit]);
            assert_eq!(ids(top(&tops, "File")), file, "{os}");
            assert_eq!(
                ids(top(&tops, "Help")),
                [
                    "help:0",
                    "-",
                    "help:2",
                    "help:3",
                    "-",
                    ID_CHECK,
                    ID_INSTALL_CLI,
                    "-",
                    "About"
                ],
                "{os}"
            );
            assert_eq!(ids(top(&tops, "View")), ["command:view-1"], "{os}");
        }
    }

    #[test]
    fn linux_shows_no_item_gtk_would_grey_out_for_good() {
        let tops = layout(&APP, "linux", &[], &all(), &UndoLabels::default());
        assert_eq!(
            ids(top(&tops, "Edit")),
            ["Cut", "Copy", "Paste", "SelectAll", "-", "command:find"]
        );
        let quit = top(&tops, "File").last();
        assert_eq!(quit, Some(&item(ID_QUIT, "Quit", Some("CmdOrCtrl+Q"))));
        assert_eq!(action(&APP, ID_QUIT), Some(Action::Quit));
        for os in ["macos", "windows"] {
            let tops = layout(&APP, os, &[], &all(), &UndoLabels::default());
            assert_eq!(ids(top(&tops, "Edit"))[..2], ["Undo", "Redo"], "{os}");
        }
    }

    #[test]
    fn a_page_with_no_commands_yet_has_no_view_or_project_menu_off_macos() {
        let tops = layout(&APP, "linux", &[], &[], &UndoLabels::default());
        assert_eq!(titles(&tops), ["File", "Edit", "Help"]);
        let tops = layout(&APP, "macos", &[], &[], &UndoLabels::default());
        assert_eq!(
            titles(&tops),
            ["Tool", "File", "Edit", "View", "Window", "Help"]
        );
    }

    #[test]
    fn own_undo_replaces_the_oss_undo_with_each_oss_keys() {
        let app = App {
            own_undo: true,
            ..APP
        };
        for os in ["macos", "linux", "windows"] {
            let tops = layout(&app, os, &[], &[], &UndoLabels::default());
            let edit = top(&tops, "Edit");
            assert_eq!(edit[0], item(ID_UNDO, "Undo", Some("CmdOrCtrl+Z")), "{os}");
            let redo = if os == "windows" {
                "Ctrl+Y"
            } else {
                "Shift+CmdOrCtrl+Z"
            };
            assert_eq!(edit[1], item(ID_REDO, "Redo", Some(redo)), "{os}");
        }
        assert_eq!(action(&app, ID_UNDO), Some(Action::Event(MENU_UNDO)));
        assert_eq!(action(&app, ID_REDO), Some(Action::Event(MENU_REDO)));
    }

    #[test]
    fn own_undo_names_the_step_it_would_take() {
        let app = App {
            own_undo: true,
            ..APP
        };
        let undoing = UndoLabels {
            undo: Some("Rename Token".to_string()),
            redo: Some(" ".to_string()),
        };
        let tops = layout(&app, "macos", &[], &[], &undoing);
        let edit = top(&tops, "Edit");
        assert_eq!(
            edit[0],
            item(ID_UNDO, "Undo Rename Token", Some("CmdOrCtrl+Z"))
        );
        assert_eq!(edit[1], item(ID_REDO, "Redo", Some("Shift+CmdOrCtrl+Z")));
    }

    #[test]
    fn open_recent_lists_the_recent_projects_or_says_there_are_none() {
        let recents = [
            Recent {
                path: "/w/a & b".to_string(),
                name: "a & b".to_string(),
            },
            Recent {
                path: "/w/c".to_string(),
                name: "c".to_string(),
            },
        ];
        let tops = layout(&APP, "macos", &recents, &[], &UndoLabels::default());
        let Entry::Submenu { items, .. } = &top(&tops, "File")[1] else {
            panic!("no Open Recent")
        };
        assert_eq!(ids(items), ["recent:/w/a & b", "recent:/w/c"]);
        assert!(matches!(&items[0], Entry::Item { label, .. } if label == "a && b"));
        assert_eq!(
            action(&APP, "recent:/w/a & b"),
            Some(Action::Open(MenuOpen::Recent {
                path: "/w/a & b".to_string()
            }))
        );
        let tops = layout(&APP, "macos", &[], &[], &UndoLabels::default());
        let Entry::Submenu { items, .. } = &top(&tops, "File")[1] else {
            panic!("no Open Recent")
        };
        assert!(matches!(&items[0], Entry::Item { id, enabled: false, .. } if id == ID_NO_RECENT));
    }

    #[test]
    fn page_commands_keep_their_label_key_state_and_separators() {
        let mut a = cmd("a", Group::Project);
        a.separator = true; // first in its menu: no separator
        let mut b = cmd("b", Group::Project);
        b.key = Some("CmdOrCtrl+B".to_string());
        b.enabled = false;
        let mut c = cmd("c", Group::Project);
        c.separator = true;
        c.checked = Some(true);
        c.label = "Tom & Jerry\n".to_string();
        let tops = layout(&APP, "linux", &[], &[a, b, c], &UndoLabels::default());
        let project = top(&tops, "Project");
        assert_eq!(ids(project), ["command:a", "command:b", "-", "command:c"]);
        assert_eq!(
            project[1],
            Entry::Item {
                id: "command:b".to_string(),
                label: "b".to_string(),
                enabled: false,
                key: Some("CmdOrCtrl+B".to_string()),
                checked: None
            }
        );
        assert!(
            matches!(&project[3], Entry::Item { label, checked: Some(true), .. } if label == "Tom && Jerry")
        );
    }

    #[test]
    fn at_most_commands_max_page_commands_are_shown() {
        let many: Vec<Command> = (0..COMMANDS_MAX + 5)
            .map(|i| cmd(&format!("c{i}"), Group::Project))
            .collect();
        let tops = layout(&APP, "linux", &[], &many, &UndoLabels::default());
        assert_eq!(top(&tops, "Project").len(), COMMANDS_MAX);
    }

    #[test]
    fn each_entry_does_what_it_names() {
        assert_eq!(
            action(&APP, ID_CHECK),
            Some(Action::Own(Own::CheckForUpdates))
        );
        assert_eq!(
            action(&APP, ID_INSTALL_CLI),
            Some(Action::Own(Own::InstallCommandLineTools))
        );
        assert_eq!(
            action(&APP, ID_CLOSE_PROJECT),
            Some(Action::Event(MENU_CLOSE))
        );
        assert_eq!(
            action(&APP, ID_OPEN_FOLDER),
            Some(Action::Open(MenuOpen::Folder))
        );
        assert_eq!(
            action(&APP, "command:format"),
            Some(Action::Command(Picked {
                id: "format".to_string()
            }))
        );
        assert_eq!(
            action(&APP, "help:0"),
            Some(Action::Link("https://tool.example/docs/"))
        );
        // The OS's own undo is not ours when own_undo is off; it never reaches on_event.
        for none in [
            "help:1",
            "help:3",
            "help:9",
            "help:x",
            "recent:",
            "command:",
            ID_NO_RECENT,
            ID_OPEN_RECENT,
            "quit",
            "",
        ] {
            assert_eq!(action(&APP, none), None, "{none}");
        }
    }

    #[test]
    fn commands_come_from_the_page_as_json() {
        let got: Vec<Command> = serde_json::from_value(serde_json::json!([
            {"id": "format", "label": "Format Files", "menu": "project"},
            {"id": "view-1", "label": "Screens", "menu": "view", "key": "CmdOrCtrl+1",
             "enabled": false, "checked": true, "separator": true}
        ]))
        .unwrap();
        assert_eq!(
            got[0],
            cmd_labelled("format", "Format Files", Group::Project)
        );
        assert_eq!(got[1].key.as_deref(), Some("CmdOrCtrl+1"));
        assert!(!got[1].enabled && got[1].checked == Some(true) && got[1].separator);
        assert!(serde_json::from_value::<Command>(
            serde_json::json!({"id": "x", "label": "x", "menu": "window"})
        )
        .is_err());
        assert!(serde_json::from_value::<Command>(
            serde_json::json!({"id": "x", "label": "x", "menu": "file", "run": "rm"})
        )
        .is_err());
        assert_eq!(
            serde_json::to_value(Picked { id: "x".into() }).unwrap(),
            serde_json::json!({"id": "x"})
        );
        assert_eq!(
            serde_json::to_value(MenuOpen::Recent { path: "/p".into() }).unwrap(),
            serde_json::json!({"kind": "recent", "path": "/p"})
        );
    }

    fn cmd_labelled(id: &str, label: &str, menu: Group) -> Command {
        Command {
            label: label.to_string(),
            ..cmd(id, menu)
        }
    }

    #[test]
    fn about_shows_the_version_copyright_license_and_website() {
        let meta = about_metadata(&APP, "1.2.3");
        assert_eq!(meta.name.as_deref(), Some("Tool"));
        assert_eq!(meta.version.as_deref(), Some("1.2.3"));
        if cfg!(target_os = "macos") {
            assert_eq!(meta.short_version.as_deref(), Some(""));
        } else {
            assert_eq!(meta.short_version, None);
        }
        assert_eq!(meta.copyright.as_deref(), Some("© 2026 C65 LLC"));
        assert_eq!(meta.license.as_deref(), Some("AGPL-3.0-only"));
        assert_eq!(meta.website.as_deref(), Some("https://tool.example"));
        assert!(meta.comments.unwrap().contains(APP.source));
    }

    #[test]
    fn a_menu_label_is_cut_cleaned_and_keeps_ampersands_literal() {
        assert_eq!(menu_label("Tom & Jerry"), "Tom && Jerry");
        assert_eq!(menu_label("a\nb"), "a b");
        assert_eq!(menu_label(&"n".repeat(100)).chars().count(), LABEL_MAX);
        assert_eq!(menu_label("  "), "(unnamed)");
    }
}
