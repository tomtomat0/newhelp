//! The supporter's program: the MCP server for an AI agent, an interactive
//! PowerShell or bash, and the commands for the supporter's setup.

mod cli;

fn main() -> std::process::ExitCode {
    #[cfg(not(windows))]
    supporter::desktop::adopt();
    supporter::windows_ui::init();
    cli::main()
}
