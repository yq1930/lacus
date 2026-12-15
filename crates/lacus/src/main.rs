//! One executable for the product: the terminal client, which starts this
//! same file as its App Server daemon with the hidden `app-server`
//! subcommand.

#![allow(linker_messages)]

/// The optional Lacus account service, injected at build time.
const LACUS_ACCOUNT_URL: Option<&str> = present(option_env!("LACUS_ACCOUNT_URL"));

/// CI exports an unset secret as an empty variable.
const fn present(value: Option<&'static str>) -> Option<&'static str> {
    match value {
        Some(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

/// The product's native plugins, added to the App Server before assembly.
fn install(builder: &mut lacus_agent_runtime::AgentBuilder) {
    lacus_session_title::install(builder);
    lacus_agent_scheduler::install(builder);
    lacus_goal::install(builder);
    lacus_repeat::install(builder);
    lacus_auto_review::install(builder);
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--probe-screen-recording") {
        std::process::exit(if lacus_app_server::computer_probe_screen_recording() {
            0
        } else {
            1
        });
    }
    #[cfg(target_os = "macos")]
    lacus_app_server::install_process_umask();
    #[cfg(target_os = "linux")]
    unsafe {
        unsafe extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        mallopt(-3, 64 * 1024);
        mallopt(-8, 1);
    }
    if std::env::args().nth(1).as_deref() == Some("app-server") {
        let provider = match LACUS_ACCOUNT_URL {
            Some(url) => match lacus_account::service_url(url) {
                Ok(base) => Some(lacus_account::row(base)),
                Err(error) => {
                    eprintln!("Error: LACUS_ACCOUNT_URL: {error}");
                    std::process::exit(1);
                }
            },
            None => None,
        };
        if let Err(error) =
            lacus_app_server::cli::process_entry(std::env::args().skip(2), provider, install)
        {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    std::process::exit(lacus_cli::run_cli());
}
