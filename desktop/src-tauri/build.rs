fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "choose_workspace",
            "installed_apps",
            "keep_awake",
            "menu_bar_status",
            "notify_attention",
            "open_in_app",
            "open_session_window",
            "open_ssh_host",
            "open_workspace_path",
            "quick_entry_close",
            "quick_entry_ready",
            "quick_entry_shortcut",
            "quit_guard",
            "remove_ssh_host",
            "save_file",
            "save_ssh_host",
            "show_preview",
            "ssh_hosts",
            "workspace_boot_failed",
        ]),
    ))
    .expect("Cannot build desktop permissions");
}
