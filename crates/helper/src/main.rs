//! helper.exe, the program of the PC that gets help.

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    std::process::exit(nh_helper::run());
}
