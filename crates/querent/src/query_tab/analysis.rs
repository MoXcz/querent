//! The results window's Profile and Plan tabs: column profiles of the loaded
//! rows or on the server, and estimated plans with cost bars.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _, px, relative,
};
use sql_db::{
    CancelHandle, Connection, ConnectionConfig, Plan, PlanMode, PlanNode, Profile, ProfileSource,
    QueryError, ResultSet, Value,
};
use tokio::sync::Mutex;

use super::{ExplainActual, ExplainQuery, QueryState, QueryTab, ResultView, SharedConnection};
use crate::KEY_CONTEXT;
use crate::cell_stats::{distributions, group_digits, profile_rows, rounded, shortened};
use crate::tokio_bridge;

/// Work sent to the server beside the runs: a profile or a plan.
#[derive(Default)]
pub(super) enum Job<T> {
    #[default]
    Idle,
    Running {
        started: Instant,
        cancel: CancelHandle,
    },
    Done {
        value: Arc<T>,
        elapsed: Duration,
    },
    Failed(SharedString),
}

impl<T> Job<T> {
    fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    fn cancel(&self) {
        if let Self::Running { cancel, .. } = self {
            cancel.cancel();
        }
    }
}

/// Outer error: the task died. Middle: connecting failed. Inner: the job failed.
type JobOutcome<T> = anyhow::Result<Result<(SharedConnection, Result<T, QueryError>), QueryError>>;

/// Bars in a column's distribution.
const DISTRIBUTION_BINS: usize = 24;

/// The loaded rows' profile and the result it describes.
struct LocalProfile {
    result: Arc<ResultSet>,
    profile: Arc<Profile>,
    /// Per column, numbers counted in equal ranges; `None` for other columns.
    distributions: Arc<Vec<Option<Vec<usize>>>>,
}

#[derive(Default)]
pub(super) struct ProfileState {
    /// The loaded rows' profile and the result it describes.
    local: Option<LocalProfile>,
    local_task: Option<Task<()>>,
    server: Job<Profile>,
    /// The result whose SQL the server profiled; a new result hides that profile.
    server_for: Option<Arc<ResultSet>>,
    server_task: Option<Task<()>>,
    generation: u64,
}

#[derive(Default)]
pub(super) struct PlanState {
    job: Job<Plan>,
    /// The statement's first line, to say what the plan is of.
    statement: SharedString,
    task: Option<Task<()>>,
    generation: u64,
}

impl QueryTab {
    pub(super) fn show_profile(&mut self, cx: &mut Context<Self>) {
        self.view = ResultView::Profile;
        self.refresh_local_profile(cx);
        cx.notify();
    }

    /// Profiles the loaded rows off the UI thread, once per result.
    pub(super) fn refresh_local_profile(&mut self, cx: &mut Context<Self>) {
        let Some(result) = self
            .shown_result
            .clone()
            .filter(|_| self.view == ResultView::Profile)
        else {
            return;
        };
        let current = self
            .profile
            .local
            .as_ref()
            .is_some_and(|local| Arc::ptr_eq(&local.result, &result));
        if current {
            return;
        }
        self.profile.local = None;
        self.profile.local_task = Some(cx.spawn(async move |this, cx| {
            let profile = cx
                .background_executor()
                .spawn({
                    let result = result.clone();
                    async move {
                        (
                            profile_rows(&result),
                            distributions(&result, DISTRIBUTION_BINS),
                        )
                    }
                })
                .await;
            let shown = this.update(cx, |this, cx| {
                let (profile, distributions) = profile;
                this.profile.local = Some(LocalProfile {
                    result,
                    profile: Arc::new(profile),
                    distributions: Arc::new(distributions),
                });
                cx.notify();
            });
            if let Err(error) = shown {
                tracing::debug!(%error, "tab closed before its profile was built");
            }
        }));
    }

    /// The loaded rows' profile, when it is of the shown result.
    fn current_local(&self) -> Option<&LocalProfile> {
        let shown = self.shown_result.as_ref()?;
        self.profile
            .local
            .as_ref()
            .filter(|local| Arc::ptr_eq(&local.result, shown))
    }

    /// Why the shown result cannot be profiled on the server, if it cannot.
    fn server_profile_blocker(&self, cx: &App) -> Option<&'static str> {
        let Some(run) = &self.last_run else {
            return Some("Run a query first.");
        };
        let one_result = matches!(
            &self.state,
            QueryState::Done { output, failed: false, .. } if output.result_sets.len() == 1
        );
        if !one_result {
            return Some("Only a run that returned one result can be profiled on the server.");
        }
        if !sql_text::read_only::is_read_only_query(&run.sql) {
            return Some(
                "Only one SELECT can be profiled on the server, since it runs again there.",
            );
        }
        let fields = self.connection_fields(cx);
        if fields.connection.as_ref() != Some(&run.connection) || fields.database != run.database {
            return Some("The connection changed since the run; run the query again.");
        }
        let tsql = self
            .saved_connection(cx)
            .is_some_and(|saved| saved.settings.driver.dialect() == sql_db::Dialect::TSql);
        if tsql {
            return tsql_wrap_blocker(&run.sql, self.shown_result.as_deref());
        }
        None
    }

    /// Runs the last query again on the server, wrapped in aggregates over every column.
    pub(super) fn profile_on_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.view = ResultView::Profile;
        self.refresh_local_profile(cx);
        if self.profile.server.is_running() {
            cx.notify();
            return;
        }
        if let Some(reason) = self.server_profile_blocker(cx) {
            self.profile.server = Job::Failed(reason.into());
            cx.notify();
            return;
        }
        let (Some(run), Some(result)) = (self.last_run.clone(), self.shown_result.clone()) else {
            return;
        };
        let (config, reusable) = match self.job_connection(cx) {
            Ok(connection) => connection,
            Err(message) => {
                self.profile.server = Job::Failed(message);
                cx.notify();
                return;
            }
        };
        let cancel = CancelHandle::new();
        let columns = result.columns.clone();
        let work = tokio_bridge::spawn(cx, {
            let cancel = cancel.clone();
            async move {
                let dialect = config.dialect();
                let connection = open(config, reusable, &cancel).await?;
                let profile = connection
                    .lock()
                    .await
                    .profile(dialect, ProfileSource::Query(&run.sql), &columns, &cancel)
                    .await;
                Ok::<_, QueryError>((connection, profile))
            }
        });
        self.profile.server = Job::Running {
            started: Instant::now(),
            cancel,
        };
        self.profile.server_for = Some(result);
        self.profile.generation += 1;
        let generation = self.profile.generation;
        self.profile.server_task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            let updated = this.update(cx, |this, cx| {
                if this.profile.generation != generation {
                    return;
                }
                let elapsed = match &this.profile.server {
                    Job::Running { started, .. } => started.elapsed(),
                    Job::Idle | Job::Done { .. } | Job::Failed(_) => Duration::ZERO,
                };
                this.profile.server = match this.keep_connection(outcome) {
                    Ok(profile) => Job::Done {
                        value: Arc::new(profile),
                        elapsed,
                    },
                    Err(message) => Job::Failed(message),
                };
                cx.notify();
            });
            if let Err(error) = updated {
                tracing::debug!(%error, "tab closed before the server profile finished");
            }
        }));
        cx.notify();
    }

    /// Asks the server for the estimated plan of the selection or the statement under the cursor.
    pub(super) fn explain(&mut self, mode: PlanMode, window: &mut Window, cx: &mut Context<Self>) {
        self.view = ResultView::Plan;
        // Replacing the task would abort it, maybe with SHOWPLAN still on.
        if self.plan.job.is_running() {
            cx.notify();
            return;
        }
        let Some((sql, _)) = self.sql_under_cursor(cx) else {
            self.plan.job = Job::Failed("No statement under the cursor.".into());
            cx.notify();
            return;
        };
        let (config, reusable) = match self.job_connection(cx) {
            Ok(connection) => connection,
            Err(message) => {
                self.plan.job = Job::Failed(message);
                cx.notify();
                return;
            }
        };
        self.plan.statement = first_line(&sql).into();
        let cancel = CancelHandle::new();
        let work = tokio_bridge::spawn(cx, {
            let cancel = cancel.clone();
            async move {
                let dialect = config.dialect();
                let connection = open(config, reusable, &cancel).await?;
                let plan = connection
                    .lock()
                    .await
                    .plan(dialect, &sql, mode, &cancel)
                    .await;
                Ok::<_, QueryError>((connection, plan))
            }
        });
        self.plan.job = Job::Running {
            started: Instant::now(),
            cancel,
        };
        self.plan.generation += 1;
        let generation = self.plan.generation;
        self.plan.task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            let updated = this.update(cx, |this, cx| {
                if this.plan.generation != generation {
                    return;
                }
                let elapsed = match &this.plan.job {
                    Job::Running { started, .. } => started.elapsed(),
                    Job::Idle | Job::Done { .. } | Job::Failed(_) => Duration::ZERO,
                };
                this.plan.job = match this.keep_connection(outcome) {
                    Ok(plan) => Job::Done {
                        value: Arc::new(plan),
                        elapsed,
                    },
                    Err(message) => Job::Failed(message),
                };
                cx.notify();
            });
            if let Err(error) = updated {
                tracing::debug!(%error, "tab closed before the plan arrived");
            }
        }));
        cx.notify();
    }

    /// The config a profile or plan uses, and the tab's connection when it matches.
    fn job_connection(
        &self,
        cx: &Context<Self>,
    ) -> Result<(ConnectionConfig, Option<SharedConnection>), SharedString> {
        if self.is_running() {
            return Err("Wait for the running query, or cancel it.".into());
        }
        let config = self.connection_config(cx)?;
        let reusable = self.connection.clone().filter(|connection| {
            connection
                .try_lock()
                .is_ok_and(|connection| connection.matches(&config))
        });
        Ok((config, reusable))
    }

    /// Keeps a connection the job opened for the next run, and turns errors into text.
    fn keep_connection<T>(&mut self, outcome: JobOutcome<T>) -> Result<T, SharedString> {
        match outcome {
            Ok(Ok((connection, result))) => {
                let lost = matches!(result, Err(QueryError::ConnectionLost(_)));
                if lost {
                    if self
                        .connection
                        .as_ref()
                        .is_some_and(|kept| Arc::ptr_eq(kept, &connection))
                    {
                        self.connection = None;
                    }
                } else if self.connection.is_none() && !self.is_running() {
                    self.connection = Some(connection);
                }
                result.map_err(|error| job_error(&error))
            }
            Ok(Err(error)) => Err(job_error(&error)),
            Err(error) => Err(format!("the task failed: {error}").into()),
        }
    }

    /// Stops a profile or plan on the server; a run takes the connection next.
    pub(super) fn cancel_jobs(&mut self) -> bool {
        let running = self.profile.server.is_running() || self.plan.job.is_running();
        self.profile.server.cancel();
        self.plan.job.cancel();
        running
    }

    /// A run takes the connection and the results window from a profile or plan.
    pub(super) fn make_way_for_run(&mut self) {
        self.cancel_jobs();
        if self.view == ResultView::Plan {
            self.view = ResultView::Grid;
        }
    }

    pub(super) fn has_plan(&self) -> bool {
        !matches!(self.plan.job, Job::Idle)
    }

    pub(super) fn render_profile(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let server = self
            .profile
            .server_for
            .as_ref()
            .zip(self.shown_result.as_ref())
            .is_some_and(|(profiled, shown)| Arc::ptr_eq(profiled, shown));
        let server_job = if server {
            &self.profile.server
        } else {
            &Job::Idle
        };
        let (profile, source) = match server_job {
            Job::Done { value, elapsed } => (
                Some(value.clone()),
                format!(
                    "On the server: {} rows in {:.2}s; distributions of the loaded rows",
                    group_digits(&value.rows.to_string()),
                    elapsed.as_secs_f64()
                ),
            ),
            Job::Idle | Job::Running { .. } | Job::Failed(_) => {
                let local = self.current_local().map(|local| local.profile.clone());
                let truncated = self
                    .shown_result
                    .as_ref()
                    .is_some_and(|result| result.truncated);
                let text = match &local {
                    Some(profile) if truncated => format!(
                        "The {} loaded rows; the server has more",
                        group_digits(&profile.rows.to_string())
                    ),
                    Some(profile) => {
                        format!(
                            "The {} loaded rows",
                            group_digits(&profile.rows.to_string())
                        )
                    }
                    None => "Profiling the loaded rows…".to_owned(),
                };
                (local, text)
            }
        };
        let blocker = self.server_profile_blocker(cx);
        let header = h_flex()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(div().text_color(muted).child(source))
            .children(job_status(server_job, cx))
            .child(div().flex_1())
            .children(job_cancel_button("cancel-profile", server_job, cx))
            .child(
                Button::new("profile-on-server")
                    .xsmall()
                    .ghost()
                    .icon(LucideIcon::DatabaseZap)
                    .label("Profile on server")
                    .tooltip(blocker.unwrap_or(
                        "Count, nulls, distinct, range and quartiles of every row, computed by the server",
                    ))
                    .disabled(blocker.is_some() || server_job.is_running())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.profile_on_server(window, cx);
                    })),
            );
        let distributions = self
            .current_local()
            .map_or_default(|local| local.distributions.clone());
        let body = match profile {
            Some(profile) => profile_table(&profile, &distributions, cx).into_any_element(),
            None => div().into_any_element(),
        };
        v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    pub(super) fn render_plan(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let job = &self.plan.job;
        let summary = match job {
            Job::Done { value, elapsed } => {
                let cost = value
                    .total_cost()
                    .map_or_else(String::new, |cost| format!(" · cost {}", rounded(cost)));
                Some(format!("{:.2}s{cost}", elapsed.as_secs_f64()))
            }
            Job::Idle | Job::Running { .. } | Job::Failed(_) => None,
        };
        let raw = match job {
            Job::Done { value, .. } => Some(value.raw.clone()),
            Job::Idle | Job::Running { .. } | Job::Failed(_) => None,
        };
        let header = h_flex()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(div().font_weight(FontWeight::MEDIUM).child(match job {
                Job::Done { value, .. } if value.mode == PlanMode::Actual => "Actual plan",
                Job::Idle | Job::Running { .. } | Job::Done { .. } | Job::Failed(_) => {
                    "Estimated plan"
                }
            }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(muted)
                    .child(self.plan.statement.clone()),
            )
            .children(summary.map(|summary| div().flex_none().text_color(muted).child(summary)))
            .children(job_status(job, cx))
            .child(div().flex_1())
            .children(job_cancel_button("cancel-plan", job, cx))
            .children(raw.map(|raw| {
                Button::new("copy-plan")
                    .xsmall()
                    .ghost()
                    .label("Copy plan")
                    .tooltip("Copy the plan as the server sent it")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
                    })
            }))
            .child(
                Button::new("explain-again")
                    .xsmall()
                    .ghost()
                    .icon(LucideIcon::ListTree)
                    .label("Explain")
                    .tooltip_with_action(
                        "Estimated plan of the selection, or the statement under the cursor; nothing runs",
                        &ExplainQuery,
                        Some(KEY_CONTEXT),
                    )
                    .disabled(job.is_running())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.explain(PlanMode::Estimated, window, cx);
                    })),
            )
            .child(
                Button::new("explain-actual")
                    .xsmall()
                    .ghost()
                    .label("Run for actual plan")
                    .tooltip_with_action(
                        "Runs the statement, one SELECT, and shows the rows and time of each step; SQL Server, Fabric and PostgreSQL",
                        &ExplainActual,
                        Some(KEY_CONTEXT),
                    )
                    .disabled(job.is_running())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.explain(PlanMode::Actual, window, cx);
                    })),
            );
        let body = match job {
            Job::Done { value, .. } => plan_rows(value, cx).into_any_element(),
            Job::Idle | Job::Running { .. } | Job::Failed(_) => div().into_any_element(),
        };
        v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}

/// SQL Server wraps the query in a CTE, which takes no `WITH` and needs a
/// distinct name for every column.
fn tsql_wrap_blocker(sql: &str, result: Option<&ResultSet>) -> Option<&'static str> {
    let starts_with_with = sql
        .split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("with"));
    if starts_with_with {
        return Some("SQL Server cannot profile a query that starts with WITH on the server.");
    }
    let columns = result.map_or(&[][..], |result| result.columns.as_slice());
    let mut names = std::collections::HashSet::new();
    let unnamed_or_repeated = columns
        .iter()
        .any(|column| column.name.is_empty() || !names.insert(column.name.to_lowercase()));
    unnamed_or_repeated.then_some(
        "SQL Server can only profile on the server a result whose columns all have different names.",
    )
}

/// Uses the tab's connection when it matches, else opens one; cancel stops a slow sign-in.
async fn open(
    config: ConnectionConfig,
    reusable: Option<SharedConnection>,
    cancel: &CancelHandle,
) -> Result<SharedConnection, QueryError> {
    if let Some(connection) = reusable {
        return Ok(connection);
    }
    tokio::select! {
        connected = Connection::connect(config) => Ok(Arc::new(Mutex::new(connected?))),
        () = cancel.cancelled() => Err(QueryError::Cancelled),
    }
}

fn job_error(error: &QueryError) -> SharedString {
    match error {
        QueryError::Cancelled => "Cancelled.".into(),
        QueryError::Auth(_)
        | QueryError::Connect(_)
        | QueryError::Server(_)
        | QueryError::ServerAt { .. }
        | QueryError::ConnectionLost(_) => error.to_string().into(),
    }
}

fn first_line(sql: &str) -> String {
    let line = sql.trim().lines().next().unwrap_or_default();
    if sql.trim().lines().nth(1).is_some() {
        format!("{line} …")
    } else {
        line.to_owned()
    }
}

fn job_status<T>(job: &Job<T>, cx: &App) -> Option<AnyElement> {
    match job {
        Job::Running { started, .. } => Some(
            h_flex()
                .gap_1()
                .child(Spinner::new().xsmall())
                .child(format!("{:.1}s", started.elapsed().as_secs_f64()))
                .into_any_element(),
        ),
        Job::Failed(message) => Some(
            div()
                .min_w_0()
                .truncate()
                .text_color(cx.theme().danger)
                .child(message.clone())
                .into_any_element(),
        ),
        Job::Idle | Job::Done { .. } => None,
    }
}

fn job_cancel_button<T>(
    id: &'static str,
    job: &Job<T>,
    cx: &mut Context<QueryTab>,
) -> Option<Button> {
    job.is_running().then(|| {
        Button::new(id)
            .xsmall()
            .icon(LucideIcon::CircleStop)
            .label("Cancel")
            .on_click(cx.listener(|this, _, _, cx| {
                this.cancel_jobs();
                cx.notify();
            }))
    })
}

const PROFILE_HEADERS: [&str; 10] = [
    "Column", "Type", "Count", "Nulls", "Distinct", "Min", "25%", "50%", "75%", "Max",
];
const PROFILE_WIDTHS: [f32; 10] = [180., 110., 90., 110., 90., 140., 90., 90., 90., 140.];

fn profile_table(
    profile: &Profile,
    distributions: &[Option<Vec<usize>>],
    cx: &App,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let row = |cells: Vec<(SharedString, bool)>| {
        h_flex()
            .px_2()
            .py_0p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(cells.into_iter().zip(PROFILE_WIDTHS).enumerate().map(
                |(index, ((text, faint), width))| {
                    div()
                        .flex_none()
                        .w(px(width))
                        .pr_2()
                        .truncate()
                        .when(faint, |cell| cell.text_color(muted))
                        .when(index >= 2, |cell| cell.flex().justify_end())
                        .child(text)
                },
            ))
    };
    let header = row(PROFILE_HEADERS
        .iter()
        .map(|header| (SharedString::from(*header), true))
        .collect())
    .child(div().pl_2().text_color(muted).child("Distribution"));
    let total = profile.rows;
    let rows = profile.columns.iter().enumerate().map(|(index, column)| {
        let count = |value: u64| SharedString::from(group_digits(&value.to_string()));
        let nulls = if column.nulls == 0 || total == 0 {
            count(column.nulls)
        } else {
            #[expect(clippy::cast_precision_loss, reason = "a share shown rounded")]
            let share = column.nulls as f64 * 100. / total as f64;
            format!(
                "{} ({}%)",
                group_digits(&column.nulls.to_string()),
                rounded_share(share)
            )
            .into()
        };
        let value = |value: &Option<Value>| {
            value.as_ref().map_or_else(
                || (SharedString::from("–"), true),
                |value| {
                    let shown = if value.is_numeric() {
                        group_digits(&value.to_string()).into()
                    } else {
                        shortened(value)
                    };
                    (shown, false)
                },
            )
        };
        let quartile = |index: usize| {
            column
                .quartiles
                .and_then(|quartiles| quartiles.get(index).copied())
                .map_or_else(
                    || (SharedString::from("–"), true),
                    |number| (SharedString::from(group_digits(&rounded(number))), false),
                )
        };
        row(vec![
            (column.name.clone().into(), false),
            (column.type_name.clone().into(), true),
            (count(column.count), false),
            (nulls, column.nulls == 0),
            column.distinct.map_or_else(
                || (SharedString::from("–"), true),
                |distinct| (count(distinct), false),
            ),
            value(&column.min),
            quartile(0),
            quartile(1),
            quartile(2),
            value(&column.max),
        ])
        .child(distribution_bars(
            distributions.get(index).and_then(Option::as_deref),
            cx,
        ))
    });
    div()
        .id("profile-table")
        .size_full()
        .overflow_scroll()
        .text_xs()
        .child(
            v_flex()
                .min_w(px(PROFILE_WIDTHS.iter().sum::<f32>()
                    + DISTRIBUTION_WIDTH
                    + 24.))
                .child(header.font_weight(FontWeight::MEDIUM))
                .children(rows),
        )
}

const DISTRIBUTION_WIDTH: f32 = 120.;
const DISTRIBUTION_HEIGHT: f32 = 14.;

/// Bars from the smallest number to the largest, as tall as their counts.
fn distribution_bars(counts: Option<&[usize]>, cx: &App) -> impl IntoElement {
    let most = counts
        .and_then(|counts| counts.iter().copied().max())
        .unwrap_or(0)
        .max(1);
    h_flex()
        .flex_none()
        .pl_2()
        .w(px(DISTRIBUTION_WIDTH))
        .h(px(DISTRIBUTION_HEIGHT))
        .items_end()
        .gap(px(1.))
        .children(counts.into_iter().flatten().map(|count| {
            #[expect(clippy::cast_precision_loss, reason = "a bar's height")]
            let share = *count as f32 / most as f32;
            div()
                .flex_1()
                .h(relative(share.max(if *count > 0 { 0.08 } else { 0. })))
                .bg(cx.theme().primary.opacity(0.7))
        }))
}

/// "≈ 1,000 rows", or "980 rows (≈ 1,000) · 2.1 ms" in an actual plan.
fn rows_text(node: &PlanNode) -> String {
    let count = |rows: f64| group_digits(&rounded(rows.round()));
    let estimate = node.rows.map(count);
    match (node.actual_rows, estimate) {
        (Some(actual), estimate) => {
            let estimate = estimate.map_or_else(String::new, |rows| format!(" (≈ {rows})"));
            let time = node
                .actual_ms
                .map_or_else(String::new, |ms| format!(" · {} ms", rounded(ms)));
            format!("{} rows{estimate}{time}", count(actual))
        }
        (None, Some(estimate)) => format!("≈ {estimate} rows"),
        (None, None) => String::new(),
    }
}

#[expect(clippy::cast_possible_truncation, reason = "a share between 0 and 1")]
fn share_f32(share: f64) -> f32 {
    share as f32
}

fn rounded_share(share: f64) -> String {
    if share > 0. && share < 1. {
        "<1".to_owned()
    } else {
        format!("{share:.0}")
    }
}

/// One line per step, children indented under their parent, with a bar for
/// the step's own share of the total time in an actual plan, else of the cost.
fn plan_rows(plan: &Plan, cx: &App) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let timed = plan.total_ms().filter(|total| *total > 0.);
    let total = timed.or_else(|| plan.total_cost().filter(|total| *total > 0.));
    let has_rows = plan
        .roots
        .iter()
        .flat_map(PlanNode::flatten)
        .any(|(_, node)| node.rows.is_some() || node.actual_rows.is_some());
    let steps: Vec<(usize, &PlanNode)> = plan.roots.iter().flat_map(PlanNode::flatten).collect();
    let note = (total.is_none()).then(|| {
        div()
            .px_2()
            .py_1()
            .text_color(muted)
            .child("This database estimates no costs, so the steps have no cost bars.")
    });
    div()
        .id("plan-steps")
        .size_full()
        .overflow_y_scroll()
        .text_xs()
        .children(note)
        .children(steps.into_iter().map(|(depth, node)| {
            let own = if timed.is_some() {
                node.own_ms()
            } else {
                node.own_cost()
            };
            let share = total
                .zip(own)
                .map(|(total, own)| (own / total).clamp(0., 1.));
            #[expect(clippy::cast_precision_loss, reason = "a depth is small")]
            let indent = px(depth as f32 * 16.);
            h_flex()
                .gap_3()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .pl(indent)
                        .child(
                            h_flex()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_none()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(node.operator.clone()),
                                )
                                .children(node.object.clone().map(|object| {
                                    div().min_w_0().truncate().text_color(muted).child(object)
                                })),
                        )
                        .children(node.detail.clone().map(|detail| {
                            div().min_w_0().truncate().text_color(muted).child(detail)
                        })),
                )
                .children(has_rows.then(|| {
                    div()
                        .flex_none()
                        .w(px(200.))
                        .flex()
                        .justify_end()
                        .text_color(muted)
                        .child(rows_text(node))
                }))
                .children(share.map(|share| {
                    h_flex()
                        .flex_none()
                        .w(px(170.))
                        .gap_2()
                        .child(
                            div()
                                .w(px(120.))
                                .h(px(8.))
                                .rounded_sm()
                                .bg(cx.theme().muted)
                                .child(
                                    div()
                                        .h_full()
                                        .rounded_sm()
                                        .w(relative(share_f32(share)))
                                        .bg(cx.theme().primary),
                                ),
                        )
                        .child(format!("{}%", rounded_share(share * 100.)))
                }))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_server_refuses_what_a_cte_cannot_hold() {
        let column = |name: &str| sql_db::Column {
            name: name.to_owned(),
            type_name: "int".to_owned(),
        };
        let result = |names: &[&str]| {
            ResultSet::new(names.iter().map(|name| column(name)).collect(), Vec::new())
        };
        assert!(tsql_wrap_blocker("select a, b from t", Some(&result(&["a", "b"]))).is_none());
        assert!(tsql_wrap_blocker("  WITH x as (select 1 a) select a from x", None).is_some());
        assert!(tsql_wrap_blocker("select a, a from t", Some(&result(&["a", "A"]))).is_some());
        assert!(tsql_wrap_blocker("select count(*) from t", Some(&result(&[""]))).is_some());
    }
}
