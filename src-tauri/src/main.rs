// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // One context for the whole process: `generate_context!` may only be expanded
    // once per crate, so both entry points are handed this one.
    let context = kept_lib::context();
    // Launch the isolated media-editor child process before touching single-instance,
    // tray, clipboard watcher, or SQLite, so heavy FFmpeg work or a crash cannot
    // affect the running Kept instance.
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--media-editor"
            && let Some(manifest) = args.next()
        {
            kept_lib::run_media_editor(std::path::Path::new(&manifest), context);
            return;
        }
        if arg == "--sticky-host"
            && let Some(manifest) = args.next()
        {
            kept_lib::run_sticky_host(std::path::Path::new(&manifest), context);
            return;
        }
    }
    kept_lib::run(context);
}
