use std::{
    fmt,
    fs::{File, OpenOptions},
    io::Write as _,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

fn debug_log_path() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let build_directory = executable.ancestors().find(|path| {
        path.file_name()
            .is_some_and(|name| name == "debug" || name == "release")
    })?;
    Some(build_directory.join("cursor-tab-debug.log"))
}

pub(crate) fn write_cursor_tab_debug(arguments: fmt::Arguments<'_>) {
    // Synchronous file IO runs on the foreground thread (including every
    // `suggest` call), so only pay for it when debug logging is requested.
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    static DEBUG_LOG: OnceLock<Option<Mutex<File>>> = OnceLock::new();
    let Some(file) = DEBUG_LOG
        .get_or_init(|| {
            let path = debug_log_path()?;
            let file = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(path)
                .ok()?;
            Some(Mutex::new(file))
        })
        .as_ref()
    else {
        return;
    };
    let Ok(mut file) = file.lock() else {
        return;
    };
    if let Err(error) = writeln!(file, "{arguments}") {
        log::error!("failed to write Cursor Tab debug log: {error}");
    }
}
