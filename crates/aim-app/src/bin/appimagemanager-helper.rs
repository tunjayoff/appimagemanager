//! Minimal root helper started through PolicyKit.
//!
//! It accepts exactly `--manifest <path>` and nothing else, so an authorization for this
//! program can never be used to run other AppImage Manager commands as root.

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [flag, manifest] = args.as_slice() else {
        return usage();
    };
    if flag != "--manifest" {
        return usage();
    }
    match aim_core::privilege::execute_manifest_as_root(Path::new(manifest)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("appimagemanager-helper: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("Usage: appimagemanager-helper --manifest <path>");
    ExitCode::from(2)
}
