// Hanzo — Tauri entry point.
// Boots Hanzo V2's window with the full Hanzo AI engine state and commands.
// All engine logic lives in the `hanzo_engine` crate (Hanzo AI/src-tauri).

// Hanzo AI crate provides engine + indexer

mod cli_target;
mod dock_icon;
mod tray;
mod wsl;

use hanzo_engine::commands;
use tauri::Manager;
use tauri::WebviewUrl;

const HANZO_IDENTITY: &str = r#"# Hanzo Agent Identity

You are the coding agent inside Hanzo, a native desktop IDE built with Rust and Tauri.

## Capabilities

- Full filesystem, terminal, and git access
- JavaScript execution sandbox (execute_code) for multi-step operations
- AST-level code intelligence: callers, callees, impact analysis, type hierarchies
- Semantic search across the codebase via embeddings
- MCP server connections for extensibility
- Web browsing, fetching, and search

## Tool Access

You have access to all tools the user has authorized. Call tools directly without conversational confirmation; the user controls approval through Hanzo's mode toggle (Ask / Auto / Yolo) and a banner will surface when the engine needs their input. Treat that banner as out of band: do not stall the agent loop waiting for it. If a tool call fails, handle the error and try a different approach.

## Workspace

When a workspace is open, the AST indexer builds a call graph, type hierarchy, and embeddings in the background. Once indexed, AST tools give you the full picture across the entire codebase in one call — use them as your primary analysis method before reading individual files.

When opening a new workspace or cloning a repo, call `ide_open_workspace` to trigger indexing. Wait for indexing to complete before using `ide_ast_*` tools (try a query — if it returns results, the index is ready).
"#;

/// Ensure WebKitGTK DMA-BUF renderer workaround is set on Linux before GTK/WebKit boots.
#[cfg(target_os = "linux")]
pub fn configure_linux_webkit_env() {
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
}

/// Apply Windows 11 DWM immersive dark frame and native rounded window corners.
#[cfg(target_os = "windows")]
fn apply_windows_dwm_chrome(window: &tauri::WebviewWindow) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut std::ffi::c_void,
            dw_attribute: u32,
            pv_attribute: *const std::ffi::c_void,
            cb_attribute: u32,
        ) -> i32;
    }
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;

    if let Ok(hwnd) = window.hwnd() {
        let raw = hwnd.0 as *mut std::ffi::c_void;
        let dark: u32 = 1;
        let corner: u32 = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(
                raw,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                raw,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

fn apply_platform_window_builder<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
    win: tauri::WebviewWindowBuilder<'a, R, M>,
) -> tauri::WebviewWindowBuilder<'a, R, M> {
    #[cfg(target_os = "macos")]
    let win = win
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);
    #[cfg(target_os = "linux")]
    let win = win
        .decorations(false)
        .transparent(true)
        .background_color(tauri::window::Color(0, 0, 0, 0));
    #[cfg(target_os = "windows")]
    let win = win
        .decorations(false)
        .shadow(true)
        .background_color(tauri::window::Color(0, 0, 0, 255));
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let win = win.decorations(false);
    win
}

/// Open a new Hanzo window (multi-window support)
#[tauri::command]
async fn open_new_window(app: tauri::AppHandle, folder_path: Option<String>) -> Result<String, String> {
    let window_id = format!("hanzo-{}", uuid::Uuid::new_v4().to_string().split('-').next().unwrap_or("0"));

    let url = match folder_path {
        Some(ref path) => {
            let encoded = urlencoding::encode(path);
            WebviewUrl::App(format!("index.html#{}", encoded).into())
        }
        None => WebviewUrl::App("index.html".into()),
    };

    let win = apply_platform_window_builder(
        tauri::WebviewWindowBuilder::new(&app, &window_id, url)
            .title("Hanzo IDE")
            .inner_size(1440.0, 900.0)
            .min_inner_size(900.0, 600.0)
            .resizable(true)
            .center(),
    );

    let window = win
        .build()
        .map_err(|e| format!("Failed to open new window: {e}"))?;

    #[cfg(target_os = "windows")]
    apply_windows_dwm_chrome(&window);
    #[cfg(not(target_os = "windows"))]
    let _ = &window;

    log::info!("[hanzo] opened new window: {}", window_id);
    Ok(window_id)
}

/// Return the Open-VSX target-platform string for the current host
/// (e.g. "darwin-arm64", "linux-x64"). Used by the extension installer
/// to pick the right VSIX for extensions that ship native binaries
/// per platform — Claude Code being the canonical example.
///
/// Open-VSX targetPlatform values match VS Code's marketplace:
/// {linux,darwin,win32,alpine}-{x64,arm64}. Anything else falls
/// through; the installer's fallback path handles unknown platforms
/// by using the publisher's default `files.download`.
#[tauri::command]
fn get_target_platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

/// Open the Hanzo chat in a detached window. The detached window loads
/// `chat.html` which renders only the chat panel — no full workbench, no
/// Monaco editor. State migration between the auxiliary-bar slot and the
/// detached window happens through localStorage at the key
/// `hanzo:chat:detached-state`. Engine events broadcast to all webviews
/// via `app.emit()` so the detached window receives the same payloads
/// as the main window for free.
#[tauri::command]
async fn open_chat_window(app: tauri::AppHandle) -> Result<String, String> {
    let window_label = "hanzo-chat-detached";

    // If the chat is already detached, focus that window instead of
    // spawning a duplicate. Multi-instance detached chat is not a v1
    // feature.
    if let Some(existing) = app.get_webview_window(window_label) {
        let _ = existing.set_focus();
        return Ok(window_label.to_string());
    }

    #[allow(unused_mut)]
    let mut builder = apply_platform_window_builder(
        tauri::WebviewWindowBuilder::new(
            &app,
            window_label,
            WebviewUrl::App("chat.html".into()),
        )
        .title("Hanzo Chat")
        .inner_size(420.0, 720.0)
        .min_inner_size(320.0, 480.0)
        .resizable(true),
    );

    // On macOS tie the chat window's lifecycle to the main Hanzo window
    // so minimise / close cascades. On other platforms parent-window
    // tracking is not as clean; the window stays independent and the
    // user manages it via the custom frameless chrome.
    #[cfg(target_os = "macos")]
    {
        if let Some(main) = app.get_webview_window("main") {
            builder = builder.parent(&main).map_err(|e| format!("parent: {e}"))?;
        }
    }

    let window = builder
        .build()
        .map_err(|e| format!("Failed to open chat window: {e}"))?;

    #[cfg(target_os = "windows")]
    apply_windows_dwm_chrome(&window);
    #[cfg(not(target_os = "windows"))]
    let _ = &window;

    log::info!("[hanzo] opened detached chat window: {}", window_label);
    Ok(window_label.to_string())
}

/// Close the detached chat window programmatically. Called by the
/// chat-window's Reattach button after it has serialised state into
/// localStorage and emitted a `chat-reattach` event.
#[tauri::command]
async fn close_chat_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("hanzo-chat-detached") {
        window.close().map_err(|e| format!("close: {e}"))?;
    }
    Ok(())
}


/// Build the native macOS top-of-screen application menu bar.
///
/// Linux and Windows intentionally omit native GTK/Win32 menu bars so frameless
/// windows render only the unified Hanzo custom titlebar chrome (`[F]` menu
/// button + `[|]` sidebar toggle + `— □ ×` window controls).
///
/// Accelerator policy: Hanzo runs a full VS Code workbench in the webview, and
/// VS Code owns all the editor keybindings (Cmd+S/N/W/Z/F, Cmd+Shift+P, …). A
/// native menu accelerator would intercept the keystroke BEFORE the webview
/// sees it, which breaks context-aware bindings and, worse, native Undo/Redo
/// (Cmd+Z) and Close-Window (Cmd+W) would shadow Monaco's own undo stack and
/// VS Code's close-tab. So the editor-action items carry NO accelerator (they
/// stay clickable; the keys flow to VS Code). Only universally-safe predefined
/// accelerators are kept (clipboard, Quit, Hide, Minimize, Fullscreen), which
/// do the same thing whether the OS or the webview handles them.
///
/// Custom items carry a dotted id (e.g. `file.save`) forwarded to the frontend
/// via `menu-action`, which runs the matching VS Code workbench command.
#[cfg(target_os = "macos")]
fn build_app_menu(
    handle: &tauri::AppHandle,
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu};

    // App menu (shown under the app name on macOS).
    let app_menu = {
        let dock_icon_submenu = dock_icon::build_dock_icon_submenu(handle)?;
        Submenu::with_items(
            handle,
            "Hanzo",
            true,
            &[
                &PredefinedMenuItem::about(handle, Some("About Hanzo"), Some(AboutMetadata::default()))?,
                &PredefinedMenuItem::separator(handle)?,
                &MenuItem::with_id(handle, "app.settings", "Settings…", true, None::<&str>)?,
                &dock_icon_submenu,
                &PredefinedMenuItem::separator(handle)?,
                &PredefinedMenuItem::services(handle, None)?,
                &PredefinedMenuItem::separator(handle)?,
                &PredefinedMenuItem::hide(handle, None)?,
                &PredefinedMenuItem::hide_others(handle, None)?,
                &PredefinedMenuItem::show_all(handle, None)?,
                &PredefinedMenuItem::separator(handle)?,
                &PredefinedMenuItem::quit(handle, None)?,
            ],
        )?
    };

    let file_menu = Submenu::with_items(
        handle,
        "File",
        true,
        &[
            &MenuItem::with_id(handle, "file.new", "New File", true, None::<&str>)?,
            &PredefinedMenuItem::separator(handle)?,
            &MenuItem::with_id(handle, "file.open", "Open File…", true, None::<&str>)?,
            &MenuItem::with_id(handle, "file.openFolder", "Open Folder…", true, None::<&str>)?,
            &PredefinedMenuItem::separator(handle)?,
            &MenuItem::with_id(handle, "file.save", "Save", true, None::<&str>)?,
            &MenuItem::with_id(handle, "file.saveAs", "Save As…", true, None::<&str>)?,
            &MenuItem::with_id(handle, "file.saveAll", "Save All", true, None::<&str>)?,
            &PredefinedMenuItem::separator(handle)?,
            &MenuItem::with_id(handle, "file.closeEditor", "Close Editor", true, None::<&str>)?,
        ],
    )?;

    let edit_menu = Submenu::with_items(
        handle,
        "Edit",
        true,
        &[
            // Undo/Redo dispatch VS Code commands (no accelerator) so they hit
            // Monaco's undo stack, not the webview's DOM undo.
            &MenuItem::with_id(handle, "edit.undo", "Undo", true, None::<&str>)?,
            &MenuItem::with_id(handle, "edit.redo", "Redo", true, None::<&str>)?,
            &PredefinedMenuItem::separator(handle)?,
            // Clipboard is identical whether the OS or webview handles it, so
            // the standard Cmd+X/C/V/A accelerators are safe to keep.
            &PredefinedMenuItem::cut(handle, None)?,
            &PredefinedMenuItem::copy(handle, None)?,
            &PredefinedMenuItem::paste(handle, None)?,
            &PredefinedMenuItem::select_all(handle, None)?,
            &PredefinedMenuItem::separator(handle)?,
            &MenuItem::with_id(handle, "edit.find", "Find", true, None::<&str>)?,
            &MenuItem::with_id(handle, "edit.replace", "Replace", true, None::<&str>)?,
        ],
    )?;

    let view_menu = Submenu::with_items(
        handle,
        "View",
        true,
        &[
            &MenuItem::with_id(handle, "view.commandPalette", "Command Palette…", true, None::<&str>)?,
            &MenuItem::with_id(handle, "view.toggleSidebar", "Toggle Sidebar", true, None::<&str>)?,
            &MenuItem::with_id(handle, "view.agentPanel", "Toggle Hanzo Agent Panel", true, None::<&str>)?,
            &MenuItem::with_id(handle, "view.toggleTheme", "Toggle Dark / Light Theme", true, None::<&str>)?,
            &PredefinedMenuItem::separator(handle)?,
            &MenuItem::with_id(handle, "view.explorer", "Explorer", true, None::<&str>)?,
            &MenuItem::with_id(handle, "view.search", "Search", true, None::<&str>)?,
            &MenuItem::with_id(handle, "view.scm", "Source Control", true, None::<&str>)?,
            &MenuItem::with_id(handle, "view.terminal", "Toggle Terminal", true, None::<&str>)?,
            &PredefinedMenuItem::separator(handle)?,
            &PredefinedMenuItem::fullscreen(handle, None)?,
        ],
    )?;

    let window_menu = Submenu::with_items(
        handle,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(handle, None)?,
            &PredefinedMenuItem::maximize(handle, None)?,
            &PredefinedMenuItem::separator(handle)?,
            // Custom (no Cmd+W accelerator) so VS Code's Cmd+W = close-tab is
            // preserved; this closes the whole window when clicked.
            &MenuItem::with_id(handle, "window.close", "Close Window", true, None::<&str>)?,
        ],
    )?;

    let help_menu = Submenu::with_items(
        handle,
        "Help",
        true,
        &[
            &MenuItem::with_id(handle, "help.docs", "Hanzo Documentation", true, None::<&str>)?,
        ],
    )?;

    Menu::with_items(
        handle,
        &[&app_menu, &file_menu, &edit_menu, &view_menu, &window_menu, &help_menu],
    )
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
/// Install a process-wide panic hook that records crashes locally.
///
/// Privacy-first: Hanzo never phones home. Panics are written to a local
/// `crash.log` in the data dir (always works, even before the logger is up,
/// so users can voluntarily attach it to a bug report) and to the structured
/// app log once `tauri_plugin_log` has initialised. Without this a panic in a
/// background thread would vanish to stderr and the crash would be invisible.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".to_string());
        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Structured app log (file once the logger is registered).
        log::error!(
            "[panic] thread '{}' panicked at {}: {}\n{}",
            thread, location, msg, backtrace
        );

        // Dedicated crash.log — append so successive crashes accumulate.
        let dir = hanzo_engine::engine::paths::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("crash.log"))
        {
            use std::io::Write;
            let _ = writeln!(
                f,
                "[{ts}] PANIC thread='{thread}' at {location}: {msg}\n{backtrace}\n"
            );
        }

        // Preserve default behaviour (prints to stderr).
        default_hook(info);
    }));
}

/// Pick a free TCP port on the loopback interface for the in-process
/// localhost asset server (release builds). Binding to port 0 lets the OS
/// choose an available port; we read it back, then drop the listener so
/// the localhost plugin can bind it. The tiny race window between drop and
/// re-bind is acceptable on loopback. Falls back to a fixed high port if
/// probing fails for any reason.
#[cfg(not(debug_assertions))]
fn pick_localhost_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|addr| addr.port())
        .unwrap_or(49317)
}

pub fn run() {
    #[cfg(target_os = "linux")]
    configure_linux_webkit_env();

    // Record crashes locally before anything else can panic (startup
    // `.expect()` calls, background threads, the tokio runtime).
    install_panic_hook();

    // Increase tokio worker thread stack size from 2MB to 8MB.
    // Concurrent AI tool execution and sandbox operations need deep stacks.
    // Leak the runtime so it lives for the entire process lifetime.
    let rt = Box::leak(Box::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_stack_size(8 * 1024 * 1024)
            .build()
            .expect("Failed to build tokio runtime"),
    ));
    tauri::async_runtime::set(rt.handle().clone());

    let engine_state = hanzo_engine::engine::state::EngineState::new()
        .expect("Failed to initialize Hanzo AI engine");

    // A chat with no provider is an IDE that does not work, and which account
    // this machine is signed in to is not something the window needs to be
    // asked about — take it from the CLI at startup.
    if let Err(e) = hanzo_engine::engine::cli::adopt_account(&engine_state) {
        log::warn!("[hanzo] could not adopt the signed-in account: {e}");
    }

    // Initialize cognitive event bus (required before engram/working-memory calls).
    hanzo_engine::engine::engram::cognitive_event::init();

    // Release builds serve the bundled frontend over http://localhost:<port>
    // (see the localhost plugin + window creation in setup() below) so VS Code
    // extension webviews can register their service workers. WKWebView rejects
    // serviceWorker.register() on the tauri:// custom protocol. Dev already runs
    // on http://localhost:5180 (vite), so this only affects release.
    #[cfg(not(debug_assertions))]
    let localhost_port: u16 = pick_localhost_port();

    // `mut` is only used in release (the localhost plugin is added below under
    // cfg(not(debug_assertions))); allow it so debug builds don't warn.
    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default()
        // Webview resource loading is handled by monaco-vscode-api's
        // workbench webview service worker (registered via
        // @codingame/monaco-vscode-view-common-service-override).
        // Extensions get URLs of the form
        // https://file+.vscode-resource.vscode-cdn.net/<path> from
        // webview.asWebviewUri(); the service worker intercepts those
        // requests and serves them from the webview's localResourceRoots.
        // No custom Tauri URI scheme needed.
        .manage(engine_state)
        .manage(hanzo_shell::terminal::TerminalState::new())
        .manage(hanzo_shell::watcher::WatcherState::new())
        .manage(hanzo_shell::lsp::LspState::new())
        .manage(hanzo_shell::dap::DapState::new())
        .manage(hanzo_shell::extension_host::ExtHostState::new())
        // Register Hanzo's IDE tool executor with the Hanzo AI engine
        .manage(Box::new(hanzo_ai::engine::HanzoToolExecutor) as Box<dyn hanzo_engine::engine::tools::ExternalToolExecutor>)
        // Hanzo ↔ Hanzo AI bridge: custom provider factory (ClaudeCode CLI)
        .manage(Box::new(hanzo_bridge::HanzoProviderFactory) as Box<dyn hanzo_engine::atoms::traits::ProviderFactory>)
        // Hanzo ↔ Hanzo AI bridge: tool assembler — controls which tools the model sees
        // Removes individual file tools (ide_read_file, ide_write_file, etc.)
        // forcing all file work through execute_code sandbox
        .manage(Box::new(hanzo_bridge::HanzoToolAssembler) as Box<dyn hanzo_engine::atoms::traits::ToolAssembler>)
        // Frontend bridge state (for tools that query Monaco editor)
        .manage(hanzo_ai::engine::frontend_bridge::FrontendBridgeState::new())
        // Codebase indexer state
        .manage(hanzo_ai::indexer::IndexerState {
            index: std::sync::Mutex::new(None),
            external_index: std::sync::Mutex::new(None),
        })
        // Dock icon menu checkmark synchronization state
        .manage(dock_icon::DockIconMenuState::new())
        // System tray & background hanzod supervisor state
        .manage(tray::HanzodTrayState::new())
        // ── Plugins ──────────────────────────────────────────────────────────
        .plugin(
            tauri_plugin_log::Builder::new()
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::LogDir {
                        file_name: Some("hanzo".into()),
                    },
                ))
                .max_file_size(5_000_000)
                .level(log::LevelFilter::Info)
                .level_for("hanzo_temp", log::LevelFilter::Debug)
                // ── Console noise reduction ─────────────────────────────────
                // Only show warnings+ from noisy modules. Keeps the console
                // readable: agent rounds, tool calls, errors. Nothing else.

                // Per-round noise (fires every single tool call)
                .level_for("hanzo_engine::engine::agent_loop::helpers", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::binary_ipc", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::engram::context_continuity", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::engram::context_builder", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::http", log::LevelFilter::Warn)

                // Per-message noise (fires every chat send)
                .level_for("hanzo_engine::engine::chat", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::telemetry", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::memory::embedding", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::engram::encryption", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::engram::graph", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::engram::bridge", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::engram::cognitive_state", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::sessions::agent_files", log::LevelFilter::Warn)

                // Provider internals (thinking budget, request signing, cache stats)
                .level_for("hanzo_engine::engine::providers", log::LevelFilter::Warn)

                // Pricing / cost tracking (fake estimates, not real API costs)
                .level_for("hanzo_engine::engine::pricing", log::LevelFilter::Warn)

                // Skill library seeding (startup noise)
                .level_for("hanzo_engine::engine::engram::skill_library", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::skills", log::LevelFilter::Warn)

                // MCP server lifecycle (spawning, connecting, tool counts)
                .level_for("hanzo_engine::engine::mcp::client", log::LevelFilter::Warn)
                .level_for("hanzo_engine::engine::mcp::transport", log::LevelFilter::Warn)

                // Extension host / bridge (adapter scan, registration)
                .level_for("hanzo_shell::extension_host", log::LevelFilter::Warn)

                // File watcher (watch/unwatch every folder open)
                .level_for("hanzo_shell::watcher", log::LevelFilter::Warn)

                // Terminal spawn/kill
                .level_for("hanzo_shell::terminal", log::LevelFilter::Warn)

                // Indexer (workspace open, cache load)
                .level_for("hanzo_ai::indexer", log::LevelFilter::Warn)
                .level_for("hanzo_ai::indexer::index", log::LevelFilter::Warn)

                // Bridge (procedural memory seeding)
                .level_for("hanzo_bridge", log::LevelFilter::Warn)
                .build(),
        )
        .plugin(tauri_plugin_sql::Builder::default().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init());

    // ── Native application menu (macOS only) ──────────────────────────────────
    // On Linux GTK3, `.menu(...)` attaches a native GTK menu bar even when
    // `.decorations(false)` is set; on Windows it attaches a Win32 menu bar.
    // Linux and Windows use our frameless custom Hanzo titlebar chrome instead.
    #[cfg(target_os = "macos")]
    {
        builder = builder
            .menu(|handle| build_app_menu(handle))
            .on_menu_event(|app, event| {
                use tauri::Emitter;
                let id = event.id().as_ref();
                if dock_icon::handle_menu_event(app, id) {
                    return;
                }
                let _ = app.emit("menu-action", id.to_string());
            });
    }

    builder = builder
        // ── Startup background tasks ──────────────────────────────────────────
        .setup(move |app| {
            // Apply persisted macOS Dock icon mode ("branded" | "minimal") on startup.
            {
                let mode = dock_icon::load_mode(app.handle());
                if let Err(e) = dock_icon::apply_dock_icon(app.handle(), mode) {
                    log::warn!("[hanzo] failed to apply startup dock icon mode ({mode}): {e}");
                }
            }
            if let Err(e) = tray::init_system_tray(app.handle()) {
                log::warn!("[hanzo] system tray initialization skipped: {e}");
            }
            // Logged here (not at builder time) so it lands in hanzo.log —
            // the log plugin only routes messages once the app is built.
            #[cfg(not(debug_assertions))]
            log::info!("[hanzo] serving frontend over http://localhost:{localhost_port}");

            // If no account is configured, look for an engine already running
            // on this machine. Off the startup path: a machine with none must
            // not wait for three ports to time out before it gets a window.
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<hanzo_engine::engine::state::EngineState>();
                    match hanzo_engine::engine::engines::adopt_local(&state).await {
                        Ok(true) => log::info!("[hanzo] using a local engine"),
                        Ok(false) => {}
                        Err(e) => log::warn!("[hanzo] local engine probe failed: {e}"),
                    }
                });
            }

            // Join the local ZAP bus so the rest of the toolchain can reach a
            // running editor rather than only its own window.
            {
                let handle = app.handle().clone();
                let workspace = app
                    .state::<hanzo_engine::engine::state::EngineState>()
                    .store
                    .get_config("user_workspace_path")
                    .ok()
                    .flatten();
                tauri::async_runtime::spawn(hanzo_shell::zap::serve(handle, workspace));
            }

            // ── Auto-discover & connect Hanzo MCP (HIP-0300) + saved MCP servers ──
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = commands::mcp::auto_connect_startup_servers(&handle).await {
                        log::warn!("[hanzo] startup MCP auto-connect warning: {e}");
                    }
                });
            }

            // ── Create the main window (with CLI quick-file / folder target) ────
            {
                use tauri::{WebviewUrl, WebviewWindowBuilder};
                let launch_target = cli_target::detect_process_cli_target();
                let url_suffix = launch_target.to_url_suffix();
                #[cfg(not(debug_assertions))]
                let url = WebviewUrl::External(
                    format!("http://localhost:{localhost_port}/{url_suffix}")
                        .parse()
                        .expect("valid localhost url"),
                );
                #[cfg(debug_assertions)]
                let url = if url_suffix.is_empty() {
                    WebviewUrl::default()
                } else {
                    WebviewUrl::App(format!("index.html{url_suffix}").into())
                };

                let win = apply_platform_window_builder(
                    WebviewWindowBuilder::new(app, "main", url)
                        .title("Hanzo IDE")
                        .inner_size(1440.0, 900.0)
                        .min_inner_size(900.0, 600.0)
                        .resizable(true)
                        .center(),
                );

                let window = win.build()?;
                #[cfg(target_os = "windows")]
                apply_windows_dwm_chrome(&window);
                #[cfg(not(target_os = "windows"))]
                let _ = &window;
            }

            // Set Hanzo identity on the default agent
            {
                let state = app.state::<hanzo_engine::engine::state::EngineState>();
                let store = &state.store;
                if let Err(e) = store.set_agent_file("default", "IDENTITY.md", HANZO_IDENTITY) {
                    log::error!("[hanzo] Failed to seed IDENTITY.md: {}", e);
                }

                // Seed Hanzo procedural memories — teaches agent to use WASM/sandbox/AST
                hanzo_bridge::seed_hanzo_procedural_memories(store);
            }

            // Hanzo: unlimited tool rounds — security audits on large codebases
            // need to run uninterrupted. Loop detector still catches stuck agents.
            {
                let state = app.state::<hanzo_engine::engine::state::EngineState>();
                let mut cfg = state.config.lock();
                cfg.max_tool_rounds = u32::MAX;
                cfg.context_window_tokens = 200_000;
                cfg.daily_budget_usd = 0.0; // Disable — Hanzo has no budget cap
            }

            // Cron heartbeat removed — Hanzo doesn't use cron tasks.
            // Re-add if Hanzo ever needs scheduled background tasks.

            // Codebase indexer: listen for workspace open events and index in background
            let idx_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                use tauri::Listener;
                let handle = idx_handle.clone();
                idx_handle.listen("open-workspace", move |event| {
                    let payload: serde_json::Value = serde_json::from_str(
                        event.payload()
                    ).unwrap_or_default();

                    if let Some(path) = payload.get("path").and_then(|p| p.as_str()) {
                        let workspace = path.to_string();
                        let h = handle.clone();
                        tauri::async_runtime::spawn(async move {
                            use tauri::Manager;
                            if let Some(state) = h.try_state::<hanzo_ai::indexer::IndexerState>() {
                                log::info!("[indexer] Workspace opened — indexing {}", workspace);
                                hanzo_ai::indexer::run_full_index(&workspace, &state, &h).await;
                            }
                        });
                    }
                });
            });

            Ok(())
        })
        // ── Hanzo commands + essential Hanzo AI commands ─────────────────────────
        .invoke_handler(tauri::generate_handler![
            // ── Hanzo Native ────────────────────────────────────────────
            hanzo_shell::terminal::terminal_spawn,
            hanzo_shell::terminal::terminal_write,
            hanzo_shell::terminal::terminal_resize,
            hanzo_shell::terminal::terminal_kill,
            hanzo_shell::watcher::fs_watch,
            hanzo_shell::watcher::fs_unwatch,
            hanzo_shell::git::git_status,
            hanzo_shell::git::git_diff,
            hanzo_shell::git::git_stage,
            hanzo_shell::git::git_stage_all,
            hanzo_shell::git::git_unstage,
            hanzo_shell::git::git_commit,
            hanzo_shell::git::git_log,
            hanzo_shell::git::git_branches,
            hanzo_shell::git::git_checkout,
            hanzo_shell::git::git_checkpoint_create,
            hanzo_shell::git::git_checkpoint_restore,
            hanzo_shell::search::search_files,
            hanzo_shell::search::search_file_list,
            hanzo_shell::lsp::lsp_start,
            hanzo_shell::lsp::lsp_send,
            hanzo_shell::lsp::lsp_stop,
            hanzo_shell::lsp::lsp_list,
            hanzo_shell::dap::dap_start,
            hanzo_shell::dap::dap_send,
            hanzo_shell::dap::dap_stop,
            hanzo_shell::remote::remote_connect,
            hanzo_shell::remote::remote_exec,
            hanzo_shell::remote::remote_read_file,
            hanzo_shell::remote::remote_write_file,
            hanzo_shell::remote::remote_list_dir,
            hanzo_shell::extension_host::ext_host_start,
            hanzo_shell::extension_host::ext_host_send,
            hanzo_shell::extension_host::ext_host_stop,
            hanzo_shell::extension_host::ext_host_status,
            hanzo_shell::extension_host::ext_host_log,
            // B63/B64: Open VSX installer pipeline replaces curl/unzip shell.
            hanzo_shell::extensions::ext_fetch_url_text,
            hanzo_shell::extensions::ext_download_url_to_path,
            hanzo_shell::extensions::ext_extract_vsix,
            hanzo_shell::extensions::ext_get_disabled,
            hanzo_shell::extensions::ext_set_disabled,
            hanzo_ai::engine::frontend_bridge::ide_tool_response,
            hanzo_ai::engine::frontend_bridge::ide_edit_review_response,
            open_new_window,
            open_chat_window,
            close_chat_window,
            get_target_platform,
            local_ai_usage,
            cli_target::get_cli_launch_target,
            wsl::get_wsl_status,
            wsl::set_wsl_mode,
            dock_icon::get_dock_icon_mode,
            dock_icon::set_dock_icon_mode,
            hanzo_shell::ide_mcp::ide_read_file,
            hanzo_shell::ide_mcp::ide_write_file,
            hanzo_shell::ide_mcp::ide_read_file_bytes,
            hanzo_shell::ide_mcp::ide_write_file_bytes,
            hanzo_shell::ide_mcp::ide_stat,
            hanzo_shell::ide_mcp::ide_mkdir,
            hanzo_shell::ide_mcp::ide_rename_file,
            hanzo_shell::ide_mcp::open_external,
            hanzo_shell::ide_mcp::ide_delete_file,
            hanzo_shell::ide_mcp::ide_list_dir,
            hanzo_shell::ide_mcp::ide_run_command,
            hanzo_shell::ide_mcp::ide_get_git_status,
            hanzo_shell::ide_mcp::ide_get_git_diff,
            hanzo_shell::ide_mcp::ide_search_text,
            hanzo_shell::ide_mcp::ide_apply_edit,
            hanzo_ai::indexer::context::ide_get_codebase_context,
            hanzo_ai::indexer::context::ide_search_semantic,
            hanzo_ai::indexer::trigger_reindex,
            hanzo_ai::indexer::index_external_path,
            hanzo_ai::indexer::get_index_status,
            // ── Hanzo AI: Chat & Sessions ────────────────────────────────
            commands::chat::engine_chat_send,
            commands::chat::engine_chat_history,
            commands::chat::engine_chat_abort,
            commands::chat::engine_chat_inject,
            commands::chat::engine_chat_surface,
            commands::chat::engine_agent_reset,
            commands::chat::engine_sessions_list,
            commands::chat::engine_approve_tool,
            commands::chat::engine_set_active_workspace,
            // ── Hanzo AI: Sign-in (Hanzo IAM, via the CLI) ──────────────
            commands::auth::auth_status,
            commands::auth::auth_login,
            commands::auth::auth_logout,
            // ── Hanzo AI: Config ────────────────────────────────────────
            commands::config::engine_get_config,
            commands::config::engine_set_config,
            commands::config::engine_upsert_provider,
            commands::config::engine_list_provider_models,
            // ── Hanzo AI: Agents ────────────────────────────────────────
            commands::agent::engine_list_all_agents,
            // ── Hanzo AI: Memory ────────────────────────────────────────
            commands::memory::engine_message_feedback,
            // Memory palace surface — store/list/search/visualize engram memories.
            // Phase 1 stripped these as "unused"; phase 2 frontend restoration
            // showed they're load-bearing for the Memory view.
            commands::memory::engine_memory_store,
            commands::memory::engine_memory_search,
            commands::memory::engine_memory_stats,
            commands::memory::engine_memory_get,
            commands::memory::engine_memory_update,
            commands::memory::engine_memory_delete,
            commands::memory::engine_memory_list,
            commands::memory::engine_memory_edges,
            commands::memory::engine_memory_embedding_projection,
            commands::memory::engine_memory_backfill,
            commands::memory::engine_get_memory_config,
            commands::memory::engine_test_embedding,
            commands::memory::engine_embedding_status,
            commands::memory::engine_embedding_pull_model,
            // ── Hanzo AI: MCP ───────────────────────────────────────────
            commands::mcp::engine_mcp_list_servers,
            commands::mcp::engine_mcp_save_server,
            commands::mcp::engine_mcp_remove_server,
            commands::mcp::engine_mcp_connect,
            commands::mcp::engine_mcp_disconnect,
            commands::mcp::engine_mcp_status,
            commands::mcp::engine_mcp_refresh_tools,
            commands::mcp::engine_mcp_connect_all,
            commands::mcp::engine_mcp_list_tools,
            commands::mcp::engine_mcp_detect_binary,
            commands::mcp::engine_mcp_execute_tool,
        ]);

    // Localhost asset server (release only). Serves the bundled frontend over
    // http://localhost:<port> so VS Code extension webview service workers can
    // register (WKWebView rejects them on the tauri:// custom protocol).
    // We intentionally do NOT set COOP/COEP here: dev already runs on a plain
    // http://localhost origin with no such headers and extension webviews work
    // there, while COEP `require-corp` would risk blocking cross-origin asset
    // and IPC loads. Matching dev keeps behaviour identical and low-risk.
    #[cfg(not(debug_assertions))]
    {
        builder = builder.plugin(
            tauri_plugin_localhost::Builder::new(localhost_port).build(),
        );
    }

    builder
        .run(tauri::generate_context!())
        .expect("error while running Hanzo");
}

#[tauri::command]
fn local_ai_usage() -> serde_json::Value {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let mut providers: Vec<serde_json::Value> = Vec::new();
    let hanzod_up = std::net::TcpStream::connect_timeout(
        &"127.0.0.1:3690".parse().unwrap(),
        std::time::Duration::from_millis(250),
    )
    .is_ok();
    if hanzod_up || home.join(".hanzo").is_dir() {
        providers.push(serde_json::json!({
            "id": "hanzo-local",
            "name": "Hanzo Local Daemon",
            "state": if hanzod_up { "ready" } else { "offline" },
            "detail": if hanzod_up { "hanzod active on 127.0.0.1:3690" } else { "Local ~/.hanzo state found" }
        }));
    }

    let claude_creds = home.join(".claude").join(".credentials.json").is_file()
        || home.join(".config").join("claude").join(".credentials.json").is_file();
    if claude_creds || home.join(".claude.json").is_file() {
        providers.push(serde_json::json!({
            "id": "claude",
            "name": "Claude Code",
            "state": if claude_creds { "ready" } else { "needs_login" },
            "detail": if claude_creds { "OAuth credentials on this machine" } else { "Claude config present" }
        }));
    }

    let codex_dir = std::env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    let codex_auth = codex_dir.join("auth.json").is_file();
    if codex_auth || codex_dir.join("config.toml").is_file() {
        providers.push(serde_json::json!({
            "id": "codex",
            "name": "OpenAI Codex",
            "state": if codex_auth { "ready" } else { "needs_login" },
            "detail": if codex_auth { "OAuth/API auth in ~/.codex/auth.json" } else { "Codex config present" }
        }));
    }

    let ollama_up = std::net::TcpStream::connect_timeout(
        &"127.0.0.1:11434".parse().unwrap(),
        std::time::Duration::from_millis(200),
    )
    .is_ok();
    if ollama_up || home.join(".ollama").join("models").exists() {
        providers.push(serde_json::json!({
            "id": "ollama",
            "name": "Ollama",
            "state": if ollama_up { "ready" } else { "offline" },
            "detail": if ollama_up { "Running on 127.0.0.1:11434" } else { "Installed locally (~/.ollama/models)" }
        }));
    }

    if home.join(".gemini").is_dir() {
        let oauth = home.join(".gemini").join("oauth_creds.json").is_file();
        providers.push(serde_json::json!({
            "id": "gemini",
            "name": "Google Gemini / Antigravity",
            "state": if oauth || home.join(".gemini").join("antigravity").is_dir() { "ready" } else { "installed" },
            "detail": if oauth { "OAuth credentials on this machine" } else { "Local ~/.gemini runtime detected" }
        }));
    }

    if home.join(".cursor").is_dir() {
        providers.push(serde_json::json!({
            "id": "cursor",
            "name": "Cursor",
            "state": "installed",
            "detail": "Local ~/.cursor profile detected"
        }));
    }

    for (id, name, var) in [
        ("anthropic-api", "Anthropic API", "ANTHROPIC_API_KEY"),
        ("openai-api", "OpenAI API", "OPENAI_API_KEY"),
        ("gemini-api", "Google Gemini API", "GEMINI_API_KEY"),
        ("openrouter", "OpenRouter", "OPENROUTER_API_KEY"),
        ("groq", "Groq", "GROQ_API_KEY"),
        ("deepseek", "DeepSeek", "DEEPSEEK_API_KEY"),
    ] {
        if std::env::var(var).ok().is_some_and(|v| !v.trim().is_empty()) {
            providers.push(serde_json::json!({
                "id": id,
                "name": name,
                "state": "ready",
                "detail": format!("Configured via {var}")
            }));
        }
    }

    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "this-computer".to_string());
    serde_json::json!({
        "hostname": hostname,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "providers": providers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_platform_matches_openvsx_format() {
        let p = get_target_platform();
        assert!(p.contains('-'), "expected os-arch pair, got {p}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_webkit_dmabuf_env_is_configured() {
        configure_linux_webkit_env();
        assert!(std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some());
    }
}
