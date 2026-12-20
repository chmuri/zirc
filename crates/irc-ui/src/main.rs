//! Binary entrypoint for the `zirc` IRCv3 desktop client.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use irc_core::EventBatch;
use irc_ui::bridge::UiBridge;
use irc_ui::{CliAction, HeadlessHost, parse_cli_args};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_cli_args(&args) {
        Ok(CliAction::ShowVersion) => {
            println!("zirc {VERSION}");
            ExitCode::SUCCESS
        }
        Ok(CliAction::ShowHelp) => {
            println!(
                "zirc {VERSION} — Modern, zero-bloat IRCv3 client\n\n\
                 Usage:\n  zirc [OPTIONS]\n\n\
                 Options:\n  -h, --help            Print this help message\n  \
                 -V, --version         Print version information\n  \
                 --headless-smoke      Run offline initialization smoke check"
            );
            ExitCode::SUCCESS
        }
        Ok(CliAction::HeadlessSmoke) => {
            let mut bridge = UiBridge::new(HeadlessHost::default());
            match bridge.dispatch_batch(&EventBatch::default()) {
                Ok(bytes) => {
                    println!(
                        "zirc {VERSION}: headless smoke check passed ({} batch dispatched, {bytes} bytes JSON)",
                        bridge.dispatched_count()
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("zirc headless smoke error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(CliAction::LaunchGui) => {
            #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
            {
                match irc_ui::platform::desktop::run() {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(err) => {
                        eprintln!("zirc: {err}");
                        ExitCode::FAILURE
                    }
                }
            }
            #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
            {
                eprintln!("zirc: native desktop window is not supported on this platform");
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("error: {err}\nRun `zirc --help` for usage.");
            ExitCode::FAILURE
        }
    }
}
