//! dvf-app: the Tauri 2 shell of Duplicate Video Finder. It serves `ui\`, implements the
//! commands, events and protocols of `docs\api.md`, and keeps the scan session.

pub mod api;
pub mod commands;
pub mod crash;
pub mod migrate;
pub mod protocols;
pub mod state;
pub mod thumbs;

#[cfg(test)]
pub(crate) mod testutil;

use std::ffi::OsStr;
use std::sync::Arc;

use tauri::http::header;
use tauri::{Manager, RunEvent, WebviewWindowBuilder};
use tauri_plugin_window_state::{StateFlags, WindowExt};

use crate::state::{AppState, Paths, Shared, prepare_data_dir};

/// The window state that is saved: the size, the position and the maximised state.
fn window_flags() -> StateFlags {
    StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED
}

/// Whether a second start hands over to the running copy. Off when `DVF_DATA_DIR` is set
/// (not empty), so that the tests and a test run can run beside the user's copy.
pub fn single_instance_enabled(dvf_data_dir: Option<&OsStr>) -> bool {
    dvf_data_dir.is_none_or(|d| d.is_empty())
}

/// Starts the app: the data folder, the settings, ffmpeg, the protocols and the window.
pub fn run() {
    // First: the data folder migration runs before any file in it is opened and before the
    // WebView (which keeps its profile in `EBWebView\` of the same folder) starts.
    let paths = Paths::in_dir(&prepare_data_dir());
    let _ = std::fs::create_dir_all(&paths.data_dir);
    crash::install(paths.data_dir.join("crash.log"));
    let state: Shared = Arc::new(AppState::load(paths.clone()));
    {
        let thumbs = state.thumbs.clone();
        let _ = std::thread::Builder::new()
            .name("dvf-thumb-prune".into())
            .spawn(move || thumbs.prune());
    }

    let media_state = Arc::clone(&state);
    let thumb_state = Arc::clone(&state);
    let setup_state = Arc::clone(&state);
    let exit_state = Arc::clone(&state);

    let mut builder = tauri::Builder::default();
    // Registered first: a second start shows the running window and exits.
    if single_instance_enabled(std::env::var_os("DVF_DATA_DIR").as_deref()) {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_filename(paths.window_state.to_string_lossy())
                .with_state_flags(window_flags())
                .skip_initial_state("main")
                .build(),
        )
        .manage(Arc::clone(&state))
        .register_asynchronous_uri_scheme_protocol("media", move |_ctx, req, responder| {
            let st = Arc::clone(&media_state);
            let path = req.uri().path().to_string();
            let range = req
                .headers()
                .get(header::RANGE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(protocols::media_request(
                    &st.session,
                    &path,
                    range.as_deref(),
                ));
            });
        })
        .register_asynchronous_uri_scheme_protocol("thumb", move |_ctx, req, responder| {
            let st = Arc::clone(&thumb_state);
            let path = req.uri().path().to_string();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(protocols::thumb_request(&st.session, &st.thumbs, &path));
            });
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_state,
            commands::save_settings,
            commands::pick_folders,
            commands::pick_folder,
            commands::normalize_dropped,
            commands::start_scan,
            commands::cancel_scan,
            commands::get_results,
            commands::autoselect,
            commands::select_exact,
            commands::recycle,
            commands::delete_permanently,
            commands::undo_recycle,
            commands::open_file,
            commands::reveal_file,
            commands::copy_text,
            commands::clear_cache,
            commands::get_errors,
        ])
        .setup(move |app| {
            // The window is created hidden with the saved theme, then its size and position are
            // restored, then it is shown: no white flash.
            let theme = commands::tauri_theme(setup_state.settings().theme);
            let cfg = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .cloned()
                .ok_or("tauri.conf.json has no main window")?;
            let window = WebviewWindowBuilder::from_config(app.handle(), &cfg)?
                .theme(theme)
                .visible(false)
                .build()?;
            let _ = window.restore_state(window_flags());
            window.show()?;
            let _ = window.set_focus();
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the app");

    app.run(move |_handle, event| {
        if let RunEvent::Exit = event {
            exit_state.shutdown();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_off_with_dvf_data_dir() {
        assert!(single_instance_enabled(None));
        assert!(single_instance_enabled(Some(OsStr::new(""))));
        assert!(!single_instance_enabled(Some(OsStr::new(r"C:\tmp\dvf"))));
    }
}
