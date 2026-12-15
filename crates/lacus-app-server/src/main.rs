fn main() {
    if std::env::args().nth(1).as_deref() == Some("--probe-screen-recording") {
        std::process::exit(if lacus_app_server::computer_probe_screen_recording() {
            0
        } else {
            1
        });
    }
    #[cfg(target_os = "macos")]
    lacus_agent_capabilities::workspace_tools::files::install_process_umask();
    #[cfg(target_os = "linux")]
    unsafe {
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        mallopt(-3, 64 * 1024);
        mallopt(-8, 1);
    }
    if let Err(error) = lacus_app_server::cli::process_entry(std::env::args().skip(1), None, |_| {})
    {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}
