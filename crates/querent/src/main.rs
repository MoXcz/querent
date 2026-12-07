// Without this, Windows opens a console window next to the app.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod cell_stats;
mod chart_data;
mod chart_plot;
mod column_menu;
mod command_palette;
mod connection_form;
mod connections;
mod crash;
mod dash_html;
mod dashboard;
mod database_picker;
mod dbt_explorer;
mod file_explorer;
mod find_in_folder;
mod folders;
mod handoff;
mod history;
mod iceberg_explorer;
mod lsp_servers;
mod object_explorer;
mod query_tab;
mod release_notes;
mod results_table;
mod schema_cache;
mod session;
mod settings;
mod sidebar_tree;
mod sign_in;
mod sql_language;
mod themes;
mod tokio_bridge;
mod updater;
mod workspace;

use gpui_kit::base::actions::{SelectDown, SelectUp};
use gpui_kit::component::TitleBar;
use gpui_kit::component::input::DeleteToPreviousWordStart;
use gpui_kit::{
    App, AppContext as _, AssetSource, Bounds, KeyBinding, SharedString, WindowBounds,
    WindowOptions, px, size,
};
use sql_text::grid_keys::GridMotion;

use crate::command_palette::{OpenCommandPalette, OpenSettings};
use crate::query_tab::{
    CancelQuery, CopySelectionOrLine, CutSelectionOrLine, ExportCsv, FormatSql,
    PasteSelectionOrLine, RunAll, RunQuery, SaveFile, SaveFileAs, ToggleVimMode,
};
use crate::results_table::{CopySelection, CopySelectionWithHeaders, GridSelect, MoveInGrid};
use crate::sidebar_tree::TreeStep;
use crate::workspace::{
    ActivateTreeRow, CloseTab, FindInFolders, LeaveSidebar, NewTab, NextTab, OpenFile, OpenFolder,
    PreviousTab, ReopenClosedTab, SIDEBAR_TREE_CONTEXT, ShowHistory, StepInTree, ToggleSidebar,
    WORKSPACE_CONTEXT, Workspace,
};

const KEY_CONTEXT: &str = "SqlEditor";
/// gpui-kit's editor inside a query tab.
const EDITOR_INPUT_CONTEXT: &str = "SqlEditor > Input";
/// gpui-kit's results grid inside a query tab.
const GRID_CONTEXT: &str = "SqlEditor > DataTable";
/// gpui-kit's key context for `Command` lists.
const PALETTE_CONTEXT: &str = "Command";

fn main() -> anyhow::Result<()> {
    // The legacy move runs before logging starts, so the log lands in the folder in use.
    crash::init(sql_config::settings::config_dir_moving_legacy().as_deref());

    let runtime = tokio_bridge::TokioRuntime::new()?;

    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            settings::init(cx);
            sql_config::secrets::init(settings::config_dir(cx));
            sign_in::init(cx);
            connections::init(cx);
            schema_cache::init(cx);
            history::init(cx);
            dbt_explorer::init(cx);
            lsp_servers::init(cx);
            themes::init(cx);
            command_palette::init(cx);
            updater::init(cx);
            cx.on_action(|_: &ToggleVimMode, cx| {
                settings::update(cx, |settings| settings.vim_mode = !settings.vim_mode);
                cx.refresh_windows();
            });
            cx.set_global(runtime);
            bind_keys(cx);
            open_main_window(cx);
            cx.activate(true);
        });
    Ok(())
}

// Icons beyond gpui-kit's default set, embedded one by one.
gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        CircleStop,
        DatabaseZap,
        Download,
        ListFilter,
        ListTree,
        WandSparkles
    ]
);

struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

fn bind_keys(cx: &mut App) {
    let (open_file, save, save_as, reopen_tab) = if cfg!(target_os = "macos") {
        ("cmd-o", "cmd-s", "cmd-shift-s", "cmd-shift-t")
    } else {
        ("ctrl-o", "ctrl-s", "ctrl-shift-s", "ctrl-shift-t")
    };
    // ctrl-shift and alt chords pass vim's normal mode untouched.
    let (open_folder, find_in_folders) = if cfg!(target_os = "macos") {
        ("cmd-shift-o", "cmd-alt-f")
    } else {
        ("ctrl-shift-o", "ctrl-alt-f")
    };
    let (palette, open_settings, history) = if cfg!(target_os = "macos") {
        ("cmd-shift-p", "cmd-,", "cmd-shift-h")
    } else {
        ("ctrl-shift-p", "ctrl-,", "ctrl-shift-h")
    };
    let toggle_sidebar = if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-shift-b"
    };
    let (run, run_all, new_tab, close_tab, format) = if cfg!(target_os = "macos") {
        (
            "cmd-enter",
            "cmd-shift-enter",
            "cmd-n",
            "cmd-w",
            "cmd-shift-f",
        )
    } else {
        (
            "ctrl-enter",
            "ctrl-shift-enter",
            "ctrl-n",
            "ctrl-shift-w",
            "ctrl-shift-f",
        )
    };
    let (copy, copy_with_headers, cut, paste) = if cfg!(target_os = "macos") {
        ("cmd-c", "cmd-shift-c", "cmd-x", "cmd-v")
    } else {
        ("ctrl-c", "ctrl-shift-c", "ctrl-x", "ctrl-v")
    };
    cx.bind_keys(grid_bindings());
    cx.bind_keys(sidebar_bindings());
    // Registered after `gpui_kit::init` so these win over the editor's own ctrl-enter.
    cx.bind_keys([
        KeyBinding::new(run, RunQuery, Some(KEY_CONTEXT)),
        KeyBinding::new(run, RunQuery, Some("Input")),
        KeyBinding::new(run_all, RunAll, Some(KEY_CONTEXT)),
        KeyBinding::new(run_all, RunAll, Some("Input")),
        KeyBinding::new("ctrl-shift-c", CancelQuery, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-e", ExportCsv, Some(KEY_CONTEXT)),
        KeyBinding::new(format, FormatSql, Some(KEY_CONTEXT)),
        KeyBinding::new(save, SaveFile, Some(KEY_CONTEXT)),
        KeyBinding::new(save_as, SaveFileAs, Some(KEY_CONTEXT)),
        KeyBinding::new(open_file, OpenFile, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(reopen_tab, ReopenClosedTab, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(open_folder, OpenFolder, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(find_in_folders, FindInFolders, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(toggle_sidebar, ToggleSidebar, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(new_tab, NewTab, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(palette, OpenCommandPalette, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(open_settings, OpenSettings, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(history, ShowHistory, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new(close_tab, CloseTab, Some(WORKSPACE_CONTEXT)),
        // Vim's insert-mode delete-word-before-cursor; with vim off it does the same.
        KeyBinding::new("ctrl-w", DeleteToPreviousWordStart, Some("Input")),
        // Over the editor's own copy, cut and paste, which do nothing without a selection.
        KeyBinding::new(copy, CopySelectionOrLine, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new(cut, CutSelectionOrLine, Some(EDITOR_INPUT_CONTEXT)),
        KeyBinding::new(paste, PasteSelectionOrLine, Some(EDITOR_INPUT_CONTEXT)),
        // In the grid these win over Cancel Query's ctrl-shift-c, bound on the whole tab.
        KeyBinding::new(copy, CopySelection, Some(GRID_CONTEXT)),
        KeyBinding::new(
            copy_with_headers,
            CopySelectionWithHeaders,
            Some(GRID_CONTEXT),
        ),
        // Vim-style list movement in the palette and the history list.
        KeyBinding::new("ctrl-n", SelectDown, Some(PALETTE_CONTEXT)),
        KeyBinding::new("ctrl-p", SelectUp, Some(PALETTE_CONTEXT)),
        KeyBinding::new("ctrl-tab", NextTab, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("ctrl-pagedown", NextTab, Some(WORKSPACE_CONTEXT)),
        KeyBinding::new("ctrl-pageup", PreviousTab, Some(WORKSPACE_CONTEXT)),
    ]);
}

/// Arrow keys and the like in the results grid; the grid's vim keys are a state machine.
fn grid_bindings() -> Vec<KeyBinding> {
    let (first_row, extend_to_first_row, last_row, extend_to_last_row) =
        if cfg!(target_os = "macos") {
            ("cmd-home", "cmd-shift-home", "cmd-end", "cmd-shift-end")
        } else {
            ("ctrl-home", "ctrl-shift-home", "ctrl-end", "ctrl-shift-end")
        };
    let moves = [
        ("left", "shift-left", GridMotion::Left(1)),
        ("right", "shift-right", GridMotion::Right(1)),
        ("up", "shift-up", GridMotion::Up(1)),
        ("down", "shift-down", GridMotion::Down(1)),
        ("home", "shift-home", GridMotion::FirstColumn),
        ("end", "shift-end", GridMotion::LastColumn),
        ("pageup", "shift-pageup", GridMotion::PageUp),
        ("pagedown", "shift-pagedown", GridMotion::PageDown),
        (first_row, extend_to_first_row, GridMotion::FirstRow),
        (last_row, extend_to_last_row, GridMotion::LastRow),
    ];
    moves
        .into_iter()
        .flat_map(|(key, extending_key, motion)| {
            [(key, GridSelect::Cell), (extending_key, GridSelect::Extend)].map(|(key, select)| {
                KeyBinding::new(key, MoveInGrid { motion, select }, Some(GRID_CONTEXT))
            })
        })
        .collect()
}

fn sidebar_bindings() -> Vec<KeyBinding> {
    let context = Some(SIDEBAR_TREE_CONTEXT);
    let steps = [
        ("j", TreeStep::Next),
        ("down", TreeStep::Next),
        ("k", TreeStep::Previous),
        ("up", TreeStep::Previous),
        ("ctrl-d", TreeStep::HalfPageDown),
        ("ctrl-u", TreeStep::HalfPageUp),
        ("g g", TreeStep::First),
        ("shift-g", TreeStep::Last),
    ];
    let activate = ["enter", "space", "o"];
    let leave = [
        "escape",
        "ctrl-w l",
        "ctrl-w ctrl-l",
        "ctrl-w w",
        "ctrl-w ctrl-w",
    ];
    steps
        .into_iter()
        .map(|(key, step)| KeyBinding::new(key, StepInTree(step), context))
        .chain(
            activate
                .into_iter()
                .map(|key| KeyBinding::new(key, ActivateTreeRow, context)),
        )
        .chain(
            leave
                .into_iter()
                .map(|key| KeyBinding::new(key, LeaveSidebar, context)),
        )
        .collect()
}

/// A window of `width` by `height`, centered, with Querent's title bar where it draws one.
pub(crate) fn window_options(width: f32, height: f32, cx: &App) -> WindowOptions {
    // macOS keeps its native title bar; elsewhere Querent draws its own.
    let base = if cfg!(target_os = "macos") {
        WindowOptions::default()
    } else {
        TitleBar::window_options()
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(width), px(height)),
            cx,
        ))),
        window_decorations: Some(workspace::window_decorations(cx)),
        // Wayland finds the icon through the desktop entry with this name.
        app_id: Some("querent".to_owned()),
        icon: window_icon(),
        ..base
    }
}

fn open_main_window(cx: &mut App) {
    let options = window_options(1200., 800., cx);
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        window.set_window_title("Querent");
        cx.new(|cx| Workspace::new(window, cx))
    });
    let (handle, workspace) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            tracing::error!(%error, "failed to open window");
            cx.quit();
            return;
        }
    };
    // `querent report.sql orders.dash` opens those files too.
    let current = std::env::current_dir().unwrap_or_default();
    let paths: Vec<std::path::PathBuf> = std::env::args_os()
        .skip(1)
        // A launcher may pass flags of its own, such as macOS's `-psn_...`.
        .filter(|argument| !argument.to_string_lossy().starts_with('-'))
        .map(|argument| current.join(argument))
        .collect();
    if paths.is_empty() {
        return;
    }
    let shown = handle.update(cx, |_, window, cx| {
        workspace.update(cx, |_, cx| Workspace::open_command_line(paths, window, cx));
    });
    if let Err(error) = shown {
        tracing::warn!(%error, "could not open the files named on the command line");
    }
}

/// The window icon X11 shows; Wayland and Windows take theirs elsewhere.
fn window_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    let decoded = image::load_from_memory_with_format(
        include_bytes!("../assets/icon/querent-256.png"),
        image::ImageFormat::Png,
    );
    match decoded {
        Ok(icon) => Some(std::sync::Arc::new(icon.into_rgba8())),
        Err(error) => {
            tracing::warn!(%error, "could not read the window icon");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_icon_decodes() {
        assert_eq!(window_icon().unwrap().dimensions(), (256, 256));
    }

    /// gpui panics on a keystroke it cannot parse, which would stop the app at startup.
    #[test]
    fn the_grid_and_sidebar_keys_parse() {
        assert_eq!(grid_bindings().len(), 20);
        assert!(!sidebar_bindings().is_empty());
    }
}
