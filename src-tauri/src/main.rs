// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Launch the isolated media-editor child process before touching single-instance,
    // tray, clipboard watcher, or SQLite, so heavy FFmpeg work or a crash cannot
    // affect the running Kept instance.
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--media-editor"
            && let Some(manifest) = args.next()
        {
            kept_lib::run_media_editor(std::path::Path::new(&manifest));
            return;
        }
    }
    kept_lib::run();
}
