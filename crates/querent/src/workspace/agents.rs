//! What `querent-cli open` asks of the window: SQL in a new tab, files to
//! open, or what the tabs show. SQL and results only reach an agent from tabs
//! whose connection lets agents in.

use gpui_kit::{App, Context, Window};
use serde_json::{Value as Json, json};
use sql_config::AgentAccess;
use sql_config::handoff::{OpenRequest, Request};

use super::{FileOpening, Workspace};
use crate::connections;
use crate::handoff::refusal;
use crate::query_tab::ConnectionFields;

/// Bumped when a field is renamed, removed or changes meaning.
const STATE_VERSION: u32 = 1;

impl Workspace {
    pub(super) fn listen_for_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config_dir) = crate::settings::config_dir(cx).map(std::path::Path::to_path_buf)
        else {
            return;
        };
        let Some((listening, mut asked)) = crate::handoff::serve(config_dir) else {
            return;
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(asked) = asked.recv().await {
                // The command has already reported a timeout; acting now would surprise it.
                if std::time::Instant::now() >= asked.deadline {
                    continue;
                }
                let answer = this
                    .update_in(cx, |workspace, window, cx| {
                        workspace.answer_agent(asked.request, window, cx)
                    })
                    .unwrap_or_else(|_| refusal("not_running", "the Querent window closed", None));
                // The command may have given up waiting.
                asked.reply.send(answer).ok();
            }
        });
        self.agents = Some((listening, task));
    }

    fn answer_agent(
        &mut self,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Json {
        match request {
            Request::State { active } => self.agent_state(active, cx),
            Request::Open(open) => self
                .open_for_agent(open, window, cx)
                .unwrap_or_else(|refused| refused),
        }
    }

    fn agent_state(&self, active_only: bool, cx: &App) -> Json {
        let tabs: Vec<Json> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(index, _)| !active_only || *index == self.active_index)
            .map(|(_, tab)| {
                tab.view
                    .read(cx)
                    .agent_state(&|connection| agents_may_read(connection, cx), cx)
            })
            .collect();
        json!({
            "schema_version": STATE_VERSION,
            "active_tab": self.active_tab().map(|tab| tab.read(cx).number()),
            "tabs": tabs,
        })
    }

    fn open_for_agent(
        &mut self,
        open: OpenRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Json, Json> {
        if let Some(name) = &open.connection
            && connections::find(cx, name).is_none()
        {
            let names = connections::names(cx).join(", ");
            return Err(refusal(
                "unknown_connection",
                &format!("no saved connection is named {name:?}"),
                Some(&format!("Saved connections: {names}")),
            ));
        }
        if open.run {
            check_run(&open, cx)?;
        }
        check_dashboards(&open.paths, cx)?;
        let mut tab_id = None;
        if let Some(sql) = &open.sql {
            let mut fields = match &open.connection {
                Some(name) => ConnectionFields {
                    connection: Some(name.clone().into()),
                    database: String::new(),
                },
                None => self
                    .active_tab()
                    .map_or_default(|tab| tab.read(cx).connection_fields(cx)),
            };
            if let Some(database) = &open.database {
                fields.database.clone_from(database);
            }
            self.open_tab(fields, window, cx);
            if let Some(tab) = self.active_tab().cloned() {
                tab_id = Some(tab.read(cx).number());
                tab.update(cx, |tab, cx| tab.take_agent_sql(sql, open.run, window, cx));
            }
        }
        if !open.paths.is_empty() {
            Self::open_paths(open.paths, FileOpening::default(), window, cx);
        }
        window.activate_window();
        Ok(json!({ "delivered": true, "tab_id": tab_id }))
    }
}

/// Running for an agent needs a connection that lets agents in and one statement
/// that only reads. The tab's session is not read-only, so calls to functions
/// the check does not know are refused on every database.
fn check_run(open: &OpenRequest, cx: &App) -> Result<(), Json> {
    let Some(sql) = &open.sql else {
        return Err(refusal(
            "argument",
            "--run needs SQL",
            Some("Add --sql or --sql-file"),
        ));
    };
    if !agents_may_read(open.connection.as_deref(), cx) {
        return Err(refusal(
            "agent_access_off",
            "--run needs a connection that lets agents in",
            Some(
                "Name one with -c from querent-cli connections whose agent_access is read_only, or leave out --run",
            ),
        ));
    }
    if !sql_text::read_only::is_read_only_query(sql) {
        return Err(refusal(
            "not_read_only",
            "--run runs one statement that only reads",
            Some(
                "Send a single SELECT, WITH … SELECT, VALUES or TABLE statement that calls only known functions, or leave out --run so the user runs it",
            ),
        ));
    }
    Ok(())
}

/// A dashboard runs its queries as it opens, so one an agent opens may only
/// use connections that let agents in.
fn check_dashboards(paths: &[std::path::PathBuf], cx: &App) -> Result<(), Json> {
    let dashboards = paths
        .iter()
        .filter(|path| crate::dashboard::is_dashboard(path));
    for path in dashboards {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let Some(dashboard) = sql_dash::load(&text).dashboard else {
            continue;
        };
        let refused = dashboard
            .queries
            .iter()
            .map(|query| {
                query
                    .connection
                    .as_deref()
                    .or(dashboard.connection.as_deref())
            })
            .find(|connection| !agents_may_read(*connection, cx));
        if let Some(connection) = refused {
            return Err(refusal(
                "agent_access_off",
                &format!(
                    "{} runs queries on {}, which does not let agents in",
                    path.display(),
                    connection.unwrap_or("no connection")
                ),
                Some(
                    "Use connections whose agent_access is read_only, or ask the user to open the dashboard",
                ),
            ));
        }
    }
    Ok(())
}

fn agents_may_read(connection: Option<&str>, cx: &App) -> bool {
    connection
        .and_then(|name| connections::find(cx, name))
        .is_some_and(|saved| saved.agent_access == AgentAccess::ReadOnly)
}
