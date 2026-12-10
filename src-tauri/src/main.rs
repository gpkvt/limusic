// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(target_os = "linux")]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() == Some(std::ffi::OsStr::new("--dlna-autonomous-worker")) {
            let (Some(root), Some(id)) = (args.next(), args.next()) else {
                std::process::exit(2);
            };
            let Ok(id) = id.into_string() else { std::process::exit(2) };
            if args.next().is_some() {
                std::process::exit(2);
            }
            if let Err(error) = app_lib::run_autonomous_worker(root.into(), id) {
                eprintln!("Autonomous DLNA: {error}");
                std::process::exit(1);
            }
            return;
        }
    }
    app_lib::run();
}
