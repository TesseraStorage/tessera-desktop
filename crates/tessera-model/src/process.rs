//! Child processes. A release build on Windows has no console window, and a
//! helper such as ffmpeg must not open one either.

use std::ffi::OsStr;
use std::process::Command;

pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    hide(&mut command);
    command
}

pub fn tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    hide_tokio(&mut command);
    command
}

#[cfg(windows)]
fn hide(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn hide(command: &mut Command) {
    let _ = command;
}

#[cfg(windows)]
fn hide_tokio(command: &mut tokio::process::Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn hide_tokio(command: &mut tokio::process::Command) {
    let _ = command;
}
