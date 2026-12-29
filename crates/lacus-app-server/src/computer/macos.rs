//! The macOS side of the `computer` tool: the Accessibility API reads
//! windows, elements and menus and presses them; Core Graphics lists the
//! windows on screen and posts key, mouse and scroll events; `/usr/bin/open`
//! launches apps and `/usr/sbin/screencapture` captures a window.

use super::{AppInfo, Direction, ElementInfo, SystemPermission, Window};
use core_foundation::{
    array::{CFArray, CFArrayRef},
    base::{CFType, CFTypeID, CFTypeRef, TCFType},
    boolean::CFBoolean,
    bundle::CFBundle,
    dictionary::{CFDictionary, CFDictionaryRef},
    number::CFNumber,
    string::{CFString, CFStringRef},
    url::CFURL,
};
use lacus_agent_capabilities::images::TOOL_IMAGE_BASE64_BYTES;
use std::{
    ffi::{OsStr, c_void},
    io::Read,
    os::{
        raw::c_ulong,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

type AxError = i32;
const AX_SUCCESS: AxError = 0;
const AX_INVALID_ELEMENT: AxError = -25202;
const AX_CANNOT_COMPLETE: AxError = -25204;
const AX_ACTION_UNSUPPORTED: AxError = -25206;
const AX_VALUE_POINT: u32 = 1;
const AX_VALUE_SIZE: u32 = 2;
const AX_VALUE_ERROR: u32 = 5;

const WINDOWS_ON_SCREEN: u32 = 1 | 1 << 4;
const SOURCE_PRIVATE: i32 = -1;
const SOURCE_HID: i32 = 1;
const HID_TAP: u32 = 0;
const MOUSE_DOWN: u32 = 1;
const MOUSE_UP: u32 = 2;
const MOUSE_MOVED: u32 = 5;
const LEFT_BUTTON: u32 = 0;
const CLICK_STATE: u32 = 1;
const SCROLL_LINES: u32 = 1;
const COMMAND: u64 = 0x0010_0000;
const SHIFT: u64 = 0x0002_0000;
const OPTION: u64 = 0x0008_0000;
const CONTROL: u64 = 0x0004_0000;
const FUNCTION: u64 = 0x0080_0000;
const RETURN: u16 = 0x24;
const TAB: u16 = 0x30;

const MAX_ELEMENTS: usize = 300;
const MAX_VISITED: usize = 5000;
const MAX_DEPTH: usize = 40;
const WALK_TIME: Duration = Duration::from_secs(8);
const OPEN_TIME: Duration = Duration::from_secs(10);
const OPEN_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const STDERR_LIMIT: usize = 64 * 1024;
const ANSWER_TIME: f32 = 2.0;
const GONE: &str = "It is gone; take a new snapshot.";

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    safe fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    safe fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    safe fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AxError;
    fn AXUIElementCopyMultipleAttributeValues(
        element: CFTypeRef,
        attributes: CFArrayRef,
        options: u32,
        values: *mut CFArrayRef,
    ) -> AxError;
    fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AxError;
    fn AXUIElementPerformAction(element: CFTypeRef, action: CFStringRef) -> AxError;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, seconds: f32) -> AxError;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> AxError;
    safe fn AXValueGetTypeID() -> CFTypeID;
    fn AXValueGetType(value: CFTypeRef) -> u32;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    safe fn CGPreflightScreenCaptureAccess() -> bool;
    safe fn CGRequestScreenCaptureAccess() -> bool;
    safe fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFArrayRef;
    safe fn CGEventSourceCreate(state: i32) -> CFTypeRef;
    fn CGEventCreateKeyboardEvent(source: CFTypeRef, key: u16, down: bool) -> CFTypeRef;
    fn CGEventKeyboardSetUnicodeString(event: CFTypeRef, length: c_ulong, string: *const u16);
    fn CGEventSetFlags(event: CFTypeRef, flags: u64);
    fn CGEventPostToPid(pid: i32, event: CFTypeRef);
    fn CGEventPost(tap: u32, event: CFTypeRef);
    fn CGEventCreateMouseEvent(source: CFTypeRef, kind: u32, at: CGPoint, button: u32)
    -> CFTypeRef;
    fn CGEventSetIntegerValueField(event: CFTypeRef, field: u32, value: i64);
    fn CGEventCreateScrollWheelEvent2(
        source: CFTypeRef,
        units: u32,
        count: u32,
        vertical: i32,
        horizontal: i32,
        unused: i32,
    ) -> CFTypeRef;
    fn CGEventSetLocation(event: CFTypeRef, at: CGPoint);
}

pub(super) const SUPPORTED: bool = true;

/// An accessibility element of an app, from a window list.
pub(super) struct Element(CFType);
// SAFETY: accessibility elements are immutable Core Foundation objects, and
// the Accessibility API takes them on any thread.
unsafe impl Send for Element {}
// SAFETY: as for `Send`; the element is never mutated through a shared reference.
unsafe impl Sync for Element {}

pub(super) fn accessibility() -> bool {
    AXIsProcessTrusted()
}

pub fn probe_screen_recording_in_process() -> bool {
    CGPreflightScreenCaptureAccess()
}

pub(super) fn screen_recording_cached() -> bool {
    CGPreflightScreenCaptureAccess()
}

pub(super) fn screen_recording() -> bool {
    if screen_recording_cached() {
        return true;
    }
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let child = Command::new(executable)
        .arg("--probe-screen-recording")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    child.is_ok_and(|child| {
        wait_with_timeout(child, PROBE_TIMEOUT).is_some_and(|status| status.success())
    })
}

/// Asks macOS for `permission`, which adds this app to the list in System
/// Settings, and opens that list.
pub(super) fn request(permission: SystemPermission) {
    let pane = match permission {
        SystemPermission::Accessibility => {
            // SAFETY: a constant string the framework defines.
            let prompt = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
            let options = CFDictionary::from_CFType_pairs(&[(prompt, CFBoolean::true_value())]);
            // SAFETY: `options` is a valid dictionary for the call's duration.
            unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
            "Privacy_Accessibility"
        }
        SystemPermission::ScreenRecording => {
            CGRequestScreenCaptureAccess();
            "Privacy_ScreenCapture"
        }
    };
    if let Ok(child) = Command::new("/usr/bin/open")
        .arg(format!(
            "x-apple.systempreferences:com.apple.preference.security?{pane}"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        let _ = wait_with_timeout(child, OPEN_COMMAND_TIMEOUT);
    }
}

/// The apps with a normal window on screen, front to back, except the
/// processes that run Lacus.
pub(super) fn running_apps() -> Vec<AppInfo> {
    let front = front_pid();
    let lacus = lacus_bundles();
    let mut seen = Vec::new();
    let mut apps = Vec::new();
    for window in screen_windows() {
        if window.layer != 0
            || window.alpha <= 0.0
            || window.bounds.2 < 2.0
            || window.bounds.3 < 2.0
        {
            continue;
        }
        if seen.contains(&window.pid) {
            continue;
        }
        seen.push(window.pid);
        let Some((bundle_id, name)) = bundle_of(window.pid).and_then(|path| bundle_info(&path))
        else {
            continue;
        };
        if lacus.contains(&bundle_id) {
            continue;
        }
        apps.push(AppInfo {
            pid: Some(window.pid),
            name: if window.owner.is_empty() {
                name
            } else {
                window.owner
            },
            bundle_id,
            front: front == Some(window.pid),
        });
    }
    apps
}

/// The installed app whose file name (without `.app`) or bundle id is
/// `query`, compared without case, in the usual applications folders.
pub(super) fn installed_app(query: &str) -> Option<AppInfo> {
    let query = query.to_lowercase();
    let query = query.strip_suffix(".app").unwrap_or(&query);
    let by_id = query.contains('.') && !query.contains(' ');
    let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Applications"));
    let folders = [
        "/Applications",
        "/Applications/Utilities",
        "/System/Applications",
        "/System/Applications/Utilities",
    ]
    .into_iter()
    .map(PathBuf::from)
    .chain(home);
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.extension().is_none_or(|extension| extension != "app") {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if stem != query && !by_id {
                continue;
            }
            let Some((bundle_id, name)) = bundle_info(&path) else {
                continue;
            };
            if stem == query || bundle_id.to_lowercase() == query {
                return Some(AppInfo {
                    pid: None,
                    name,
                    bundle_id,
                    front: false,
                });
            }
        }
    }
    None
}

/// The bundle ids of the apps that run Lacus: the apps of this process and
/// its parent processes, and each running app whose bundle holds this
/// process's executable. The desktop app's daemon runs the bundled copy
/// directly and may outlive its parent; a CLI daemon may run a hard link to
/// that copy.
pub(super) fn lacus_bundles() -> Vec<String> {
    let mut bundles = Vec::new();
    let mut add = |bundle: &Path| {
        if let Some((bundle_id, _)) = bundle_info(bundle)
            && !bundles.contains(&bundle_id)
        {
            bundles.push(bundle_id);
        }
    };
    let mut pid = std::process::id() as i32;
    for _ in 0..32 {
        if let Some(bundle) = bundle_of(pid) {
            add(&bundle);
        }
        match parent(pid) {
            Some(next) if next > 1 && next != pid => pid = next,
            _ => break,
        }
    }
    if let Ok(this) = std::env::current_exe().and_then(std::fs::metadata) {
        let mut checked = Vec::new();
        for pid in all_pids() {
            let Some(bundle) = bundle_of(pid) else {
                continue;
            };
            if bundle.starts_with("/System") || checked.contains(&bundle) {
                continue;
            }
            if holds(&bundle, &this) {
                add(&bundle);
            }
            checked.push(bundle);
        }
    }
    bundles
}

/// Whether the bundle's `Contents/MacOS` holds the file `this`.
fn holds(bundle: &Path, this: &std::fs::Metadata) -> bool {
    let Ok(entries) = std::fs::read_dir(bundle.join("Contents/MacOS")) else {
        return false;
    };
    entries.flatten().any(|entry| {
        std::fs::metadata(entry.path())
            .is_ok_and(|file| file.dev() == this.dev() && file.ino() == this.ino())
    })
}

/// Launches the app or brings it to the front, and waits for a window.
pub(super) fn open(app: &AppInfo) -> Result<AppInfo, String> {
    let child = Command::new("/usr/bin/open")
        .arg("-b")
        .arg(&app.bundle_id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not run /usr/bin/open: {error}."))?;
    let status = wait_with_timeout(child, OPEN_COMMAND_TIMEOUT)
        .ok_or_else(|| format!("macOS did not open {} in time.", app.name))?;
    if !status.success() {
        return Err(format!("macOS could not open {}.", app.name));
    }
    let deadline = Instant::now() + OPEN_TIME;
    loop {
        if let Some(running) = running_apps()
            .into_iter()
            .find(|running| running.bundle_id == app.bundle_id)
        {
            return Ok(running);
        }
        if Instant::now() > deadline {
            return Err(format!("{} showed no window within 10 seconds.", app.name));
        }
        sleep(Duration::from_millis(200));
    }
}

/// The app's focused window, else its main or first window, with its
/// visible elements.
pub(super) fn window(app: &AppInfo) -> Result<Window, String> {
    let pid = app
        .pid
        .ok_or_else(|| format!("{} is not running. Use action open first.", app.name))?;
    if let Some(system) = created(AXUIElementCreateSystemWide()) {
        // SAFETY: `system` is the system-wide accessibility element.
        unsafe { AXUIElementSetMessagingTimeout(system.as_CFTypeRef(), ANSWER_TIME) };
    }
    let application = created(AXUIElementCreateApplication(pid))
        .ok_or_else(|| format!("Cannot reach {} through accessibility.", app.name))?;
    let window = attribute(&application, "AXFocusedWindow")
        .or_else(|_| attribute(&application, "AXMainWindow"))
        .ok()
        .or_else(|| children(&application, "AXWindows").into_iter().next())
        .ok_or_else(|| {
            format!(
                "{} has no open window. Use action open to bring one up.",
                app.name
            )
        })?;
    let origin = attribute(&window, "AXPosition")
        .ok()
        .and_then(|value| point(&value));
    let size = attribute(&window, "AXSize")
        .ok()
        .and_then(|value| size(&value));
    let (Some(origin), Some(size)) = (origin, size) else {
        return Err(format!("{} does not report its window's frame.", app.name));
    };
    let title = attribute(&window, "AXTitle")
        .ok()
        .and_then(|value| text(&value))
        .unwrap_or_default();
    let mut walk = Walk {
        names: CFArray::from_CFTypes(&ATTRIBUTES.map(CFString::new)),
        origin,
        size,
        deadline: Instant::now() + WALK_TIME,
        visited: 0,
        listed: Vec::new(),
        cut: false,
    };
    walk.visit(&window, 0);
    Ok(Window {
        app: app.clone(),
        title,
        origin: (origin.x, origin.y),
        size: (size.width, size.height),
        id: window_id(pid, origin, size),
        elements: walk.listed,
        cut: walk.cut,
    })
}

/// The window as JPEG, scaled so one pixel is one window point.
pub(super) fn screenshot(window: &Window) -> Result<Vec<u8>, String> {
    use std::os::unix::fs::DirBuilderExt;
    let id = window
        .id
        .ok_or("macOS does not list this window on screen.")?;
    let directory = std::env::temp_dir().join(format!(
        "lacus-computer-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .map_err(|error| format!("Could not create private screenshot temp directory: {error}"))?;
    let guard = TempDir(directory.clone());
    let raw = directory.join("raw.png");
    let jpeg = directory.join("scaled.jpg");
    let captured = capture(id, &raw, &jpeg, window.size.0);
    drop(guard);
    captured
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn press(element: &Element) -> Result<(), String> {
    match perform(&element.0, "AXPress") {
        AX_SUCCESS | AX_CANNOT_COMPLETE => Ok(()),
        AX_INVALID_ELEMENT => Err(GONE.into()),
        AX_ACTION_UNSUPPORTED => {
            Err("It cannot be pressed; use action click on it instead.".into())
        }
        error => Err(format!(
            "The app refused the press (accessibility error {error})."
        )),
    }
}

pub(super) fn focus(element: &Element) -> Result<(), String> {
    match set(
        &element.0,
        "AXFocused",
        &CFBoolean::true_value().as_CFType(),
    ) {
        AX_SUCCESS => Ok(()),
        AX_INVALID_ELEMENT => Err(GONE.into()),
        _ => {
            Err("It cannot take keyboard focus; click it first, then type without element.".into())
        }
    }
}

/// Clicks `count` times at `point` in window points.
pub(super) fn click(window: &Window, point: (f64, f64), count: u8) -> Result<(), String> {
    let at = screen_point(window, point)?;
    activate(&window.app)?;
    uncovered(window, at)?;
    let source = event_source(SOURCE_HID)?;
    post(&mouse(&source, MOUSE_MOVED, at)?);
    for click in 1..=i64::from(count) {
        for kind in [MOUSE_DOWN, MOUSE_UP] {
            let event = mouse(&source, kind, at)?;
            // SAFETY: `event` is a mouse event this function created.
            unsafe { CGEventSetIntegerValueField(event.as_CFTypeRef(), CLICK_STATE, click) };
            post(&event);
        }
        sleep(Duration::from_millis(40));
    }
    Ok(())
}

/// Types `text` as key events to the app's process, `\n` as Return and `\t`
/// as Tab.
pub(super) fn type_text(
    app: &AppInfo,
    text: &str,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(), String> {
    let pid = activate(app)?;
    let source = event_source(SOURCE_PRIVATE)?;
    for character in text.chars() {
        if cancel.is_cancelled() {
            return Err("Typing cancelled.".into());
        }
        match character {
            '\r' => continue,
            '\n' => press_key(&source, pid, RETURN, 0)?,
            '\t' => press_key(&source, pid, TAB, 0)?,
            _ => {
                let mut buffer = [0u16; 2];
                let units = character.encode_utf16(&mut buffer);
                for down in [true, false] {
                    let event = keyboard(&source, 0, down)?;
                    // SAFETY: `event` is a key event this function created and
                    // `units` outlives the call.
                    unsafe {
                        CGEventKeyboardSetUnicodeString(
                            event.as_CFTypeRef(),
                            units.len() as c_ulong,
                            units.as_ptr(),
                        );
                        CGEventSetFlags(event.as_CFTypeRef(), 0);
                        CGEventPostToPid(pid, event.as_CFTypeRef());
                    }
                }
            }
        }
        sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// Presses a key with modifiers, such as `cmd+shift+z`, to the app's process.
pub(super) fn key(app: &AppInfo, keys: &str) -> Result<(), String> {
    let (code, flags) = parse_keys(keys)?;
    let pid = activate(app)?;
    press_key(&event_source(SOURCE_PRIVATE)?, pid, code, flags)
}

/// Presses the menu bar item at `path`, matching titles without case and
/// without a trailing ellipsis.
pub(super) fn menu(app: &AppInfo, path: &[String]) -> Result<(), String> {
    let pid = activate(app)?;
    let application = created(AXUIElementCreateApplication(pid))
        .ok_or_else(|| format!("Cannot reach {} through accessibility.", app.name))?;
    let mut current = attribute(&application, "AXMenuBar")
        .map_err(|_| format!("{} has no menu bar.", app.name))?;
    for (index, title) in path.iter().enumerate() {
        let items = menu_items(&current);
        let wanted = menu_title(title);
        let found = items.iter().find(|item| {
            attribute(item, "AXTitle")
                .ok()
                .and_then(|value| text(&value))
                .is_some_and(|candidate| menu_title(&candidate) == wanted)
        });
        let Some(found) = found else {
            let titles: Vec<String> = items
                .iter()
                .filter_map(|item| {
                    attribute(item, "AXTitle")
                        .ok()
                        .and_then(|value| text(&value))
                })
                .filter(|title| !title.trim().is_empty())
                .take(40)
                .collect();
            let place = if index == 0 {
                "the menu bar".to_owned()
            } else {
                path[..index].join(" > ")
            };
            return Err(format!(
                "No menu item {title:?} in {place}. Its items are: {}.",
                titles.join(", ")
            ));
        };
        current = found.clone();
    }
    let enabled = attribute(&current, "AXEnabled")
        .ok()
        .and_then(|value| value.downcast::<CFBoolean>())
        .is_none_or(bool::from);
    if !enabled {
        return Err(format!("The menu item {} is disabled.", path.join(" > ")));
    }
    match perform(&current, "AXPress") {
        AX_SUCCESS | AX_CANNOT_COMPLETE => Ok(()),
        error => Err(format!(
            "The app refused the menu item (accessibility error {error})."
        )),
    }
}

/// Scrolls `amount` lines at `point` in window points.
pub(super) fn scroll(
    window: &Window,
    point: (f64, f64),
    direction: Direction,
    amount: u32,
) -> Result<(), String> {
    let at = screen_point(window, point)?;
    activate(&window.app)?;
    uncovered(window, at)?;
    let source = event_source(SOURCE_HID)?;
    post(&mouse(&source, MOUSE_MOVED, at)?);
    let lines = amount.min(100) as i32;
    let (vertical, horizontal) = match direction {
        Direction::Up => (lines, 0),
        Direction::Down => (-lines, 0),
        Direction::Left => (0, lines),
        Direction::Right => (0, -lines),
    };
    // SAFETY: `source` is a valid event source.
    let event = created(unsafe {
        CGEventCreateScrollWheelEvent2(
            source.as_CFTypeRef(),
            SCROLL_LINES,
            2,
            vertical,
            horizontal,
            0,
        )
    })
    .ok_or("macOS refused to create a scroll event.")?;
    // SAFETY: `event` is a scroll event this function created.
    unsafe { CGEventSetLocation(event.as_CFTypeRef(), at) };
    post(&event);
    Ok(())
}

const ATTRIBUTES: [&str; 10] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXEnabled",
    "AXPosition",
    "AXSize",
    "AXChildren",
    "AXPlaceholderValue",
];
const ROLE: usize = 0;
const SUBROLE: usize = 1;
const TITLE: usize = 2;
const DESCRIPTION: usize = 3;
const VALUE: usize = 4;
const ENABLED: usize = 5;
const POSITION: usize = 6;
const SIZE: usize = 7;
const CHILDREN: usize = 8;
const PLACEHOLDER: usize = 9;

struct Walk {
    names: CFArray<CFString>,
    origin: CGPoint,
    size: CGSize,
    deadline: Instant,
    visited: usize,
    listed: Vec<(Element, ElementInfo)>,
    cut: bool,
}

impl Walk {
    fn visit(&mut self, element: &CFType, depth: usize) {
        if self.listed.len() >= MAX_ELEMENTS
            || self.visited >= MAX_VISITED
            || depth > MAX_DEPTH
            || Instant::now() > self.deadline
        {
            self.cut = true;
            return;
        }
        self.visited += 1;
        let Some(values) = attributes(element, &self.names) else {
            return;
        };
        if let Some(info) = self.describe(&values) {
            self.listed.push((Element(element.clone()), info));
        }
        if let Some(children) = values[CHILDREN]
            .as_ref()
            .and_then(|value| value.downcast::<CFArray>())
        {
            for child in children.get_all_values() {
                // SAFETY: the array holds accessibility elements and keeps them alive.
                let child = unsafe { CFType::wrap_under_get_rule(child) };
                self.visit(&child, depth + 1);
            }
        }
    }

    fn describe(&self, values: &[Option<CFType>]) -> Option<ElementInfo> {
        let words = |index: usize| {
            values[index]
                .as_ref()
                .and_then(text)
                .filter(|words| !words.trim().is_empty())
        };
        let role = words(ROLE)?;
        let subrole = words(SUBROLE);
        let name = role_name(&role, subrole.as_deref())?;
        let position = values[POSITION].as_ref().and_then(point)?;
        let size = values[SIZE].as_ref().and_then(size)?;
        if size.width < 1.0
            || size.height < 1.0
            || position.x + size.width <= self.origin.x
            || position.y + size.height <= self.origin.y
            || position.x >= self.origin.x + self.size.width
            || position.y >= self.origin.y + self.size.height
        {
            return None;
        }
        let titled = words(TITLE).or_else(|| words(DESCRIPTION));
        let (label, value) = match role.as_str() {
            "AXStaticText" => (words(VALUE).or(titled), None),
            _ => (
                titled.or_else(|| words(PLACEHOLDER)),
                if subrole.as_deref() == Some("AXSecureTextField") {
                    None
                } else {
                    values[VALUE]
                        .as_ref()
                        .and_then(|value| value_text(value, &role))
                },
            ),
        };
        if label.is_none() && matches!(role.as_str(), "AXStaticText" | "AXImage") {
            return None;
        }
        let enabled = values[ENABLED]
            .as_ref()
            .and_then(|value| value.downcast::<CFBoolean>())
            .is_none_or(bool::from);
        Some(ElementInfo {
            role: name,
            label: label.unwrap_or_default(),
            value,
            enabled,
            center: (
                position.x + size.width / 2.0 - self.origin.x,
                position.y + size.height / 2.0 - self.origin.y,
            ),
        })
    }
}

fn role_name(role: &str, subrole: Option<&str>) -> Option<&'static str> {
    Some(match (role, subrole) {
        ("AXTextField", Some("AXSecureTextField")) => "password field",
        ("AXTextField", Some("AXSearchField")) => "search field",
        ("AXTextField", _) => "text field",
        ("AXTextArea", _) => "text area",
        ("AXButton", _) => "button",
        ("AXCheckBox", Some("AXSwitch")) => "switch",
        ("AXCheckBox", _) => "checkbox",
        ("AXRadioButton", Some("AXTabButton")) => "tab",
        ("AXRadioButton", _) => "radio button",
        ("AXPopUpButton", _) => "pop-up button",
        ("AXMenuButton", _) => "menu button",
        ("AXComboBox", _) => "combo box",
        ("AXSlider", _) => "slider",
        ("AXIncrementor", _) => "stepper",
        ("AXLink", _) => "link",
        ("AXDisclosureTriangle", _) => "disclosure triangle",
        ("AXMenuItem", _) => "menu item",
        ("AXMenuBarItem", _) => "menu",
        ("AXColorWell", _) => "color well",
        ("AXDateField", _) => "date field",
        ("AXStaticText", _) => "text",
        ("AXImage", _) => "image",
        _ => return None,
    })
}

fn value_text(value: &CFType, role: &str) -> Option<String> {
    if let Some(words) = text(value) {
        return (!words.is_empty()).then_some(words);
    }
    if let Some(flag) = value.downcast::<CFBoolean>() {
        return Some(if bool::from(flag) { "on" } else { "off" }.into());
    }
    let number = value.downcast::<CFNumber>()?.to_f64()?;
    Some(match role {
        "AXCheckBox" | "AXRadioButton" => match number as i64 {
            0 => "off".into(),
            1 => "on".into(),
            _ => "mixed".into(),
        },
        _ if number.fract() == 0.0 => format!("{}", number as i64),
        _ => format!("{number}"),
    })
}

fn menu_items(element: &CFType) -> Vec<CFType> {
    let items = children(element, "AXChildren");
    let is_bar = attribute(element, "AXRole")
        .ok()
        .and_then(|value| text(&value))
        .is_some_and(|role| role == "AXMenuBar");
    if is_bar {
        items
    } else {
        items
            .first()
            .map(|menu| children(menu, "AXChildren"))
            .unwrap_or_default()
    }
}

fn menu_title(title: &str) -> String {
    title
        .trim()
        .trim_end_matches('…')
        .trim_end_matches("...")
        .trim()
        .to_lowercase()
}

/// Brings the app to the front and returns its process id.
fn activate(app: &AppInfo) -> Result<i32, String> {
    let pid = app
        .pid
        .ok_or_else(|| format!("{} is not running. Use action open first.", app.name))?;
    if front_pid() == Some(pid) {
        return Ok(pid);
    }
    if let Some(application) = created(AXUIElementCreateApplication(pid)) {
        set(
            &application,
            "AXFrontmost",
            &CFBoolean::true_value().as_CFType(),
        );
    }
    sleep(Duration::from_millis(150));
    if front_pid() != Some(pid) {
        if let Ok(child) = Command::new("/usr/bin/open")
            .arg("-b")
            .arg(&app.bundle_id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = wait_with_timeout(child, OPEN_COMMAND_TIMEOUT);
        }
        sleep(Duration::from_millis(300));
    }
    if front_pid() == Some(pid) {
        Ok(pid)
    } else {
        Err(format!("{} did not come to the front.", app.name))
    }
}

fn front_pid() -> Option<i32> {
    let system = created(AXUIElementCreateSystemWide())?;
    let app = attribute(&system, "AXFocusedApplication").ok()?;
    let mut pid = 0;
    // SAFETY: `app` is an accessibility element and `pid` a valid out pointer.
    let error = unsafe { AXUIElementGetPid(app.as_CFTypeRef(), &mut pid) };
    (error == AX_SUCCESS).then_some(pid)
}

fn screen_point(window: &Window, (x, y): (f64, f64)) -> Result<CGPoint, String> {
    let (width, height) = window.size;
    if !(0.0..=width).contains(&x) || !(0.0..=height).contains(&y) {
        return Err(format!(
            "The point {x},{y} is outside the window, which is {}×{} points.",
            width.round(),
            height.round()
        ));
    }
    Ok(CGPoint {
        x: window.origin.0 + x,
        y: window.origin.1 + y,
    })
}

/// Fails unless the topmost window at `at` belongs to the app.
fn uncovered(window: &Window, at: CGPoint) -> Result<(), String> {
    let top = screen_windows().into_iter().find(|other| {
        let (x, y, width, height) = other.bounds;
        other.alpha > 0.0 && at.x >= x && at.x < x + width && at.y >= y && at.y < y + height
    });
    match top {
        Some(top) if Some(top.pid) == window.app.pid => Ok(()),
        Some(top) => Err(format!(
            "Another window ({}) covers that point.",
            if top.owner.is_empty() {
                "another app"
            } else {
                &top.owner
            }
        )),
        None => Err("No window is at that point; take a new snapshot.".into()),
    }
}

fn press_key(source: &CFType, pid: i32, code: u16, flags: u64) -> Result<(), String> {
    for down in [true, false] {
        let event = keyboard(source, code, down)?;
        // SAFETY: `event` is a key event this function created.
        unsafe {
            CGEventSetFlags(event.as_CFTypeRef(), flags);
            CGEventPostToPid(pid, event.as_CFTypeRef());
        }
    }
    sleep(Duration::from_millis(20));
    Ok(())
}

fn parse_keys(keys: &str) -> Result<(u16, u64), String> {
    let unknown = |name: &str| {
        format!(
            "Unknown key {name:?}. Use names such as return, tab, escape, delete, space, up, a, 1 or f5, joined with + to modifiers such as cmd+shift+z."
        )
    };
    let parts: Vec<String> = keys
        .split('+')
        .map(|part| part.trim().to_lowercase())
        .collect();
    let Some((key, modifiers)) = parts.split_last() else {
        return Err(unknown(keys));
    };
    let mut flags = 0;
    for modifier in modifiers {
        flags |= match modifier.as_str() {
            "cmd" | "command" => COMMAND,
            "shift" => SHIFT,
            "option" | "opt" | "alt" => OPTION,
            "ctrl" | "control" => CONTROL,
            "fn" => FUNCTION,
            other => return Err(unknown(other)),
        };
    }
    let code = key_code(key).ok_or_else(|| unknown(key))?;
    Ok((code, flags))
}

fn key_code(name: &str) -> Option<u16> {
    Some(match name {
        "a" => 0x00,
        "s" => 0x01,
        "d" => 0x02,
        "f" => 0x03,
        "h" => 0x04,
        "g" => 0x05,
        "z" => 0x06,
        "x" => 0x07,
        "c" => 0x08,
        "v" => 0x09,
        "b" => 0x0B,
        "q" => 0x0C,
        "w" => 0x0D,
        "e" => 0x0E,
        "r" => 0x0F,
        "y" => 0x10,
        "t" => 0x11,
        "1" => 0x12,
        "2" => 0x13,
        "3" => 0x14,
        "4" => 0x15,
        "6" => 0x16,
        "5" => 0x17,
        "=" => 0x18,
        "9" => 0x19,
        "7" => 0x1A,
        "-" => 0x1B,
        "8" => 0x1C,
        "0" => 0x1D,
        "]" => 0x1E,
        "o" => 0x1F,
        "u" => 0x20,
        "[" => 0x21,
        "i" => 0x22,
        "p" => 0x23,
        "return" | "enter" => RETURN,
        "l" => 0x25,
        "j" => 0x26,
        "'" => 0x27,
        "k" => 0x28,
        ";" => 0x29,
        "\\" => 0x2A,
        "," => 0x2B,
        "/" => 0x2C,
        "n" => 0x2D,
        "m" => 0x2E,
        "." => 0x2F,
        "tab" => TAB,
        "space" => 0x31,
        "`" => 0x32,
        "delete" | "backspace" => 0x33,
        "escape" | "esc" => 0x35,
        "f5" => 0x60,
        "f6" => 0x61,
        "f7" => 0x62,
        "f3" => 0x63,
        "f8" => 0x64,
        "f9" => 0x65,
        "f11" => 0x67,
        "f10" => 0x6D,
        "f12" => 0x6F,
        "home" => 0x73,
        "pageup" => 0x74,
        "forwarddelete" => 0x75,
        "f4" => 0x76,
        "end" => 0x77,
        "f2" => 0x78,
        "pagedown" => 0x79,
        "f1" => 0x7A,
        "left" => 0x7B,
        "right" => 0x7C,
        "down" => 0x7D,
        "up" => 0x7E,
        _ => return None,
    })
}

struct ScreenWindow {
    id: u32,
    pid: i32,
    owner: String,
    layer: i64,
    alpha: f64,
    bounds: (f64, f64, f64, f64),
}

/// The windows on screen, front to back.
fn screen_windows() -> Vec<ScreenWindow> {
    let Some(list) = created(CGWindowListCopyWindowInfo(WINDOWS_ON_SCREEN, 0).cast())
        .and_then(|list| list.downcast::<CFArray>())
    else {
        return Vec::new();
    };
    list.get_all_values()
        .into_iter()
        .filter_map(|item| {
            // SAFETY: the array holds window dictionaries and keeps them alive.
            let info = unsafe { CFType::wrap_under_get_rule(item) }.downcast::<CFDictionary>()?;
            let number = |dictionary: &CFDictionary, key: &str| {
                entry(dictionary, key)?.downcast::<CFNumber>()?.to_f64()
            };
            let bounds = entry(&info, "kCGWindowBounds")?.downcast::<CFDictionary>()?;
            Some(ScreenWindow {
                id: number(&info, "kCGWindowNumber")? as u32,
                pid: number(&info, "kCGWindowOwnerPID")? as i32,
                owner: entry(&info, "kCGWindowOwnerName")
                    .and_then(|value| text(&value))
                    .unwrap_or_default(),
                layer: number(&info, "kCGWindowLayer")? as i64,
                alpha: number(&info, "kCGWindowAlpha").unwrap_or(1.0),
                bounds: (
                    number(&bounds, "X")?,
                    number(&bounds, "Y")?,
                    number(&bounds, "Width")?,
                    number(&bounds, "Height")?,
                ),
            })
        })
        .collect()
}

fn window_id(pid: i32, origin: CGPoint, size: CGSize) -> Option<u32> {
    let windows: Vec<ScreenWindow> = screen_windows()
        .into_iter()
        .filter(|window| window.pid == pid && window.layer == 0)
        .collect();
    let close = |a: f64, b: f64| (a - b).abs() <= 2.0;
    windows
        .iter()
        .find(|window| {
            let (x, y, width, height) = window.bounds;
            close(x, origin.x)
                && close(y, origin.y)
                && close(width, size.width)
                && close(height, size.height)
        })
        .or(windows.first())
        .map(|window| window.id)
}

fn capture(id: u32, raw: &Path, jpeg: &Path, width: f64) -> Result<Vec<u8>, String> {
    run(Command::new("/usr/sbin/screencapture")
        .args(["-x", "-o", "-t", "png", "-l"])
        .arg(id.to_string())
        .arg(raw))?;
    for quality in ["70", "40"] {
        run(Command::new("/usr/bin/sips")
            .args(["-s", "format", "jpeg", "-s", "formatOptions", quality])
            .arg("--resampleWidth")
            .arg(format!("{}", width.round().max(1.0)))
            .arg(raw)
            .arg("--out")
            .arg(jpeg))?;
        let bytes =
            std::fs::read(jpeg).map_err(|error| format!("Cannot read the screenshot: {error}."))?;
        if (bytes.len().div_ceil(3) * 4) as u64 <= TOOL_IMAGE_BASE64_BYTES {
            return Ok(bytes);
        }
    }
    Err("The screenshot is too large to attach.".into())
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

/// Waits for `child` until `timeout`, killing and reaping it on expiry.
fn wait_with_timeout(
    mut child: std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn run(command: &mut Command) -> Result<(), String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("Cannot take the screenshot: {error}."))?;
    // Drain stderr while the command runs, keeping only a bounded head so a
    // chatty process cannot block on a full pipe or grow memory without limit.
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut stderr = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let room = STDERR_LIMIT.saturating_sub(stderr.len());
                        if room > 0 {
                            stderr.extend_from_slice(&chunk[..count.min(room)]);
                        }
                    }
                }
            }
            stderr
        })
    });
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    if let Some(reader) = stderr_reader {
                        let _ = reader.join();
                    }
                    return Err(format!(
                        "Cannot take the screenshot: timed out after {}s.",
                        COMMAND_TIMEOUT.as_secs()
                    ));
                }
                sleep(Duration::from_millis(10));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(reader) = stderr_reader {
                    let _ = reader.join();
                }
                return Err(format!("Cannot take the screenshot: {error}."));
            }
        }
    };
    let stderr = stderr_reader
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "Cannot take the screenshot: {}",
            String::from_utf8_lossy(&stderr).trim()
        ))
    }
}

fn executable(pid: i32) -> Option<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buffer` is writable for its whole length.
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    (length > 0).then(|| PathBuf::from(OsStr::from_bytes(&buffer[..length as usize])))
}

fn all_pids() -> Vec<i32> {
    // SAFETY: a null buffer asks only for the number of processes.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    let mut pids = vec![0i32; count as usize + 64];
    let bytes = (pids.len() * std::mem::size_of::<i32>()) as i32;
    // SAFETY: `pids` is writable for `bytes` bytes.
    let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(filled.max(0) as usize);
    pids.retain(|pid| *pid > 0);
    pids
}

fn bundle_of(pid: i32) -> Option<PathBuf> {
    bundle_of_executable(&executable(pid)?)
}

fn bundle_of_executable(executable: &Path) -> Option<PathBuf> {
    executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .map(Path::to_path_buf)
}

/// The bundle id and the display name of the app bundle at `path`.
fn bundle_info(path: &Path) -> Option<(String, String)> {
    let bundle = CFBundle::new(CFURL::from_path(path, true)?)?;
    let info = bundle.info_dictionary();
    let words = |key: &str| {
        info.find(CFString::new(key))
            .and_then(|value| value.downcast::<CFString>())
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty())
    };
    let bundle_id = words("CFBundleIdentifier")?;
    let name = words("CFBundleDisplayName")
        .or_else(|| words("CFBundleName"))
        .or_else(|| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })?;
    Some((bundle_id, name))
}

fn parent(pid: i32) -> Option<i32> {
    // SAFETY: `proc_bsdinfo` is plain data; zero is a valid value of each field.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` is writable for `size` bytes.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (read == size).then_some(info.pbi_ppid as i32)
}

/// Takes ownership of an object returned under the create rule.
fn created(reference: CFTypeRef) -> Option<CFType> {
    // SAFETY: `reference` is null or an object this process owns once.
    (!reference.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(reference) })
}

fn attribute(element: &CFType, name: &str) -> Result<CFType, AxError> {
    let name = CFString::new(name);
    let mut value: CFTypeRef = std::ptr::null();
    // SAFETY: `element` is an accessibility element and `value` receives an
    // owned object on success.
    let error = unsafe {
        AXUIElementCopyAttributeValue(
            element.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            &mut value,
        )
    };
    if error != AX_SUCCESS {
        return Err(error);
    }
    created(value).ok_or(error)
}

/// The values of `names`, `None` where the element has none.
fn attributes(element: &CFType, names: &CFArray<CFString>) -> Option<Vec<Option<CFType>>> {
    let mut values: CFArrayRef = std::ptr::null();
    // SAFETY: `element` is an accessibility element, `names` an array of
    // strings, and `values` receives an owned array on success.
    let error = unsafe {
        AXUIElementCopyMultipleAttributeValues(
            element.as_CFTypeRef(),
            names.as_concrete_TypeRef(),
            0,
            &mut values,
        )
    };
    if error != AX_SUCCESS || values.is_null() {
        return None;
    }
    // SAFETY: the call returned an owned array of values.
    let values = unsafe { CFArray::<CFType>::wrap_under_create_rule(values) };
    if values.len() != names.len() {
        return None;
    }
    let ax_value = AXValueGetTypeID();
    Some(
        values
            .iter()
            .map(|value| {
                let missing = value.type_of() == ax_value
                    // SAFETY: `value` is an AXValue.
                    && unsafe { AXValueGetType(value.as_CFTypeRef()) } == AX_VALUE_ERROR;
                (!missing).then(|| value.clone())
            })
            .collect(),
    )
}

fn children(element: &CFType, name: &str) -> Vec<CFType> {
    attribute(element, name)
        .ok()
        .and_then(|value| value.downcast::<CFArray>())
        .map(|array| {
            array
                .get_all_values()
                .into_iter()
                // SAFETY: the array holds accessibility elements and keeps them alive.
                .map(|child| unsafe { CFType::wrap_under_get_rule(child) })
                .collect()
        })
        .unwrap_or_default()
}

fn perform(element: &CFType, action: &str) -> AxError {
    let action = CFString::new(action);
    // SAFETY: `element` is an accessibility element.
    unsafe { AXUIElementPerformAction(element.as_CFTypeRef(), action.as_concrete_TypeRef()) }
}

fn set(element: &CFType, name: &str, value: &CFType) -> AxError {
    let name = CFString::new(name);
    // SAFETY: `element` is an accessibility element and `value` a valid object.
    unsafe {
        AXUIElementSetAttributeValue(
            element.as_CFTypeRef(),
            name.as_concrete_TypeRef(),
            value.as_CFTypeRef(),
        )
    }
}

fn entry(dictionary: &CFDictionary, key: &str) -> Option<CFType> {
    let key = CFString::new(key);
    dictionary
        .find(key.as_CFTypeRef())
        // SAFETY: the dictionary keeps its values alive.
        .map(|value| unsafe { CFType::wrap_under_get_rule(*value) })
}

fn text(value: &CFType) -> Option<String> {
    value.downcast::<CFString>().map(|value| value.to_string())
}

fn point(value: &CFType) -> Option<CGPoint> {
    let mut point = CGPoint::default();
    (value.type_of() == AXValueGetTypeID()
        // SAFETY: `value` is an AXValue and `point` matches its CGPoint type.
        && unsafe { AXValueGetValue(value.as_CFTypeRef(), AX_VALUE_POINT, (&mut point as *mut CGPoint).cast()) })
    .then_some(point)
}

fn size(value: &CFType) -> Option<CGSize> {
    let mut size = CGSize::default();
    (value.type_of() == AXValueGetTypeID()
        // SAFETY: `value` is an AXValue and `size` matches its CGSize type.
        && unsafe { AXValueGetValue(value.as_CFTypeRef(), AX_VALUE_SIZE, (&mut size as *mut CGSize).cast()) })
    .then_some(size)
}

fn event_source(state: i32) -> Result<CFType, String> {
    created(CGEventSourceCreate(state))
        .ok_or_else(|| "macOS refused to create input events.".into())
}

fn keyboard(source: &CFType, code: u16, down: bool) -> Result<CFType, String> {
    // SAFETY: `source` is a valid event source.
    created(unsafe { CGEventCreateKeyboardEvent(source.as_CFTypeRef(), code, down) })
        .ok_or_else(|| "macOS refused to create a key event.".into())
}

fn mouse(source: &CFType, kind: u32, at: CGPoint) -> Result<CFType, String> {
    // SAFETY: `source` is a valid event source.
    created(unsafe { CGEventCreateMouseEvent(source.as_CFTypeRef(), kind, at, LEFT_BUTTON) })
        .ok_or_else(|| "macOS refused to create a mouse event.".into())
}

fn post(event: &CFType) {
    // SAFETY: `event` is an event this module created.
    unsafe { CGEventPost(HID_TAP, event.as_CFTypeRef()) };
}
