#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: this is the binary entry point, before any worker threads start.
    unsafe { mercury_desktop::capture_launch_environment() };
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "eval") {
        return mercury_eval::run(std::env::args_os().skip(2));
    }
    mercury_desktop::run()
}
