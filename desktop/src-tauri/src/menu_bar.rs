//! The menu bar item, as Claude's "Show Claude in the menu bar" offers:
//! Lacus's mark, how many Sessions are in progress beside it, and a menu of
//! the ones waiting on the operator and the ones running, each opening its
//! Session even with every window closed. The main window reports them, and
//! whether the user wants the item at all (General settings).

use crate::{
    Desktop,
    commands::{in_local_workspace, is_session_id},
    quick, quit, window,
};
use std::sync::{Arc, Mutex};
use tauri::{
    AppHandle, Manager, WebviewWindow, Wry,
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
};

const ID: &str = "lacus";
const OPEN: &str = "menu-bar-open";
const NEW_SESSION: &str = "menu-bar-new-session";
const QUICK_ENTRY: &str = "menu-bar-quick-entry";
const ALL_SESSIONS: &str = "menu-bar-all-sessions";
const QUIT: &str = "menu-bar-quit";
/// The prefix of a Session's item; the Session id follows.
const SESSION: &str = "menu-bar-session:";
/// The Sessions a group lists; the rest open from the all-Sessions page.
const LISTED: usize = 8;
const TITLE_CHARS: usize = 40;
/// The most Sessions a report may carry in a group.
const REPORTED: usize = 200;

/// Lacus's mark as the app icon draws it, a character a cell: `#` the body,
/// `+` the sprout and the line under it, which the icon draws lighter; the
/// eyes are holes. Two pixels a cell fill the menu bar's 18 points at 2x.
const MARK: [&str; 18] = [
    "................+++++.....",
    "................+++++.....",
    "..............+++++.......",
    "..............+++++.......",
    "........####+++++##.......",
    "........####+++++##.......",
    "......#############.......",
    "......#############.......",
    "....#################.....",
    "....####...#####...##.....",
    "..######...#####...####...",
    "..######...#####...####...",
    ".########################.",
    ".########################.",
    "##########################",
    "##########################",
    "..........................",
    "..............+++++++++...",
];
/// The cells, as (row, column), of the "!" the mark wears while a Session
/// waits on the operator.
const ALERT: [(usize, usize); 12] = [
    (0, 2),
    (0, 3),
    (1, 2),
    (1, 3),
    (2, 2),
    (2, 3),
    (3, 2),
    (3, 3),
    (5, 2),
    (5, 3),
    (6, 2),
    (6, 3),
];
const CELL: usize = 2;
/// The opacity of the `+` cells: macOS draws a template image in the menu
/// bar's own colour, so a lighter part is a fainter one.
const FAINT: u8 = 140;

/// A Session as the page reports it.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reported {
    id: String,
    title: String,
    /// What a waiting Session waits on the operator for: an `approval`, an
    /// answer to a `question` or a `plan` review.
    #[serde(default)]
    waits_for: Option<String>,
}

/// A Session as the menu lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    id: String,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Status {
    waiting: Vec<Entry>,
    running: Vec<Entry>,
}

/// What the item last showed and the version of that state; `shown` is
/// `None` while it is not in the menu bar.
#[derive(Default)]
struct TrayState {
    version: u64,
    shown: Option<Status>,
    last_epoch: Option<String>,
    last_seq: u64,
}

#[derive(Default)]
pub struct MenuBar {
    state: Mutex<TrayState>,
    /// One tray icon mutation at a time, so a late show and a hide cannot
    /// interleave into a zombie icon.
    mutate: Mutex<()>,
}

/// Clears stale running/waiting session entries in the menu bar when the local
/// service restarts or stops unexpectedly, while keeping the icon itself if shown.
/// Runs off the caller's thread so invoking it from the macOS main thread
/// (e.g. `Service::restart`) can never deadlock against a worker holding `mutate`
/// while waiting on Tauri's main-thread tray APIs.
pub fn clear_local(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app.state::<Arc<Desktop>>().inner().clone();
        let _mutation = desktop.menu_bar.mutate.lock().unwrap();
        let empty = Status {
            waiting: Vec::new(),
            running: Vec::new(),
        };
        let version = {
            let mut state = desktop.menu_bar.state.lock().unwrap();
            if state.shown.is_none() || state.shown.as_ref() == Some(&empty) {
                return;
            }
            state.version = state.version.wrapping_add(1);
            state.shown = Some(empty.clone());
            state.version
        };
        let _ = show(&app, &empty, version);
    });
}

/// The main window reports whether the item shows and the Sessions it lists,
/// most recent first.
#[tauri::command]
pub async fn menu_bar_status(
    app: AppHandle,
    window: WebviewWindow,
    shown: bool,
    waiting: Vec<Reported>,
    running: Vec<Reported>,
    epoch: Option<String>,
    seq: Option<u64>,
) -> Result<(), String> {
    if window.label() != window::MAIN || !in_local_workspace(&app, &window)? {
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app.state::<Arc<Desktop>>().inner().clone();
        let _mutation = desktop.menu_bar.mutate.lock().unwrap();
        // Re-check after acquiring `mutate` so a report sent before a restart
        // cannot repopulate stale entries after `clear_local` ran.
        if desktop.service.workspace().is_none() || !in_local_workspace(&app, &window)? {
            return Ok(());
        }
        {
            let mut state = desktop.menu_bar.state.lock().unwrap();
            if let (Some(epoch), Some(seq)) = (epoch.as_ref(), seq) {
                if state.last_epoch.as_ref() == Some(epoch) {
                    if seq <= state.last_seq {
                        return Ok(());
                    }
                    state.last_seq = seq;
                } else {
                    state.last_epoch = Some(epoch.clone());
                    state.last_seq = seq;
                }
            }
        }
        if !shown {
            {
                let mut state = desktop.menu_bar.state.lock().unwrap();
                state.version = state.version.wrapping_add(1);
                state.shown = None;
            }
            let _ = app.remove_tray_by_id(ID);
            return Ok(());
        }
        let status = Status {
            waiting: entries(waiting),
            running: entries(running),
        };
        let version = {
            let mut state = desktop.menu_bar.state.lock().unwrap();
            if state.shown.as_ref() == Some(&status) {
                return Ok(());
            }
            state.version = state.version.wrapping_add(1);
            state.shown = Some(status.clone());
            state.version
        };
        if let Err(error) = show(&app, &status, version) {
            // The next report tries again unless a newer state superseded this one.
            let mut state = desktop.menu_bar.state.lock().unwrap();
            if state.version == version {
                state.version = state.version.wrapping_add(1);
                state.shown = None;
            }
            return Err(error.to_string());
        }
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The reported Sessions with a well-formed id, each a line fit for a menu:
/// its title, and what it waits for.
fn entries(reported: Vec<Reported>) -> Vec<Entry> {
    reported
        .into_iter()
        .filter(|entry| is_session_id(&entry.id))
        .take(REPORTED)
        .map(|entry| {
            let waits_for = match entry.waits_for.as_deref() {
                Some("approval") => " · 等你批准",
                Some("question") => " · 等你回答",
                Some("plan") => " · 等你审阅计划",
                _ => "",
            };
            Entry {
                text: format!("{}{waits_for}", title(&entry.title)),
                id: entry.id,
            }
        })
        .collect()
}

/// One line of at most `TITLE_CHARS` characters; macOS menus drop a single
/// `&`, which doubling keeps.
fn title(text: &str) -> String {
    let line = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    let mut shown: String = line.chars().take(TITLE_CHARS).collect();
    if line.chars().count() > TITLE_CHARS {
        shown.push('…');
    }
    if shown.is_empty() {
        shown.push_str("未命名会话");
    }
    shown.replace('&', "&&")
}

/// Draws the menu again with what it last showed, as when the quick entry
/// shortcut it names changes.
pub fn refresh(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app.state::<Arc<Desktop>>().inner().clone();
        let _mutation = desktop.menu_bar.mutate.lock().unwrap();
        let (version, status) = {
            let state = desktop.menu_bar.state.lock().unwrap();
            (state.version, state.shown.clone())
        };
        if let Some(status) = status {
            let _ = show(&app, &status, version);
        }
    });
}

fn active(app: &AppHandle, version: u64) -> bool {
    let desktop = app.state::<Arc<Desktop>>();
    let state = desktop.menu_bar.state.lock().unwrap();
    state.version == version && state.shown.is_some()
}

fn show(app: &AppHandle, status: &Status, version: u64) -> tauri::Result<()> {
    if !active(app, version) {
        return Ok(());
    }
    let menu = menu(app, status)?;
    let count = status.waiting.len() + status.running.len();
    let label = (count > 0).then(|| count.to_string());
    let icon = mark(!status.waiting.is_empty());
    let tooltip = tooltip(status);
    if let Some(tray) = app.tray_by_id(ID) {
        tray.set_icon(Some(icon))?;
        tray.set_title(label)?;
        tray.set_tooltip(Some(tooltip))?;
        tray.set_menu(Some(menu))?;
        if !active(app, version) {
            let _ = app.remove_tray_by_id(ID);
        }
        return Ok(());
    }
    if !active(app, version) {
        return Ok(());
    }
    let mut builder = TrayIconBuilder::with_id(ID)
        .icon(icon)
        .icon_as_template(true)
        .tooltip(tooltip)
        .menu(&menu)
        .show_menu_on_left_click(true);
    if let Some(label) = label {
        builder = builder.title(label);
    }
    builder.build(app)?;
    if !active(app, version) {
        let _ = app.remove_tray_by_id(ID);
    }
    Ok(())
}

fn tooltip(status: &Status) -> String {
    match (status.waiting.len(), status.running.len()) {
        (0, 0) => "Lacus".into(),
        (0, running) => format!("Lacus：{running} 个会话正在运行"),
        (waiting, 0) => format!("Lacus：{waiting} 个会话等你处理"),
        (waiting, running) => {
            format!("Lacus：{waiting} 个会话等你处理，{running} 个正在运行")
        }
    }
}

fn menu(app: &AppHandle, status: &Status) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::new(app)?;
    let note = |text: &str| MenuItem::new(app, text, false, None::<&str>);
    let item = |id: &str, text: &str| MenuItem::with_id(app, id, text, true, None::<&str>);
    let mut more = false;
    for (heading, group) in [("等你处理", &status.waiting), ("正在运行", &status.running)] {
        if group.is_empty() {
            continue;
        }
        if !menu.items()?.is_empty() {
            menu.append(&PredefinedMenuItem::separator(app)?)?;
        }
        menu.append(&note(&format!("{heading} {}", group.len()))?)?;
        for entry in group.iter().take(LISTED) {
            menu.append(&item(&format!("{SESSION}{}", entry.id), &entry.text)?)?;
        }
        more |= group.len() > LISTED;
    }
    if menu.items()?.is_empty() {
        menu.append(&note("没有正在进行的会话")?)?;
    }
    if more {
        menu.append(&item(ALL_SESSIONS, "全部会话…")?)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    // The shortcut shows beside the item, so the menu teaches it.
    let shortcut = app.state::<Arc<Desktop>>().quick.accelerator();
    let quick_entry = MenuItem::with_id(app, QUICK_ENTRY, "快速派活…", true, shortcut.as_deref())
        .or_else(|_| item(QUICK_ENTRY, "快速派活…"))?;
    menu.append(&quick_entry)?;
    menu.append(&item(NEW_SESSION, "新建会话")?)?;
    menu.append(&item(OPEN, "打开 Lacus")?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&item(QUIT, "退出 Lacus")?)?;
    Ok(menu)
}

/// The mark, black on transparent: the menu bar draws a template image in
/// its own colour, light or dark.
fn mark(alert: bool) -> Image<'static> {
    let width = MARK[0].len() * CELL;
    let height = MARK.len() * CELL;
    let mut rgba = vec![0u8; width * height * 4];
    for (row, line) in MARK.iter().enumerate() {
        for (column, cell) in line.bytes().enumerate() {
            let alpha = if alert && ALERT.contains(&(row, column)) {
                255
            } else {
                match cell {
                    b'#' => 255,
                    b'+' => FAINT,
                    _ => continue,
                }
            };
            for y in row * CELL..(row + 1) * CELL {
                for x in column * CELL..(column + 1) * CELL {
                    rgba[(y * width + x) * 4 + 3] = alpha;
                }
            }
        }
    }
    Image::new_owned(rgba, width as u32, height as u32)
}

/// Carries out a click on one of the item's menu entries; other menu events
/// are left alone.
pub fn handle(app: &AppHandle, id: &str) {
    match id {
        OPEN => window::show(app),
        NEW_SESSION => window::main_page_command(app, "newSession"),
        QUICK_ENTRY => {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || quick::toggle(&app));
        }
        ALL_SESSIONS => navigate(app, "/sessions"),
        QUIT => quit::request(app, quit::Stop::Quit),
        _ => {
            if let Some(session) = id.strip_prefix(SESSION) {
                open_session(app, session);
            }
        }
    }
}

/// Brings forward the window the Session is open in, or shows it in the
/// main window.
pub(crate) fn open_session(app: &AppHandle, session: &str) {
    if let Some(own) = app.get_webview_window(&format!("{}{session}", window::SESSION_PREFIX)) {
        let _ = own.unminimize();
        let _ = own.show();
        let _ = own.set_focus();
        window::activate_app();
        return;
    }
    navigate(app, &format!("/chat/{session}"));
}

/// Shows the main window on one of the page's own routes.
fn navigate(app: &AppHandle, path: &str) {
    window::show(app);
    if let Some(main) = app.get_webview_window(window::MAIN)
        && let Ok(detail) = serde_json::to_string(path)
    {
        let _ = main.eval(format!(
            "window.dispatchEvent(new CustomEvent(\"lacus:navigate\", {{ detail: {detail} }}))"
        ));
    }
}
