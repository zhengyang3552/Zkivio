//! Host-bound headless CLI wrapper delegating to `kivio_remote::kivio_link::cli`.

use std::path::PathBuf;
use std::process::ExitCode;

pub use kivio_remote::kivio_link::cli::*;

#[cfg(test)]
fn install_hosts_for_test() {
    crate::host_wiring::install_all_hosts();
}

pub fn prepare_headless_up(
    opts: &UpOptions,
) -> Result<
    (
        PathBuf,
        super::ownership::ServerOwnershipGuard,
        crate::remote_web::types::RemoteWebConfig,
    ),
    (ExitCode, String),
> {
    #[cfg(test)]
    install_hosts_for_test();
    kivio_remote::kivio_link::cli::prepare_headless_up_with(opts, crate::app_data::app_data_dir)
}

pub fn run_headless_command(cmd: HeadlessCliCommand) -> ExitCode {
    #[cfg(test)]
    install_hosts_for_test();
    kivio_remote::kivio_link::cli::run_headless_command_with(
        cmd,
        crate::app_data::app_data_dir,
        crate::run_headless_daemon,
    )
}
