//! The `computer` tool outside macOS: the platform offers nothing, so
//! Sessions never offer the tool.

use super::{AppInfo, Direction, SystemPermission, Window};

pub(super) const SUPPORTED: bool = false;
const UNSUPPORTED: &str = "Computer use needs macOS.";

pub(super) enum Element {}

pub(super) fn accessibility() -> bool {
    false
}

pub(super) fn screen_recording_cached() -> bool {
    false
}

pub(super) fn screen_recording() -> bool {
    false
}

pub(super) fn request(_: SystemPermission) {}

pub(super) fn running_apps() -> Vec<AppInfo> {
    Vec::new()
}

pub(super) fn installed_app(_: &str) -> Option<AppInfo> {
    None
}

pub(super) fn lacus_bundles() -> Vec<String> {
    Vec::new()
}

pub(super) fn open(_: &AppInfo) -> Result<AppInfo, String> {
    Err(UNSUPPORTED.into())
}

pub(super) fn window(_: &AppInfo) -> Result<Window, String> {
    Err(UNSUPPORTED.into())
}

pub(super) fn screenshot(_: &Window) -> Result<Vec<u8>, String> {
    Err(UNSUPPORTED.into())
}

pub(super) fn press(element: &Element) -> Result<(), String> {
    match *element {}
}

pub(super) fn focus(element: &Element) -> Result<(), String> {
    match *element {}
}

pub(super) fn click(_: &Window, _: (f64, f64), _: u8) -> Result<(), String> {
    Err(UNSUPPORTED.into())
}

pub(super) fn type_text(
    _: &AppInfo,
    _: &str,
    _: &tokio_util::sync::CancellationToken,
) -> Result<(), String> {
    Err(UNSUPPORTED.into())
}

pub(super) fn key(_: &AppInfo, _: &str) -> Result<(), String> {
    Err(UNSUPPORTED.into())
}

pub(super) fn menu(_: &AppInfo, _: &[String]) -> Result<(), String> {
    Err(UNSUPPORTED.into())
}

pub(super) fn scroll(_: &Window, _: (f64, f64), _: Direction, _: u32) -> Result<(), String> {
    Err(UNSUPPORTED.into())
}
