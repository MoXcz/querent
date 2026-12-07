use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::command::{Command, CommandItem, CommandState};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, TitleBar, WindowExt as _, h_flex, h_resizable,
    resizable_panel, v_flex,
};
use gpui_kit::{
    Action, App, AppContext as _, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle,
    Focusable as _, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, Render, SharedString, Styled as _, Subscription, Task, Window,
    WindowDecorations, actions, div, prelude::FluentBuilder as _, px, rems,
};

use crate::command_palette::{self, OpenCommandPalette, OpenSettings};
use crate::connection_form::ConnectionForm;
use crate::connections::{self, SavedConnection};
use crate::dbt_explorer::{DbtEvent, DbtExplorer, Relation};
use crate::file_explorer::{FileExplorer, FileExplorerEvent};
use crate::find_in_folder::{FindEvent, FindInFolder};
use crate::folders;
use crate::history::{self, HistoryEntry};
use crate::iceberg_explorer::{IcebergEvent, IcebergExplorer};
use crate::lsp_servers::{self, LspServers, ServerStatus};
use crate::object_explorer::{ExplorerEvent, FocusAfterUse, ObjectExplorer};
use crate::query_tab::{ConnectionFields, FileText, QueryTab, TabEvent, read_sql_file};
use crate::release_notes::LastStart;
use crate::session::{self, SavedTab, Session, SidebarView, SidebarVisibility};
use crate::sidebar_tree::{SidebarTree, TreeStep};
use crate::tokio_bridge;

pub const WORKSPACE_CONTEXT: &str = "Workspace";
/// The sidebar's rows while the keyboard is on them.
pub const SIDEBAR_TREE_CONTEXT: &str = "SidebarTree";

actions!(
    querent,
    [
        /// Open a new query tab with the current tab's connection.
        NewTab,
        /// Close the current tab and cancel its running query.
        CloseTab,
        /// Switch to the next tab.
        NextTab,
        /// Switch to the previous tab.
        PreviousTab,
        /// Open the dialog to add a connection.
        AddConnection,
        /// Show earlier runs on the current tab's connection.
        ShowHistory,
        /// Open `.sql` files, each in a tab.
        OpenFile,
        /// Bring back the tab closed last.
        ReopenClosedTab,
        /// Open a folder in the sidebar's file tree.
        OpenFolder,
        /// Search the text of the files in the open folders.
        FindInFolders,
        /// Add an Iceberg REST catalog to the sidebar.
        AddIcebergCatalog,
        /// Show or hide the sidebar.
        ToggleSidebar,
        /// Open or close the sidebar row the keyboard is on.
        ActivateTreeRow,
        /// Go from the sidebar back to the tab.
        LeaveSidebar
    ]
);

/// Move the keyboard along the sidebar's rows.
#[derive(Action, Debug, Clone, PartialEq, Eq)]
#[action(namespace = querent, no_json)]
pub struct StepInTree(pub TreeStep);

/// What to do once a file is open in a tab.
#[derive(Debug, Clone, Copy, Default)]
struct FileOpening {
    run: bool,
    /// 1-based line to put the cursor on.
    line: Option<usize>,
}

struct OpenTab {
    view: Entity<QueryTab>,
    /// Running when last observed, so the start of a run is seen once.
    was_running: bool,
    _observation: Subscription,
    _events: Subscription,
}

pub struct Workspace {
    tabs: Vec<OpenTab>,
    active_index: usize,
    next_tab_number: usize,
    explorer: Entity<ObjectExplorer>,
    _explorer_subscription: Subscription,
    file_explorer: Entity<FileExplorer>,
    _file_explorer_subscription: Subscription,
    dbt_explorer: Entity<DbtExplorer>,
    _dbt_subscription: Subscription,
    iceberg_explorer: Entity<IcebergExplorer>,
    _iceberg_subscription: Subscription,
    sidebar: SidebarView,
    sidebar_visibility: SidebarVisibility,
    sidebar_focus: FocusHandle,
    _sidebar_blur: Subscription,
    /// "Write a query" hid the first-run screen.
    first_run_dismissed: bool,
    _connections_observation: Subscription,
    /// The open Find in Folder dialog's events.
    find_subscription: Option<Subscription>,
    open_folder_task: Option<Task<()>>,
    _servers_observation: Subscription,
    _quit_subscription: Subscription,
    /// Pending session write; tabs notify often, so writes are batched.
    session_save: Option<Task<()>>,
    last_saved: Option<Session>,
    /// Tabs closed in this run, the latest last, for `ReopenClosedTab`.
    closed_tabs: Vec<SavedTab>,
    open_file_task: Option<Task<()>>,
    _activation: Subscription,
    /// The user agreed to close the window with transactions open.
    close_confirmed: bool,
    _sign_in_prompts: Option<Task<()>>,
    _startup_notices: Task<()>,
    /// Answers `querent-cli open`; dropping it removes the endpoint file.
    agents: Option<(crate::handoff::Listening, Task<()>)>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let explorer = cx.new(|cx| ObjectExplorer::new(window, cx));
        let explorer_subscription = cx.subscribe_in(&explorer, window, Self::on_explorer_event);
        let file_explorer = cx.new(|cx| FileExplorer::new(window, cx));
        let file_explorer_subscription =
            cx.subscribe_in(&file_explorer, window, Self::on_file_explorer_event);
        let dbt_explorer = cx.new(|cx| DbtExplorer::new(window, cx));
        let dbt_subscription = cx.subscribe_in(&dbt_explorer, window, Self::on_dbt_event);
        let iceberg_explorer = cx.new(|_| IcebergExplorer::new());
        let iceberg_subscription =
            cx.subscribe_in(&iceberg_explorer, window, Self::on_iceberg_event);
        let sidebar_focus = cx.focus_handle();
        let sidebar_blur = cx.on_blur(&sidebar_focus, window, |workspace, _, cx| {
            workspace.each_tree(TreeCommand::Clear, cx);
        });
        let mut workspace = Self {
            tabs: Vec::new(),
            active_index: 0,
            next_tab_number: 1,
            explorer,
            _explorer_subscription: explorer_subscription,
            file_explorer,
            _file_explorer_subscription: file_explorer_subscription,
            dbt_explorer,
            _dbt_subscription: dbt_subscription,
            iceberg_explorer,
            _iceberg_subscription: iceberg_subscription,
            sidebar: SidebarView::default(),
            sidebar_visibility: SidebarVisibility::default(),
            sidebar_focus,
            _sidebar_blur: sidebar_blur,
            first_run_dismissed: false,
            // The first connection ends the first-run screen.
            _connections_observation: cx
                .observe_global::<connections::ConnectionStore>(|_, cx| cx.notify()),
            find_subscription: None,
            open_folder_task: None,
            // The status line shows the active tab's language server.
            _servers_observation: cx.observe_global::<LspServers>(|_, cx| cx.notify()),
            _quit_subscription: cx.on_app_quit(Self::on_quit),
            session_save: None,
            last_saved: None,
            closed_tabs: Vec::new(),
            open_file_task: None,
            // Coming back from another program is when a file may have changed.
            _activation: cx.observe_window_activation(window, |workspace, window, cx| {
                if window.is_window_active()
                    && let Some(tab) = workspace.active_tab().cloned()
                {
                    tab.update(cx, |tab, cx| tab.check_file_on_disk(window, cx));
                }
            }),
            close_confirmed: false,
            _sign_in_prompts: crate::sign_in::show_prompts(window, cx),
            _startup_notices: Self::show_startup_notices(window, cx),
            agents: None,
        };
        crate::updater::check_on_start(window, cx);
        workspace.listen_for_agents(window, cx);
        // Closing the last window may drop the workspace before quit hooks run.
        let closing = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            closing.upgrade().is_none_or(|workspace| {
                workspace.update(cx, |workspace, cx| {
                    workspace.confirm_window_close(window, cx)
                })
            })
        });
        let saved = session::load(cx);
        let last_start = match &saved {
            None => LastStart::None,
            Some(Session {
                last_version: None, ..
            }) => LastStart::Unrecorded,
            Some(Session {
                last_version: Some(version),
                ..
            }) => LastStart::Version(version),
        };
        if let Some(notes) = crate::release_notes::notes_after_update(last_start) {
            Self::show_release_notes_soon(notes, window, cx);
        }
        if let Some(saved) = saved {
            let updated =
                saved.last_version.as_deref() != Some(crate::release_notes::CURRENT_VERSION);
            workspace.restore(saved, window, cx);
            if updated {
                // Record the new version now, so the notes show once even after a crash.
                workspace.last_saved = None;
                workspace.schedule_session_save(cx);
            }
            return workspace;
        }
        let first_connection = connections::names(cx).into_iter().next();
        let fields = ConnectionFields {
            connection: first_connection.clone(),
            database: String::new(),
        };
        workspace.open_tab(fields, window, cx);
        if let (Some(name), Some(tab)) = (first_connection, workspace.active_tab().cloned()) {
            tab.update(cx, |tab, cx| tab.use_connection(&name, window, cx));
        }
        workspace
    }

    fn show_release_notes_soon(notes: String, window: &mut Window, cx: &mut Context<Self>) {
        // Shown from a task: the window has no dialog layer until it is open.
        cx.spawn_in(window, async move |_, cx| {
            let shown = cx.update(|window, cx| crate::release_notes::show(Some(notes), window, cx));
            if let Err(error) = shown {
                tracing::debug!(%error, "window closed before the release notes showed");
            }
        })
        .detach();
    }

    /// Offers the last crash's report, and says once which config file is not
    /// being saved, so changes are not lost unnoticed.
    fn show_startup_notices(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let unsaved: Vec<&str> = [
            ("settings.toml", crate::settings::are_saved(cx)),
            ("connections.toml", connections::are_saved(cx)),
        ]
        .into_iter()
        .filter_map(|(file, saved)| (!saved).then_some(file))
        .collect();
        // Shown from a task: the window has no notification layer until it is open.
        cx.spawn_in(window, async move |_, cx| {
            if cx.update(crate::crash::show_pending).is_err() {
                return;
            }
            for file in unsaved {
                let shown = cx.update(|window, cx| {
                    window.push_notification(
                        format!(
                            "{file} could not be read or written, so changes are not saved in this session. Fix or remove the file and restart."
                        ),
                        cx,
                    );
                });
                if shown.is_err() {
                    return;
                }
            }
        })
    }

    /// Reopens the saved tabs; a connection deleted since is left unset.
    fn restore(&mut self, saved: Session, window: &mut Window, cx: &mut Context<Self>) {
        let active = saved.active;
        self.sidebar = saved.sidebar;
        self.sidebar_visibility = saved.sidebar_visibility;
        self.file_explorer
            .update(cx, |explorer, cx| explorer.restore(saved.folders, cx));
        self.dbt_explorer.update(cx, |explorer, _| {
            explorer.set_preview_databases(saved.dbt_databases);
        });
        self.sync_dbt_folders(cx);
        self.iceberg_explorer.update(cx, |explorer, cx| {
            explorer.restore(saved.iceberg_catalogs, cx);
        });
        self.explorer.update(cx, |explorer, cx| {
            explorer.set_collapsed_groups(saved.collapsed_groups, cx);
        });
        for tab in saved.tabs {
            self.open_saved_tab(tab, window, cx);
        }
        self.activate(active.min(self.tabs.len().saturating_sub(1)), window, cx);
        self.last_saved = Some(self.session(cx));
    }

    /// Opens a tab as it was saved; a connection deleted since is left unset.
    fn open_saved_tab(&mut self, tab: SavedTab, window: &mut Window, cx: &mut Context<Self>) {
        // Two tabs on one file would overwrite each other's saves: the text
        // comes back, without its file.
        let file = tab.file.filter(|file| {
            !self
                .tabs
                .iter()
                .any(|open| open.view.read(cx).file() == Some(file.as_path()))
        });
        let connection = tab
            .connection
            .filter(|name| connections::find(cx, name).is_some())
            .map(SharedString::from);
        self.open_tab(
            ConnectionFields {
                connection,
                database: tab.database,
            },
            window,
            cx,
        );
        if let Some(view) = self.active_tab().cloned() {
            view.update(cx, |view, cx| {
                view.set_sql(&tab.sql, window, cx);
                if let Some(file) = file {
                    view.restore_file(file, tab.modified, cx);
                }
            });
        }
    }

    fn reopen_closed_tab(
        &mut self,
        _: &ReopenClosedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.closed_tabs.pop() {
            Some(tab) => self.open_saved_tab(tab, window, cx),
            None => window.push_notification("No closed tab to reopen.", cx),
        }
    }

    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Open".into()),
        });
        self.open_file_task = Some(cx.spawn_in(window, async move |this, cx| {
            let paths = match chosen.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "open dialog failed");
                    return;
                }
            };
            let opened = this.update_in(cx, |_, window, cx| {
                Self::open_paths(paths, FileOpening::default(), window, cx);
            });
            if let Err(error) = opened {
                tracing::debug!(%error, "workspace closed before the files were chosen");
            }
        }));
    }

    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Open Folder".into()),
        });
        self.open_folder_task = Some(cx.spawn_in(window, async move |this, cx| {
            let paths = match chosen.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "open folder dialog failed");
                    return;
                }
            };
            let opened = this.update(cx, |this, cx| {
                for path in paths {
                    this.show_folder(path, cx);
                }
            });
            if let Err(error) = opened {
                tracing::debug!(%error, "workspace closed before the folder was chosen");
            }
        }));
    }

    fn show_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.file_explorer
            .update(cx, |explorer, cx| explorer.open_folder(path, cx));
        self.sync_dbt_folders(cx);
        self.reveal_sidebar(SidebarView::Files);
        self.schedule_session_save(cx);
        cx.notify();
    }

    fn reveal_sidebar(&mut self, view: SidebarView) {
        self.sidebar = view;
        self.sidebar_visibility = SidebarVisibility::Shown;
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visibility = match self.sidebar_visibility {
            SidebarVisibility::Shown => {
                // Focus left in a hidden view would cut the workspace off from its keys.
                if let Some(tab) = self.active_tab() {
                    tab.read(cx).editor_focus_handle(cx).focus(window, cx);
                }
                SidebarVisibility::Hidden
            }
            SidebarVisibility::Hidden => SidebarVisibility::Shown,
        };
        self.schedule_session_save(cx);
        cx.notify();
    }

    fn on_tab_event(
        &mut self,
        tab: &Entity<QueryTab>,
        event: TabEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (event, self.sidebar_visibility) {
            (TabEvent::FocusSidebar | TabEvent::NextWindow, SidebarVisibility::Shown) => {
                self.sidebar_focus.focus(window, cx);
                self.each_tree(TreeCommand::Enter, cx);
            }
            (TabEvent::NextWindow, SidebarVisibility::Hidden) => {
                tab.update(cx, |tab, cx| tab.focus_editor(window, cx));
            }
            (TabEvent::FocusSidebar, SidebarVisibility::Hidden) => {}
        }
    }

    fn leave_sidebar(&mut self, _: &LeaveSidebar, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab().cloned() {
            tab.update(cx, |tab, cx| tab.focus_last_window(window, cx));
        }
    }

    /// Runs a keyboard command on the tree the sidebar shows; clearing reaches all of them.
    fn each_tree(&mut self, command: TreeCommand, cx: &mut Context<Self>) {
        let reaches = |view| self.sidebar == view || command == TreeCommand::Clear;
        if reaches(SidebarView::Files) {
            self.file_explorer
                .update(cx, |tree, cx| command.run(tree, cx));
        }
        if reaches(SidebarView::Dbt) {
            self.dbt_explorer
                .update(cx, |tree, cx| command.run(tree, cx));
        }
        if reaches(SidebarView::Iceberg) {
            self.iceberg_explorer
                .update(cx, |tree, cx| command.run(tree, cx));
        }
        if reaches(SidebarView::Database) {
            self.explorer.update(cx, |tree, cx| command.run(tree, cx));
        }
    }

    fn find_in_folders(&mut self, _: &FindInFolders, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.file_explorer.read(cx).folder_paths();
        self.open_find_dialog(roots, window, cx);
    }

    fn open_find_dialog(
        &mut self,
        roots: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if roots.is_empty() {
            window.push_notification("Open a folder to search its files.", cx);
            return;
        }
        let find = cx.new(|cx| FindInFolder::new(roots, window, cx));
        self.find_subscription = Some(cx.subscribe_in(
            &find,
            window,
            |_, _, event: &FindEvent, window, cx| match event {
                FindEvent::Open { path, line } => {
                    window.close_dialog(cx);
                    let opening = FileOpening {
                        run: false,
                        line: Some(*line),
                    };
                    Self::open_paths(vec![path.clone()], opening, window, cx);
                }
            },
        ));
        let focus = find.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("Find in folder")
                .w(px(760.))
                .child(find.clone())
        });
        window.defer(cx, move |window, cx| {
            focus.update(cx, |find, cx| find.focus_input(window, cx));
        });
    }

    fn on_file_explorer_event(
        &mut self,
        _: &Entity<FileExplorer>,
        event: &FileExplorerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FileExplorerEvent::Open { path, run } => {
                let opening = FileOpening {
                    run: *run,
                    line: None,
                };
                Self::open_paths(vec![path.clone()], opening, window, cx);
            }
            FileExplorerEvent::Renamed { from, to } => {
                for tab in &self.tabs {
                    let moved = tab
                        .view
                        .read(cx)
                        .file()
                        .and_then(|file| folders::renamed_path(file, from, to));
                    if let Some(path) = moved {
                        tab.view.update(cx, |tab, cx| tab.move_file(path, cx));
                    }
                }
            }
            FileExplorerEvent::Deleted(path) => {
                for tab in &self.tabs {
                    let deleted = tab
                        .view
                        .read(cx)
                        .file()
                        .is_some_and(|file| file.starts_with(path));
                    if deleted {
                        tab.view.update(cx, QueryTab::forget_saved_state);
                    }
                }
            }
            FileExplorerEvent::FindInFolders(roots) => {
                self.open_find_dialog(roots.clone(), window, cx);
            }
            FileExplorerEvent::OpenFolder => self.open_folder(&OpenFolder, window, cx),
            FileExplorerEvent::FoldersChanged => {
                self.sync_dbt_folders(cx);
                self.schedule_session_save(cx);
            }
        }
    }

    fn sync_dbt_folders(&self, cx: &mut Context<Self>) {
        let folders = self.file_explorer.read(cx).folder_paths();
        self.dbt_explorer
            .update(cx, |explorer, cx| explorer.set_folders(folders, cx));
    }

    /// The connection a dbt project's queries use: its folder's last one, else the active tab's.
    fn project_fields(&self, project: &Path, cx: &App) -> ConnectionFields {
        self.file_explorer
            .read(cx)
            .fields_for(project)
            .or_else(|| {
                self.active_tab()
                    .map(|tab| tab.read(cx).connection_fields(cx))
            })
            .unwrap_or_default()
    }

    fn on_dbt_event(
        &mut self,
        _: &Entity<DbtExplorer>,
        event: &DbtEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DbtEvent::OpenFile(path) => {
                Self::open_paths(vec![path.clone()], FileOpening::default(), window, cx);
            }
            DbtEvent::OpenSql {
                project,
                sql,
                database,
                run,
            } => {
                let fields = self.project_fields(project, cx);
                self.open_query_tab(fields, database.as_deref(), sql, *run, window, cx);
            }
            DbtEvent::SelectTop { project, relation } => {
                let fields = self.project_fields(project, cx);
                let dialect = fields
                    .connection
                    .as_ref()
                    .and_then(|name| connections::find(cx, name))
                    .map_or(sql_db::Dialect::TSql, SavedConnection::dialect);
                let sql = sql_db::select_script(
                    dialect,
                    &relation_object(relation),
                    None,
                    Some(SELECT_TOP_ROWS),
                );
                self.open_query_tab(fields, Some(&relation.database), &sql, true, window, cx);
            }
            DbtEvent::ShowInDatabase { project, relation } => {
                let Some(connection) = self.project_fields(project, cx).connection else {
                    window.push_notification(
                        "Pick a connection in a tab, or run a file from this folder, to show it in the database.",
                        cx,
                    );
                    return;
                };
                self.reveal_sidebar(SidebarView::Database);
                let object = relation_object(relation);
                self.explorer.update(cx, |explorer, cx| {
                    explorer.reveal(
                        connection,
                        relation.database.clone().into(),
                        &object,
                        window,
                        cx,
                    );
                });
                self.schedule_session_save(cx);
                cx.notify();
            }
            DbtEvent::ProjectsChanged => {
                self.schedule_session_save(cx);
                cx.notify();
            }
        }
    }

    fn on_iceberg_event(
        &mut self,
        _: &Entity<IcebergExplorer>,
        event: &IcebergEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            IcebergEvent::ShowResult { title, result } => {
                self.open_tab(ConnectionFields::default(), window, cx);
                let Some(tab) = self.active_tab().cloned() else {
                    return;
                };
                tab.update(cx, |tab, cx| {
                    tab.set_sql(&format!("-- Iceberg: {title}\n"), window, cx);
                    tab.show_output(result.clone(), cx);
                });
            }
            IcebergEvent::CatalogsChanged => {
                self.schedule_session_save(cx);
                cx.notify();
            }
        }
    }

    fn add_iceberg_catalog(
        &mut self,
        _: &AddIcebergCatalog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal_sidebar(SidebarView::Iceberg);
        self.iceberg_explorer.update(cx, |_, cx| {
            IcebergExplorer::ask_catalog(None, window, cx);
        });
        self.schedule_session_save(cx);
        cx.notify();
    }

    fn open_query_tab(
        &mut self,
        fields: ConnectionFields,
        database: Option<&str>,
        sql: &str,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_tab(fields, window, cx);
        let Some(tab) = self.active_tab().cloned() else {
            return;
        };
        tab.update(cx, |tab, cx| {
            if let Some(database) = database {
                tab.set_database(database, window, cx);
            }
            tab.set_sql(sql, window, cx);
            if run {
                tab.run_everything(window, cx);
            }
        });
    }

    /// When a run starts, notes the tab's connection on its file's folder for the next file opened there.
    fn remember_folder_connection(&mut self, view: &Entity<QueryTab>, cx: &mut Context<Self>) {
        let running = view.read(cx).is_running();
        let Some(open) = self.tabs.iter_mut().find(|tab| tab.view == *view) else {
            return;
        };
        let started = running && !open.was_running;
        open.was_running = running;
        if !started {
            return;
        }
        let tab = view.read(cx);
        let Some(file) = tab.file().map(Path::to_path_buf) else {
            return;
        };
        let fields = tab.connection_fields(cx);
        self.file_explorer.update(cx, |explorer, _| {
            explorer.remember_connection(&file, &fields);
        });
    }

    /// Files and folders named when Querent was started.
    pub fn open_command_line(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        Self::open_paths(paths, FileOpening::default(), window, cx);
    }

    /// Reads each file off the UI thread and shows it in a tab; a folder opens in the file tree.
    fn open_paths(
        paths: Vec<PathBuf>,
        opening: FileOpening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (dashboards, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths
            .into_iter()
            .partition(|path| crate::dashboard::is_dashboard(path));
        for path in dashboards {
            crate::dashboard::open(crate::dashboard::DashSource::File(path), cx);
        }
        // Detached: a second drop must not stop the files of the first.
        cx.spawn_in(window, async move |this, cx| {
            for path in paths {
                let read = cx
                    .background_executor()
                    .spawn({
                        let path = path.clone();
                        async move { (!path.is_dir()).then(|| read_sql_file(&path)) }
                    })
                    .await;
                let shown = this.update_in(cx, |this, window, cx| match read {
                    None => this.show_folder(path, cx),
                    Some(Ok(file)) => this.show_file(path, &file, opening, window, cx),
                    Some(Err(message)) => notify_error(message, window, cx),
                });
                if shown.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Shows `path` in its tab, or a blank or new one on its folder's last connection.
    fn show_file(
        &mut self,
        path: PathBuf,
        file: &FileText,
        opening: FileOpening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_open = self
            .tabs
            .iter()
            .position(|tab| tab.view.read(cx).file() == Some(path.as_path()));
        if let Some(index) = already_open {
            self.activate(index, window, cx);
        } else {
            let folder_fields = self.file_explorer.read(cx).fields_for(&path);
            let blank = self
                .active_tab()
                .is_some_and(|tab| tab.read(cx).is_blank(cx));
            if blank {
                if let (Some(fields), Some(tab)) = (&folder_fields, self.active_tab().cloned()) {
                    tab.update(cx, |tab, cx| tab.use_fields(fields, window, cx));
                }
            } else {
                let fields = folder_fields
                    .or_else(|| {
                        self.active_tab()
                            .map(|tab| tab.read(cx).connection_fields(cx))
                    })
                    .unwrap_or_default();
                self.open_tab(fields, window, cx);
            }
            if let Some(tab) = self.active_tab().cloned() {
                tab.update(cx, |tab, cx| tab.open_file(path, file, window, cx));
            }
        }
        let Some(tab) = self.active_tab().cloned() else {
            return;
        };
        tab.update(cx, |tab, cx| {
            if let Some(line) = opening.line {
                tab.go_to_line(line, window, cx);
            }
            if opening.run {
                tab.run_everything(window, cx);
            }
        });
    }

    /// Cancels every running query on its server and waits briefly for the
    /// cancels to land: ending the process alone leaves PostgreSQL and
    /// Snowflake statements running.
    fn stop_queries_for_quit(&self, cx: &App) {
        let mut finished: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.view.read(cx).cancel_for_quit())
            .collect();
        if finished.is_empty() {
            return;
        }
        tokio_bridge::block_on_for(cx, QUIT_CANCEL_WAIT, async move {
            for run in &mut finished {
                // An error means the sender is gone: the run has ended.
                while run.changed().await.is_ok() {}
            }
        });
    }

    fn session(&self, cx: &App) -> Session {
        Session {
            tabs: self
                .tabs
                .iter()
                .map(|tab| tab.view.read(cx).saved_tab(cx))
                .collect(),
            active: self.active_index,
            folders: self.file_explorer.read(cx).saved_folders(),
            sidebar: self.sidebar,
            sidebar_visibility: self.sidebar_visibility,
            last_version: Some(crate::release_notes::CURRENT_VERSION.to_owned()),
            dbt_databases: self.dbt_explorer.read(cx).preview_databases(),
            iceberg_catalogs: self.iceberg_explorer.read(cx).saved_catalogs(),
            collapsed_groups: self.explorer.read(cx).collapsed_groups(),
        }
    }

    /// Saves the session a moment after the last change, skipping unchanged ones.
    fn schedule_session_save(&mut self, cx: &mut Context<Self>) {
        if self.session_save.is_some() {
            return;
        }
        self.session_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SESSION_SAVE_DELAY).await;
            let saved = this.update(cx, |this, cx| {
                this.session_save = None;
                let current = this.session(cx);
                if this.last_saved.as_ref() != Some(&current) {
                    session::save(&current, cx);
                    this.last_saved = Some(current);
                }
            });
            if let Err(error) = saved {
                tracing::debug!(%error, "workspace closed before saving the session");
            }
        }));
    }

    fn show_history(&mut self, _: &ShowHistory, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = self
            .active_tab()
            .and_then(|tab| tab.read(cx).connection_fields(cx).connection)
        else {
            window.push_notification("Pick a connection to see its history.", cx);
            return;
        };
        let entries = history::for_connection(cx, &connection);
        if entries.is_empty() {
            window.push_notification(format!("No queries run on {connection} yet."), cx);
            return;
        }
        let now = history::now();
        let items: Vec<CommandItem> = entries
            .iter()
            .map(|entry| history_item(entry, now))
            .collect();
        let entries: std::rc::Rc<[HistoryEntry]> = entries.into();
        let state = cx.new(|cx| CommandState::new(window, cx));
        let focus_state = state.clone();
        let workspace = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let entries = entries.clone();
            let workspace = workspace.clone();
            let connection = connection.clone();
            let list = Command::new(&state)
                .placeholder("Search earlier queries")
                .max_h(px(460.))
                .items(items.iter().cloned())
                .on_confirm(move |index, window, cx| {
                    let Some(entry) = entries.get(index.row).cloned() else {
                        return;
                    };
                    window.close_dialog(cx);
                    let fields = ConnectionFields {
                        connection: Some(connection.clone()),
                        database: entry.database,
                    };
                    let opened = workspace.update(cx, |workspace, cx| {
                        workspace.open_tab(fields, window, cx);
                        if let Some(tab) = workspace.active_tab().cloned() {
                            tab.update(cx, |tab, cx| tab.set_sql(&entry.sql, window, cx));
                        }
                    });
                    if let Err(error) = opened {
                        tracing::debug!(%error, "workspace closed while history was open");
                    }
                });
            dialog.title("Query history").w(px(720.)).p_0().child(list)
        });
        window.defer(cx, move |window, cx| {
            focus_state.update(cx, |state, cx| state.focus(window, cx));
        });
    }

    /// Asks for a group name, then passes the trimmed, non-empty name to `done`.
    fn ask_group_name(
        title: &'static str,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl Fn(String, &mut Window, &mut App) + 'static,
    ) {
        let groups = connections::group_names(cx).join(", ");
        let current = current.to_owned();
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Prod, Dev, Clients, Agents…");
            input.set_value(current, window, cx);
            input
        });
        let focus = input.clone();
        let done = std::rc::Rc::new(done);
        window.open_dialog(cx, move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let input = input.clone();
            let done = done.clone();
            let existing = (!groups.is_empty()).then(|| {
                div().text_xs().text_color(muted).child(format!(
                    "Existing groups: {groups}. Using one of these names joins it."
                ))
            });
            dialog
                .title(title)
                .w(px(420.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(Input::new(&input))
                        .children(existing),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new().child(Button::new("ok").label("Save").primary()),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let Some(group) =
                        sql_config::connections::group_name(Some(&input.read(cx).value()))
                    else {
                        window.push_notification("Enter a group name.", cx);
                        return false;
                    };
                    done(group, window, cx);
                    true
                })
        });
        window.defer(cx, move |window, cx| {
            focus.update(cx, |input, cx| input.focus(window, cx));
        });
    }

    fn on_explorer_event(
        &mut self,
        _: &Entity<ObjectExplorer>,
        event: &ExplorerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ExplorerEvent::UseConnection {
                connection,
                database,
                focus,
            } => {
                self.use_connection_in_active_tab(connection, *focus, window, cx);
                if let (Some(database), Some(tab)) = (database, self.active_tab().cloned()) {
                    tab.update(cx, |tab, cx| tab.set_database(database, window, cx));
                }
            }
            ExplorerEvent::OpenQuery {
                connection,
                database,
                sql,
                run,
            } => {
                self.open_tab(
                    ConnectionFields {
                        connection: Some(connection.clone()),
                        database: database.to_string(),
                    },
                    window,
                    cx,
                );
                if let Some(tab) = self.active_tab().cloned() {
                    tab.update(cx, |tab, cx| {
                        tab.set_database(database, window, cx);
                        tab.set_sql(sql, window, cx);
                        if *run {
                            tab.run_everything(window, cx);
                        }
                    });
                }
            }
            ExplorerEvent::InsertText(text) => {
                if let Some(tab) = self.active_tab().cloned() {
                    tab.update(cx, |tab, cx| tab.insert_text(text, window, cx));
                }
            }
            ExplorerEvent::AddConnection => Self::open_connection_dialog(None, window, cx),
            ExplorerEvent::GroupsToggled => self.schedule_session_save(cx),
            ExplorerEvent::MoveToNewGroup(connection) => {
                let connection = connection.clone();
                Self::ask_group_name("New group", "", window, cx, move |group, _, cx| {
                    connections::set_group(
                        cx,
                        |saved| saved.name == connection.as_ref(),
                        Some(&group),
                    );
                });
            }
            ExplorerEvent::RenameGroup(old) => {
                let current = old.to_string();
                let old = old.clone();
                let explorer = self.explorer.downgrade();
                Self::ask_group_name("Rename group", &current, window, cx, move |group, _, cx| {
                    // Closed stays closed under the new name.
                    let renamed = explorer.update(cx, |explorer, cx| {
                        explorer.rename_collapsed_group(&old, &group, cx);
                    });
                    if let Err(error) = renamed {
                        tracing::debug!(%error, "explorer closed while renaming a group");
                    }
                    connections::set_group(
                        cx,
                        |saved| saved.group.as_deref() == Some(old.as_ref()),
                        Some(&group),
                    );
                });
            }
            ExplorerEvent::EditConnection(saved) => {
                Self::open_connection_dialog(Some(saved.as_ref().clone()), window, cx);
            }
            ExplorerEvent::DeleteConnection(name) => {
                let name = name.clone();
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let name = name.clone();
                    alert
                        .confirm()
                        .title(format!("Delete connection {name}?"))
                        .description("Its saved password or secret is deleted too.")
                        .ok_text("Delete")
                        .ok_variant(ButtonVariant::Danger)
                        .on_ok(move |_, _, cx| {
                            connections::remove(cx, &name);
                            true
                        })
                });
            }
        }
    }

    fn use_connection_in_active_tab(
        &mut self,
        name: &SharedString,
        focus: FocusAfterUse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_tab().cloned() {
            tab.update(cx, |tab, cx| tab.use_connection(name, window, cx));
            match focus {
                FocusAfterUse::Editor => {
                    tab.read(cx).editor_focus_handle(cx).focus(window, cx);
                }
                FocusAfterUse::Sidebar => {}
            }
        }
    }

    /// Opens the add or edit dialog; `editing` names the connection being edited.
    fn open_connection_dialog(
        editing: Option<SavedConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = cx.new(|cx| ConnectionForm::new(editing.as_ref(), window, cx));
        let original_name = editing.map(|saved| saved.name);
        let title = if original_name.is_some() {
            "Edit connection"
        } else {
            "New connection"
        };
        let workspace = cx.weak_entity();
        let name_focus = form.focus_handle(cx);
        window.open_dialog(cx, move |dialog, _, _| {
            let form = form.clone();
            let original_name = original_name.clone();
            let workspace = workspace.clone();
            dialog
                .title(title)
                .w(px(640.))
                .child(form.clone())
                .footer(
                    DialogFooter::new()
                        .child(
                            DialogClose::new()
                                .child(Button::new("cancel").label("Cancel").outline()),
                        )
                        .child(
                            DialogAction::new().child(Button::new("save").label("Save").primary()),
                        ),
                )
                .on_ok(move |_, window, cx| {
                    let saved = match form.read(cx).saved_connection(cx) {
                        Ok(saved) => saved,
                        Err(message) => {
                            window.push_notification(message, cx);
                            return false;
                        }
                    };
                    if connections::is_unreadable_name(cx, &saved.name) {
                        window.push_notification(
                            "connections.toml has an entry with this name that this version cannot read; choose another name.",
                            cx,
                        );
                        return false;
                    }
                    let name = saved.name.clone();
                    connections::save(cx, saved, original_name.as_deref());
                    let name = SharedString::from(name);
                    let updated = workspace.update(cx, |workspace, cx| {
                        workspace.use_connection_in_active_tab(
                            &name,
                            FocusAfterUse::Editor,
                            window,
                            cx,
                        );
                    });
                    if let Err(error) = updated {
                        tracing::debug!(%error, "workspace closed while the dialog was open");
                    }
                    true
                })
        });
        window.defer(cx, move |window, cx| name_focus.focus(window, cx));
    }

    fn active_tab(&self) -> Option<&Entity<QueryTab>> {
        self.tabs.get(self.active_index).map(|tab| &tab.view)
    }

    fn open_tab(&mut self, fields: ConnectionFields, window: &mut Window, cx: &mut Context<Self>) {
        let number = self.next_tab_number;
        self.next_tab_number += 1;
        let view = cx.new(|cx| QueryTab::new(number, fields, window, cx));
        // Tab titles, the status line and the saved session come from the tab's state.
        let observation = cx.observe(&view, |this, view, cx| {
            this.remember_folder_connection(&view, cx);
            cx.notify();
            this.schedule_session_save(cx);
        });
        let events = cx.subscribe_in(&view, window, |this, tab, event: &TabEvent, window, cx| {
            this.on_tab_event(tab, *event, window, cx);
        });
        self.tabs.push(OpenTab {
            view,
            was_running: false,
            _observation: observation,
            _events: events,
        });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let editor_focus = tab.view.read(cx).editor_focus_handle(cx);
        tab.view
            .update(cx, |tab, cx| tab.check_file_on_disk(window, cx));
        self.active_index = index;
        // Opening, closing and switching tabs all pass through here.
        self.schedule_session_save(cx);
        // Focus after this update so the new tab's editor exists in the element tree.
        window.defer(cx, move |window, cx| editor_focus.focus(window, cx));
        cx.notify();
    }

    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let fields = self
            .active_tab()
            .map_or_default(|tab| tab.read(cx).connection_fields(cx));
        self.open_tab(fields, window, cx);
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_at(self.active_index, window, cx);
    }

    /// Closes the tab, asking first when that would lose unsaved changes or an open transaction.
    fn close_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let view = tab.view.read(cx);
        let Some(question) = close_question(
            &view.title(cx),
            view.is_modified(),
            view.has_open_transaction(),
        ) else {
            self.close_tab_now(index, window, cx);
            return;
        };
        let closing = tab.view.downgrade();
        let workspace = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let closing = closing.clone();
            let workspace = workspace.clone();
            alert
                .confirm()
                .title(question.title.clone())
                .description(question.description)
                .ok_text("Close")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let closed = workspace.update(cx, |workspace, cx| {
                        // Other tabs may have opened or closed while the question showed.
                        let index = workspace
                            .tabs
                            .iter()
                            .position(|tab| tab.view.downgrade() == closing);
                        if let Some(index) = index {
                            workspace.close_tab_now(index, window, cx);
                        }
                    });
                    if let Err(error) = closed {
                        tracing::debug!(%error, "workspace closed while the question showed");
                    }
                    true
                })
        });
    }

    /// Whether the window may close now. With a transaction open in some tab
    /// it asks first, and closes the window itself on a yes.
    fn confirm_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let open_transactions = self
            .tabs
            .iter()
            .filter(|tab| tab.view.read(cx).has_open_transaction())
            .count();
        if open_transactions == 0 || self.close_confirmed {
            self.prepare_to_close(cx);
            return true;
        }
        let workspace = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let workspace = workspace.clone();
            alert
                .confirm()
                .title(if open_transactions == 1 {
                    "Quit with a transaction open?".to_owned()
                } else {
                    format!("Quit with {open_transactions} transactions open?")
                })
                .description("The server rolls back what they changed.")
                .ok_text("Quit")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let prepared = workspace.update(cx, |workspace, cx| {
                        workspace.close_confirmed = true;
                        workspace.prepare_to_close(cx);
                    });
                    if let Err(error) = prepared {
                        tracing::debug!(%error, "workspace closed while the question showed");
                    }
                    window.remove_window();
                    true
                })
        });
        false
    }

    fn on_quit(&mut self, cx: &mut Context<Self>) -> std::future::Ready<()> {
        self.prepare_to_close(cx);
        self.agents = None;
        std::future::ready(())
    }

    fn prepare_to_close(&self, cx: &App) {
        session::save_now(&self.session(cx), cx);
        self.stop_queries_for_quit(cx);
    }

    fn close_tab_now(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let closed = self.tabs.remove(index);
        closed.view.update(cx, |tab, cx| {
            tab.stop_running_query(cx);
            tab.release_language_server(cx);
        });
        if !closed.view.read(cx).is_blank(cx) {
            self.closed_tabs.push(closed.view.read(cx).saved_tab(cx));
            let excess = self.closed_tabs.len().saturating_sub(MAX_CLOSED_TABS);
            self.closed_tabs.drain(..excess);
        }
        if self.tabs.is_empty() {
            let fields = closed.view.read(cx).connection_fields(cx);
            self.open_tab(fields, window, cx);
            return;
        }
        let active = if index < self.active_index || self.active_index >= self.tabs.len() {
            self.active_index.saturating_sub(1)
        } else {
            self.active_index
        };
        self.activate(active, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        let next = (self.active_index + 1) % self.tabs.len().max(1);
        self.activate(next, window, cx);
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.tabs.len().max(1);
        let previous = (self.active_index + count - 1) % count;
        self.activate(previous, window, cx);
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.iter().enumerate().map(|(index, tab)| {
            let query_tab = tab.view.read(cx);
            let title = if query_tab.is_running() {
                SharedString::from(format!("● {}", query_tab.title(cx)))
            } else {
                query_tab.title(cx)
            };
            Tab::new().label(title).suffix(
                Button::new(SharedString::from(format!("close-tab-{index}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip_with_action("Close tab", &CloseTab, Some(WORKSPACE_CONTEXT))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tab_at(index, window, cx);
                    })),
            )
        });
        TabBar::new("query-tabs")
            .w_full()
            .selected_index(self.active_index)
            .on_click(cx.listener(|this, index: &usize, window, cx| {
                this.activate(*index, window, cx);
            }))
            .children(tabs)
            // gpui-kit draws `last_empty_space` right after the last tab, but only
            // when the bar has a suffix, so the suffix is an empty spacer.
            .last_empty_space(
                div().px_1().child(
                    Button::new("new-tab")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .tooltip_with_action("New tab", &NewTab, Some(WORKSPACE_CONTEXT))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.new_tab(&NewTab, window, cx);
                        })),
                ),
            )
            .suffix(div())
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // The dbt view is offered once a project is found, or while it is shown.
        let show_dbt =
            self.dbt_explorer.read(cx).has_projects() || self.sidebar == SidebarView::Dbt;
        let show_iceberg =
            self.iceberg_explorer.read(cx).has_catalogs() || self.sidebar == SidebarView::Iceberg;
        let views: Vec<SidebarView> = [
            SidebarView::Files,
            SidebarView::Dbt,
            SidebarView::Iceberg,
            SidebarView::Database,
        ]
        .into_iter()
        .filter(|view| match view {
            SidebarView::Dbt => show_dbt,
            SidebarView::Iceberg => show_iceberg,
            SidebarView::Files | SidebarView::Database => true,
        })
        .collect();
        let selected = views
            .iter()
            .position(|view| *view == self.sidebar)
            .unwrap_or_default();
        let content = match self.sidebar {
            SidebarView::Files => self.file_explorer.clone().into_any_element(),
            SidebarView::Dbt => self.dbt_explorer.clone().into_any_element(),
            SidebarView::Iceberg => self.iceberg_explorer.clone().into_any_element(),
            SidebarView::Database => self.explorer.clone().into_any_element(),
        };
        let tabs: Vec<Tab> = views
            .iter()
            .map(|view| {
                Tab::new().label(match view {
                    SidebarView::Files => "Files",
                    SidebarView::Dbt => "dbt",
                    SidebarView::Iceberg => "Iceberg",
                    SidebarView::Database => "Database",
                })
            })
            .collect();
        v_flex()
            .size_full()
            .child(
                TabBar::new("sidebar-views")
                    .w_full()
                    .xsmall()
                    .selected_index(selected)
                    .on_click(cx.listener(move |this, index: &usize, _, cx| {
                        if let Some(view) = views.get(*index) {
                            this.sidebar = *view;
                            this.schedule_session_save(cx);
                            cx.notify();
                        }
                    }))
                    .children(tabs),
            )
            // Beside the trees, not around them, so their filter boxes still type these keys.
            .child(
                div()
                    .track_focus(&self.sidebar_focus)
                    .key_context(SIDEBAR_TREE_CONTEXT),
            )
            .child(div().flex_1().min_h_0().child(content))
    }

    /// The sidebar toggle and Settings, in a bar that also moves the window
    /// and holds its buttons where Querent draws its own frame.
    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (sidebar_icon, sidebar_tooltip) = self.sidebar_toggle_look();
        TitleBar::new()
            // In rems, so the bar grows with the interface size.
            .h(rems(2.125))
            .child(
                h_flex()
                    .size_full()
                    .gap_2()
                    .child(
                        Button::new("toggle-sidebar")
                            .ghost()
                            .xsmall()
                            .icon(sidebar_icon)
                            .accessibility_label(sidebar_tooltip)
                            .tooltip_with_action(
                                sidebar_tooltip,
                                &ToggleSidebar,
                                Some(WORKSPACE_CONTEXT),
                            )
                            // Keeps the button out of the bar's drag area, which on
                            // Windows would take its clicks.
                            .occlude()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_sidebar(&ToggleSidebar, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Querent"),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("open-settings")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Settings)
                            .accessibility_label("Settings")
                            .tooltip_with_action("Settings", &OpenSettings, Some(WORKSPACE_CONTEXT))
                            .occlude()
                            .on_click(|_, window, cx| command_palette::open_settings(window, cx)),
                    )
                    .child(div().w_1()),
            )
    }

    fn sidebar_toggle_look(&self) -> (IconName, &'static str) {
        match self.sidebar_visibility {
            SidebarVisibility::Shown => (IconName::PanelLeftClose, "Hide the sidebar"),
            SidebarVisibility::Hidden => (IconName::PanelLeftOpen, "Show the sidebar"),
        }
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.active_tab().map(|tab| tab.read(cx));
        let status = tab.map_or_default(|tab| tab.run_status(cx));
        let vim_status = tab.and_then(|tab| tab.vim_status(cx));
        let server_status = tab
            .and_then(|tab| tab.connection_fields(cx).connection)
            .and_then(|connection| lsp_servers::status(cx, &connection))
            .map(|(command, status)| match status {
                ServerStatus::Starting => format!("{command}: starting"),
                ServerStatus::Running => command,
                ServerStatus::Failed { message, retry_at } => {
                    let wait = retry_at.saturating_duration_since(std::time::Instant::now());
                    format!("{command}: {message}; retry in {}s", wait.as_secs())
                }
            });
        let (sidebar_icon, sidebar_tooltip) = self.sidebar_toggle_look();
        // Without a title bar of Querent's own, these stay in the status bar.
        let in_status_bar = !DRAWS_TITLE_BAR;
        let sections = [
            server_status.map(SharedString::from),
            status.target,
            status.elapsed,
            status.shape,
        ];
        let bar = StatusBar::new().child(
            h_flex()
                .min_w_0()
                .gap_3()
                .children(in_status_bar.then(|| {
                    Button::new("toggle-sidebar")
                        .ghost()
                        .xsmall()
                        .icon(sidebar_icon)
                        .accessibility_label(sidebar_tooltip)
                        .tooltip_with_action(
                            sidebar_tooltip,
                            &ToggleSidebar,
                            Some(WORKSPACE_CONTEXT),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_sidebar(&ToggleSidebar, window, cx);
                        }))
                }))
                .children(vim_status.map(|mode| {
                    div()
                        .min_w_16()
                        .text_color(cx.theme().foreground)
                        .child(mode)
                }))
                .child(div().min_w_0().truncate().child(status.message)),
        );
        let sections: Vec<SharedString> = sections.into_iter().flatten().collect();
        let count = sections.len();
        sections
            .into_iter()
            .enumerate()
            .fold(bar, |bar, (index, section)| {
                let bar = bar.right(div().flex_none().child(section));
                // A separator between sections, and before the Settings button.
                if index + 1 < count || in_status_bar {
                    bar.right(Separator::vertical().h_3())
                } else {
                    bar
                }
            })
            .when(in_status_bar, |bar| {
                bar.right(
                    Button::new("open-settings")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Settings)
                        .accessibility_label("Settings")
                        .tooltip_with_action("Settings", &OpenSettings, Some(WORKSPACE_CONTEXT))
                        // Opened directly: with nothing focused an action would not reach the workspace.
                        .on_click(|_, window, cx| command_palette::open_settings(window, cx)),
                )
            })
    }

    /// Ways to start, over a tab that has nothing in it, until there is a connection.
    fn render_first_run(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let unused = self
            .active_tab()
            .is_some_and(|tab| tab.read(cx).is_unused(cx));
        if self.first_run_dismissed || !unused || !connections::names(cx).is_empty() {
            return None;
        }
        Some(
            v_flex()
                .absolute()
                .inset_0()
                .occlude()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(cx.theme().background)
                .child(
                    Icon::new(LucideIcon::DatabaseZap)
                        .large()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child("Connect to a database"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("SQL Server, Microsoft Fabric, PostgreSQL, SQLite or Snowflake"),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("first-run-add-connection")
                                .primary()
                                .small()
                                .label("Add connection")
                                .on_click(cx.listener(|_, _, window, cx| {
                                    Self::open_connection_dialog(None, window, cx);
                                })),
                        )
                        .child(
                            Button::new("first-run-open-file")
                                .outline()
                                .small()
                                .label("Open file")
                                .tooltip_with_action(
                                    "Open .sql files",
                                    &OpenFile,
                                    Some(WORKSPACE_CONTEXT),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_file(&OpenFile, window, cx);
                                })),
                        )
                        .child(
                            Button::new("first-run-open-folder")
                                .outline()
                                .small()
                                .label("Open folder")
                                .tooltip_with_action(
                                    "Open a folder in the sidebar",
                                    &OpenFolder,
                                    Some(WORKSPACE_CONTEXT),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_folder(&OpenFolder, window, cx);
                                })),
                        )
                        .child(
                            Button::new("first-run-write")
                                .ghost()
                                .small()
                                .label("Write a query")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.first_run_dismissed = true;
                                    if let Some(tab) = this.active_tab() {
                                        tab.read(cx).editor_focus_handle(cx).focus(window, cx);
                                    }
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .key_context(WORKSPACE_CONTEXT)
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::show_history))
            .on_action(cx.listener(Self::open_file))
            .on_action(cx.listener(Self::reopen_closed_tab))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(
                |_, _: &crate::release_notes::ShowReleaseNotes, window, cx| {
                    crate::release_notes::show(None, window, cx);
                },
            ))
            .on_action(cx.listener(Self::find_in_folders))
            .on_action(cx.listener(Self::add_iceberg_catalog))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::leave_sidebar))
            .on_action(cx.listener(|this, action: &StepInTree, _, cx| {
                this.each_tree(TreeCommand::Step(action.0), cx);
            }))
            .on_action(cx.listener(|this, _: &ActivateTreeRow, _, cx| {
                this.each_tree(TreeCommand::Activate, cx);
            }))
            .on_action(
                cx.listener(|_, _: &crate::updater::CheckForUpdates, window, cx| {
                    crate::updater::check(true, window, cx);
                }),
            )
            .on_action(
                cx.listener(|_, _: &crate::updater::InstallQuerentCli, window, cx| {
                    crate::updater::install_cli(window, cx);
                }),
            )
            .on_drop(cx.listener(|_, dropped: &ExternalPaths, window, cx| {
                Self::open_paths(dropped.paths().to_vec(), FileOpening::default(), window, cx);
            }))
            .on_action(cx.listener(|_, _: &AddConnection, window, cx| {
                Self::open_connection_dialog(None, window, cx);
            }))
            .on_action(cx.listener(|_, _: &OpenCommandPalette, window, cx| {
                command_palette::open_command_palette(window, cx);
            }))
            .on_action(cx.listener(|_, _: &OpenSettings, window, cx| {
                command_palette::open_settings(window, cx);
            }))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .when(DRAWS_TITLE_BAR, |workspace| {
                workspace.child(self.render_title_bar(cx))
            })
            .child(
                h_flex().flex_1().min_h_0().child(
                    h_resizable("workspace-split")
                        .child(
                            resizable_panel()
                                // Fixed, so it has the same width when shown again.
                                .fixed()
                                .visible(self.sidebar_visibility == SidebarVisibility::Shown)
                                .size(px(280.))
                                .size_range(px(180.)..px(600.))
                                .child(
                                    div()
                                        .size_full()
                                        .border_r_1()
                                        .border_color(cx.theme().border)
                                        .child(self.render_sidebar(cx)),
                                ),
                        )
                        .child(
                            resizable_panel().child(
                                v_flex()
                                    .size_full()
                                    .min_w_0()
                                    .child(self.render_tab_bar(cx))
                                    .child(
                                        div()
                                            .relative()
                                            .flex_1()
                                            .min_h_0()
                                            .children(self.active_tab().cloned())
                                            .children(self.render_first_run(cx)),
                                    ),
                            ),
                        ),
                ),
            )
            .child(self.render_status_bar(cx))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeCommand {
    /// The keyboard arrived.
    Enter,
    Step(TreeStep),
    Activate,
    Clear,
}

impl TreeCommand {
    fn run<T: SidebarTree>(self, tree: &mut T, cx: &mut Context<T>) {
        match self {
            Self::Enter => tree.step(TreeStep::First, cx),
            Self::Step(step) => tree.step(step, cx),
            Self::Activate => tree.activate_cursor(cx),
            Self::Clear => tree.clear_cursor(cx),
        }
    }
}

struct CloseQuestion {
    title: String,
    description: &'static str,
}

/// What to ask before closing a tab, or `None` when closing it loses nothing.
fn close_question(title: &str, modified: bool, open_transaction: bool) -> Option<CloseQuestion> {
    let title = title.trim_end_matches('*');
    let (title, description) = match (modified, open_transaction) {
        (false, false) => return None,
        (true, false) => (
            format!("Close {title} without saving?"),
            "Its changes are not in the file yet.",
        ),
        (false, true) => (
            format!("Close {title} with a transaction open?"),
            "The server rolls back what the transaction changed.",
        ),
        (true, true) => (
            format!("Close {title} without saving, with a transaction open?"),
            "Its changes are not in the file yet, and the server rolls back what the transaction changed.",
        ),
    };
    Some(CloseQuestion { title, description })
}

/// macOS keeps its native title bar.
pub(crate) const DRAWS_TITLE_BAR: bool = !cfg!(target_os = "macos");

/// Linux only: Querent's own frame and title bar, or the window manager's.
pub fn window_decorations(cx: &App) -> WindowDecorations {
    if cfg!(target_os = "linux") && crate::settings::get(cx).system_title_bar {
        WindowDecorations::Server
    } else {
        WindowDecorations::Client
    }
}

/// Shows an error notification with a Copy button; toast text cannot be selected.
pub fn notify_error(message: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    let message: SharedString = message.into();
    let copied = message.clone();
    window.push_notification(
        Notification::error(message).action(move |_, _, cx| {
            let copied = copied.clone();
            let toast = cx.weak_entity();
            Button::new("copy-notification")
                .xsmall()
                .ghost()
                .label("Copy")
                .on_click(move |_, window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                    // Closing is the sign that the copy happened.
                    let closed = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
                    if let Err(error) = closed {
                        tracing::debug!(%error, "notification closed before Copy");
                    }
                })
        }),
        cx,
    );
}

/// Rows "Select Top" reads from a dbt model, as in the object explorer.
const SELECT_TOP_ROWS: usize = 1000;

/// The catalog object a dbt relation names; anything not a view is a table.
fn relation_object(relation: &Relation) -> sql_db::CatalogObject {
    sql_db::CatalogObject {
        schema: relation.schema.clone(),
        name: relation.name.clone(),
        kind: if relation.is_view {
            sql_db::ObjectKind::View
        } else {
            sql_db::ObjectKind::Table
        },
    }
}

/// Closed tabs kept for reopening.
const MAX_CLOSED_TABS: usize = 20;
/// The longest a quit waits for running queries to stop on their servers.
const QUIT_CANCEL_WAIT: Duration = Duration::from_secs(3);

/// Wait after a change before the session is written.
const SESSION_SAVE_DELAY: Duration = Duration::from_secs(2);

/// The statement's first line, with its database, age and outcome under it.
fn history_item(entry: &HistoryEntry, now: u64) -> CommandItem {
    let first_line = entry
        .sql
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let title: String = first_line.chars().take(120).collect();
    let outcome = match (entry.succeeded, entry.rows) {
        (false, _) => "failed".to_owned(),
        (true, Some(rows)) => format!("{rows} rows"),
        (true, None) => "done".to_owned(),
    };
    let detail = format!(
        "{} · {} · {outcome} · {:.1}s",
        if entry.database.is_empty() {
            "default database"
        } else {
            &entry.database
        },
        history::age(entry.at, now),
        Duration::from_millis(entry.elapsed_ms).as_secs_f64(),
    );
    let label = SharedString::from(title);
    CommandItem::new()
        .label(label.clone())
        .keywords([SharedString::from(entry.sql.clone())])
        .child(move |_, cx| {
            v_flex()
                .gap_0p5()
                .child(div().text_sm().child(label.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail.clone()),
                )
        })
}

mod agents;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_asks_only_when_something_is_lost() {
        assert!(close_question("Query 1", false, false).is_none());
        let unsaved = close_question("report.sql*", true, false).unwrap();
        assert_eq!(unsaved.title, "Close report.sql without saving?");
        let transaction = close_question("2 · sales", false, true).unwrap();
        assert_eq!(
            transaction.title,
            "Close 2 · sales with a transaction open?"
        );
        assert!(close_question("a.sql*", true, true).is_some());
    }
}
