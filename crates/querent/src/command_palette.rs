//! The command palette (`ctrl-shift-p`) and the settings panel it can open.

use gpui_kit::component::button::Button;
use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::setting::{
    SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex};
use gpui_kit::{
    Action, App, AppContext as _, FocusHandle, ParentElement as _, SharedString, Styled as _,
    Window, actions, div, px,
};

use crate::query_tab::{
    CancelQuery, CopyAsDashboardPlot, ExplainActual, ExplainQuery, ExportCsv, ExportJson,
    FormatSql, OpenAsNotebook, ProfileOnServer, RefreshSchema, RunAll, RunQuery, SaveFile,
    SaveFileAs, SignOut, ToggleVimMode,
};
use crate::release_notes::ShowReleaseNotes;
use crate::settings::{self, InterfaceSize};
use crate::themes::{self, SelectInterfaceSize, SelectTheme};
use crate::updater::{CheckForUpdates, InstallQuerentCli};
use crate::workspace::{
    AddConnection, AddIcebergCatalog, CloseTab, FindInFolders, NewTab, NextTab, OpenFile,
    OpenFolder, PreviousTab, ReopenClosedTab, ShowHistory, ToggleSidebar,
};
use sql_text::StatementEnd;
use sql_text::format::KeywordCase;

actions!(
    querent,
    [
        /// Search and run any command.
        OpenCommandPalette,
        /// Open the settings panel.
        OpenSettings,
        /// Switch the object explorer between schema folders and one flat list.
        ToggleExplorerGrouping,
        /// Forget every run in the query history.
        ClearHistory
    ]
);

pub fn init(cx: &mut App) {
    cx.on_action(|_: &ClearHistory, cx| crate::history::clear(cx));
    cx.on_action(|_: &ToggleExplorerGrouping, cx| {
        settings::update(cx, |settings| {
            settings.explorer_group_by_schema = !settings.explorer_group_by_schema;
        });
        cx.refresh_windows();
    });
}

struct PaletteCommand {
    group: &'static str,
    label: SharedString,
    keywords: Vec<&'static str>,
    action: Box<dyn Action>,
}

fn command(
    group: &'static str,
    label: impl Into<SharedString>,
    keywords: &[&'static str],
    action: impl Action,
) -> PaletteCommand {
    PaletteCommand {
        group,
        label: label.into(),
        keywords: keywords.to_vec(),
        action: Box::new(action),
    }
}

fn query_commands() -> Vec<PaletteCommand> {
    vec![
        command("Query", "Run statement", &["execute", "query"], RunQuery),
        command("Query", "Run all", &["execute", "script"], RunAll),
        command("Query", "Cancel query", &["stop"], CancelQuery),
        command(
            "Query",
            "Explain statement (estimated plan)",
            &["plan", "showplan", "cost", "performance"],
            ExplainQuery,
        ),
        command(
            "Query",
            "Explain statement with an actual run",
            &["plan", "analyze", "statistics", "performance", "timing"],
            ExplainActual,
        ),
        command(
            "Query",
            "Profile result on server",
            &["statistics", "columns", "distinct", "nulls", "quartiles"],
            ProfileOnServer,
        ),
        command("Query", "Export result as CSV", &["save", "csv"], ExportCsv),
        command(
            "Query",
            "Export result as JSON",
            &["save", "json"],
            ExportJson,
        ),
        command("Query", "Format SQL", &["pretty", "indent"], FormatSql),
        command(
            "Query",
            "Open as notebook",
            &["dashboard", "cells", "%%", "report"],
            OpenAsNotebook,
        ),
        command(
            "Query",
            "Copy chart as dashboard plot",
            &["dash", "dashboard", "snippet"],
            CopyAsDashboardPlot,
        ),
    ]
}

fn commands(cx: &App) -> Vec<PaletteCommand> {
    let mut commands = query_commands();
    commands.extend(vec![
        command("Tabs", "New tab", &["open"], NewTab),
        command("Files", "Open file", &["sql", "load"], OpenFile),
        command(
            "Files",
            "Open folder",
            &["directory", "project", "tree"],
            OpenFolder,
        ),
        command(
            "Files",
            "Find in folder",
            &["search", "grep", "text"],
            FindInFolders,
        ),
        command(
            "Files",
            "Add Iceberg catalog",
            &["lake", "lakehouse", "rest", "table", "snapshot", "manifest"],
            AddIcebergCatalog,
        ),
        command("Files", "Save", &["file", "write"], SaveFile),
        command("Files", "Save as", &["file", "write", "copy"], SaveFileAs),
        command(
            "Tabs",
            "Reopen closed tab",
            &["undo", "restore"],
            ReopenClosedTab,
        ),
        command("Tabs", "Close tab", &[], CloseTab),
        command("Tabs", "Next tab", &[], NextTab),
        command("Tabs", "Previous tab", &[], PreviousTab),
        command(
            "Query",
            "Refresh schema",
            &["reload", "tables", "columns", "completion"],
            RefreshSchema,
        ),
        command(
            "Connections",
            "Sign out of Entra ID",
            &["logout", "account", "browser"],
            SignOut,
        ),
        command(
            "Connections",
            "Add connection",
            &["new", "database"],
            AddConnection,
        ),
        command(
            "Query",
            "Query history",
            &["recent", "previous", "earlier"],
            ShowHistory,
        ),
        command(
            "Query",
            "Clear query history",
            &["delete", "forget", "erase"],
            ClearHistory,
        ),
    ]);
    commands.extend(view_commands(cx));
    commands.extend(settings_commands(cx));
    let selected = themes::selected(cx);
    for name in themes::names(cx) {
        let label = if name == selected {
            format!("Theme: {name} (current)")
        } else {
            format!("Theme: {name}")
        };
        commands.push(command(
            "Themes",
            label,
            &["color", "appearance"],
            SelectTheme(name),
        ));
    }
    commands
}

fn view_commands(cx: &App) -> Vec<PaletteCommand> {
    let current_size = settings::get(cx).interface_size;
    let sizes = InterfaceSize::ALL.into_iter().map(|size| {
        let current = if size == current_size {
            " (current)"
        } else {
            ""
        };
        command(
            "View",
            format!("Interface size: {}{current}", size.label()),
            &["zoom", "font", "scale", "text"],
            SelectInterfaceSize(size),
        )
    });
    std::iter::once(command(
        "View",
        "Show or hide the sidebar",
        &["toggle", "panel", "explorer"],
        ToggleSidebar,
    ))
    .chain(sizes)
    .collect()
}

fn settings_commands(cx: &App) -> Vec<PaletteCommand> {
    vec![
        command(
            "Settings",
            if settings::get(cx).vim_mode {
                "Vim mode: turn off"
            } else {
                "Vim mode: turn on"
            },
            &["toggle", "keys"],
            ToggleVimMode,
        ),
        command(
            "Settings",
            if settings::get(cx).explorer_group_by_schema {
                "Explorer: show a flat list"
            } else {
                "Explorer: group by schema"
            },
            &["tree", "schema"],
            ToggleExplorerGrouping,
        ),
        command(
            "Settings",
            "Check for updates",
            &["upgrade", "version", "release", "new"],
            CheckForUpdates,
        ),
        command(
            "Settings",
            "Install querent-cli",
            &["agents", "command line", "terminal", "cli"],
            InstallQuerentCli,
        ),
        command(
            "Settings",
            "What's new",
            &["release notes", "changelog", "version"],
            ShowReleaseNotes,
        ),
        command(
            "Settings",
            "Open settings",
            &["preferences", "options"],
            OpenSettings,
        ),
    ]
}

/// Runs the chosen command after the dialog closes, so tab commands reach the tab.
pub fn open_command_palette(window: &mut Window, cx: &mut App) {
    let previous_focus = window.focused(cx);
    let commands = commands(cx);
    let state = cx.new(|cx| CommandState::new(window, cx));
    let groups = group_items(&commands);
    let actions: Vec<Vec<Box<dyn Action>>> = groups
        .iter()
        .map(|(_, members)| {
            members
                .iter()
                .filter_map(|index| {
                    commands
                        .get(*index)
                        .map(|command| command.action.boxed_clone())
                })
                .collect()
        })
        .collect();
    let group_titles: Vec<(&'static str, Vec<CommandItem>)> = groups
        .into_iter()
        .map(|(title, members)| {
            let items = members
                .into_iter()
                .filter_map(|index| commands.get(index))
                .map(|command| palette_item(command, previous_focus.clone()))
                .collect();
            (title, items)
        })
        .collect();
    let focus_state = state.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let mut palette = Command::new(&state)
            .placeholder("Type a command")
            .max_h(px(420.));
        for (title, items) in &group_titles {
            palette = palette.group(
                CommandGroup::new()
                    .label(*title)
                    .items(items.iter().cloned()),
            );
        }
        let actions = actions
            .iter()
            .map(|group| {
                group
                    .iter()
                    .map(|action| action.boxed_clone())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let previous_focus = previous_focus.clone();
        let palette = palette.on_confirm(move |index, window, cx| {
            let Some(action) = actions
                .get(index.section)
                .and_then(|group| group.get(index.row))
                .map(|action| action.boxed_clone())
            else {
                return;
            };
            window.close_dialog(cx);
            let previous_focus = previous_focus.clone();
            window.defer(cx, move |window, cx| {
                if let Some(focus) = previous_focus {
                    focus.focus(window, cx);
                }
                window.dispatch_action(action, cx);
            });
        });
        dialog.w(px(560.)).p_0().child(palette)
    });
    window.defer(cx, move |window, cx| {
        focus_state.update(cx, |state, cx| state.focus(window, cx));
    });
}

/// Command indexes by group, in first-seen group order.
fn group_items(commands: &[PaletteCommand]) -> Vec<(&'static str, Vec<usize>)> {
    let mut groups: Vec<(&'static str, Vec<usize>)> = Vec::new();
    for (index, command) in commands.iter().enumerate() {
        match groups.iter_mut().find(|(group, _)| *group == command.group) {
            Some((_, members)) => members.push(index),
            None => groups.push((command.group, vec![index])),
        }
    }
    groups
}

/// A row with the command's label and, when it has one, its key binding as
/// seen from where focus was before the palette opened.
fn palette_item(command: &PaletteCommand, focus: Option<FocusHandle>) -> CommandItem {
    let label = command.label.clone();
    let action = command.action.boxed_clone();
    CommandItem::new()
        .label(label.clone())
        .keywords(command.keywords.iter().copied())
        .child(move |window, _| {
            let binding = match &focus {
                Some(focus) => Kbd::binding_for_action_in(&*action, focus, window),
                None => Kbd::binding_for_action(&*action, None, window),
            };
            h_flex()
                .w_full()
                .justify_between()
                .gap_2()
                .child(div().child(label.clone()))
                .children(binding)
        })
}

/// Settings that change while the panel is open apply at once and save to `settings.toml`.
pub fn open_settings(window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let theme_options: Vec<(SharedString, SharedString)> = themes::names(cx)
            .into_iter()
            .map(|name| (name.clone(), name))
            .collect();
        let settings_view = Settings::new("settings").page(
            SettingPage::new("General")
                .default_open(true)
                .group(
                    SettingGroup::new()
                        .title("Appearance")
                        .item(
                            SettingItem::new(
                                "Theme",
                                SettingField::dropdown(
                                    theme_options,
                                    themes::selected,
                                    |name, cx| themes::select(&name, cx),
                                ),
                            )
                            .description(
                                "Built-in Solitude, or a theme from ~/.config/querent/themes.",
                            ),
                        )
                        .item(interface_size_item())
                        .items(cfg!(target_os = "linux").then(system_title_bar_item)),
                )
                .group(
                    SettingGroup::new().title("Editor").item(
                        SettingItem::new(
                            "Vim mode",
                            SettingField::switch(
                                |cx| settings::get(cx).vim_mode,
                                |enabled, cx| {
                                    settings::update(cx, |settings| settings.vim_mode = enabled);
                                    cx.refresh_windows();
                                },
                            ),
                        )
                        .description("Normal, insert and visual modes in the SQL editor."),
                    ),
                )
                .group(results_group())
                .group(formatter_group())
                .group(
                    SettingGroup::new().title("Object explorer").item(
                        SettingItem::new(
                            "Group by schema",
                            SettingField::switch(
                                |cx| settings::get(cx).explorer_group_by_schema,
                                |enabled, cx| {
                                    settings::update(cx, |settings| {
                                        settings.explorer_group_by_schema = enabled;
                                    });
                                    cx.refresh_windows();
                                },
                            ),
                        )
                        .description("Schema folders, or schema.name in one list."),
                    ),
                )
                .group(
                    SettingGroup::new()
                        .title("Updates")
                        .item(
                            SettingItem::new(
                                "Check for updates",
                                SettingField::switch(
                                    |cx| settings::get(cx).check_for_updates,
                                    |enabled, cx| {
                                        settings::update(cx, |settings| {
                                            settings.check_for_updates = enabled;
                                        });
                                    },
                                ),
                            )
                            .description(
                                "Ask GitHub for a newer release at startup; installing always asks first.",
                            ),
                        )
                        .item(querent_cli_item()),
                ),
        );
        dialog
            .title("Settings")
            .w(px(720.))
            .h(px(480.))
            .child(settings_view)
    });
}

fn querent_cli_item() -> SettingItem {
    SettingItem::new(
        "querent-cli",
        SettingField::render(|_, _, cx| {
            let installed = settings::get(cx).querent_cli_path.is_some();
            Button::new("install-querent-cli")
                .small()
                .label(if installed { "Reinstall" } else { "Install" })
                .on_click(|_, window, cx| crate::updater::install_cli(window, cx))
        }),
    )
    .description(
        "The command line coding agents use. Installs into ~/.local/bin (Linux) or %LOCALAPPDATA%\\Programs\\Querent (Windows); updates replace it.",
    )
}

fn system_title_bar_item() -> SettingItem {
    SettingItem::new(
        "System title bar",
        SettingField::switch(
            |cx| settings::get(cx).system_title_bar,
            |enabled, cx| {
                settings::update(cx, |settings| settings.system_title_bar = enabled);
                let decorations = crate::workspace::window_decorations(cx);
                for handle in cx.windows() {
                    let applied = handle.update(cx, |_, window, _| {
                        window.request_decorations(decorations);
                    });
                    if let Err(error) = applied {
                        tracing::debug!(%error, "window closed before its decorations changed");
                    }
                }
            },
        ),
    )
    .description("The window manager draws the title bar and frame instead of Querent.")
}

fn interface_size_item() -> SettingItem {
    let options = InterfaceSize::ALL
        .map(|size| (size.label().into(), size.label().into()))
        .to_vec();
    SettingItem::new(
        "Interface size",
        SettingField::dropdown(
            options,
            |cx| settings::get(cx).interface_size.label().into(),
            |label: SharedString, cx| {
                let chosen = InterfaceSize::ALL
                    .into_iter()
                    .find(|size| size.label() == label.as_ref());
                if let Some(size) = chosen {
                    themes::select_interface_size(size, cx);
                }
            },
        ),
    )
    .description("Text, icons and controls.")
}

fn formatter_group() -> SettingGroup {
    let choices = |values: &[&str]| -> Vec<(SharedString, SharedString)> {
        values
            .iter()
            .map(|value| (SharedString::from(*value), SharedString::from(*value)))
            .collect()
    };
    SettingGroup::new()
        .title("Formatter")
        .description("Format SQL (ctrl-shift-f) formats the selection, or the whole tab.")
        .item(SettingItem::new(
            "Keywords",
            SettingField::dropdown(
                choices(&["upper", "lower", "preserve"]),
                |cx| {
                    SharedString::from(match settings::get(cx).formatter.keyword_case {
                        KeywordCase::Upper => "upper",
                        KeywordCase::Lower => "lower",
                        KeywordCase::Preserve => "preserve",
                    })
                },
                |value, cx| {
                    let case = match value.as_ref() {
                        "lower" => KeywordCase::Lower,
                        "preserve" => KeywordCase::Preserve,
                        _ => KeywordCase::Upper,
                    };
                    settings::update(cx, |settings| settings.formatter.keyword_case = case);
                },
            ),
        ))
        .item(SettingItem::new(
            "Indent",
            SettingField::dropdown(
                choices(&["2", "4", "8"]),
                |cx| SharedString::from(settings::get(cx).formatter.indent.to_string()),
                |value, cx| {
                    if let Ok(indent) = value.parse() {
                        settings::update(cx, |settings| settings.formatter.indent = indent);
                    }
                },
            ),
        ))
        .item(SettingItem::new(
            "Blank lines between statements",
            SettingField::dropdown(
                choices(&["1", "2", "3"]),
                |cx| {
                    SharedString::from(
                        settings::get(cx)
                            .formatter
                            .lines_between_statements
                            .to_string(),
                    )
                },
                |value, cx| {
                    if let Ok(lines) = value.parse() {
                        settings::update(cx, |settings| {
                            settings.formatter.lines_between_statements = lines;
                        });
                    }
                },
            ),
        ))
        .item(
            SettingItem::new(
                "Use the language server",
                SettingField::switch(
                    |cx| settings::get(cx).format_with_language_server,
                    |enabled, cx| {
                        settings::update(cx, |settings| {
                            settings.format_with_language_server = enabled;
                        });
                    },
                ),
            )
            .description(
                "When the connection has one that formats; see language_servers in settings.toml.",
            ),
        )
}

fn results_group() -> SettingGroup {
    let choices: Vec<(SharedString, SharedString)> =
        ["1000", "10000", "50000", "200000", "1000000", "unlimited"]
            .iter()
            .map(|value| (SharedString::from(*value), SharedString::from(*value)))
            .collect();
    let statement_ends: Vec<(SharedString, SharedString)> = [
        ("semicolon", "At ; or GO only"),
        ("blank_line", "Also at a blank line"),
    ]
    .iter()
    .map(|(value, label)| (SharedString::from(*value), SharedString::from(*label)))
    .collect();
    SettingGroup::new()
        .title("Results")
        .item(
            SettingItem::new(
                "Ctrl+Enter runs up to",
                SettingField::dropdown(
                    statement_ends,
                    |cx| match settings::get(cx).run_statement_ends_at {
                        StatementEnd::Semicolon => SharedString::from("semicolon"),
                        StatementEnd::BlankLine => SharedString::from("blank_line"),
                    },
                    |value, cx| {
                        let end = match value.as_ref() {
                            "blank_line" => StatementEnd::BlankLine,
                            _ => StatementEnd::Semicolon,
                        };
                        settings::update(cx, |settings| settings.run_statement_ends_at = end);
                    },
                ),
            )
            .description("With ; or GO only, a statement is never cut short, such as a delete before its where on a later line."),
        )
        .item(
        SettingItem::new(
            "Row limit",
            SettingField::dropdown(
                choices,
                |cx| match settings::get(cx).row_limit {
                    0 => SharedString::from("unlimited"),
                    limit => SharedString::from(limit.to_string()),
                },
                |value, cx| {
                    let limit = if value.as_ref() == "unlimited" {
                        Some(0)
                    } else {
                        value.parse().ok()
                    };
                    if let Some(limit) = limit {
                        settings::update(cx, |settings| settings.row_limit = limit);
                    }
                },
            ),
        )
        .description("Rows kept per result; a cut result offers to run again without the limit."),
    )
}
