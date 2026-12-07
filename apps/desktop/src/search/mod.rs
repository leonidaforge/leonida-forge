//! The archive search window.
//!
//! One window searches one scope: the archive the explorer is showing, or the
//! configured installation. The scan runs on a background thread and streams
//! batches into the window through a bounded channel, so the foreground keeps
//! repainting and the search applies back-pressure instead of growing without
//! bound. No index is written; the name tables live for the run only.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use gpui::{
    AnyElement, Context, Entity, MouseButton, MouseDownEvent, Pixels, Point, Render, Subscription,
    Task, UniformListScrollHandle, Window, anchored, deferred, div, prelude::*, px, rgb,
    uniform_list,
};
use lforge_core::resource::ResourcePath;
use lforge_core::search::{
    self, Activity, ActivitySnapshot, Event, Filters, Flow, Row, SearchOptions, Summary, TypeGroup,
};

use crate::explorer::Explorer;
use crate::ui;
use crate::ui::assets::Icon;
use crate::ui::text_field::{TextField, TextFieldEvent};
use crate::ui::theme;

/// The most rows the window keeps. A search that reaches it stops and says so.
const RETENTION: usize = 100_000;
/// Rows sent to the window at a time.
const BATCH: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Running,
    Cancelling,
    Complete,
    Cancelled,
    Partial,
}

enum Message {
    Rows(Vec<Row>),
    Progress { done: usize, total: usize },
    Done(Box<Summary>),
    Failed(String),
}

pub struct SearchWindow {
    explorer: Entity<Explorer>,
    query: Entity<TextField>,
    /// The archive the explorer was showing, and its name.
    archive: Option<(PathBuf, String)>,
    installation: Option<PathBuf>,
    scope_installation: bool,
    include_nested: bool,
    group: Option<TypeGroup>,
    rows: Vec<Row>,
    matched: usize,
    /// Root and nested archives the finished run opened.
    archives_opened: usize,
    archives_done: usize,
    archives_total: usize,
    skipped: Vec<String>,
    show_skipped: bool,
    state: State,
    error: Option<String>,
    /// Counters the running search publishes, refreshed by the ticker.
    activity: Option<Arc<Activity>>,
    live: ActivitySnapshot,
    cancel: Option<Arc<AtomicBool>>,
    receiver: Option<Receiver<Message>>,
    _ticker: Option<Task<()>>,
    _query_sub: Subscription,
    /// The menu's row index and the point it opened at.
    menu: Option<(usize, Point<Pixels>)>,
    scroll: UniformListScrollHandle,
}

impl SearchWindow {
    pub fn new(
        explorer: Entity<Explorer>,
        archive: Option<(PathBuf, String)>,
        installation: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| TextField::new("Name, hash or label", cx));
        let subscription = cx.subscribe(&query, |this, _, event, cx| {
            if matches!(event, TextFieldEvent::Submit { .. }) {
                this.start_search(cx);
            }
            cx.notify();
        });
        let scope_installation = archive.is_none() && installation.is_some();
        Self {
            explorer,
            query,
            archive,
            installation,
            scope_installation,
            include_nested: true,
            group: None,
            rows: Vec::new(),
            matched: 0,
            archives_opened: 0,
            archives_done: 0,
            archives_total: 0,
            skipped: Vec::new(),
            show_skipped: false,
            state: State::Idle,
            error: None,
            activity: None,
            live: ActivitySnapshot::default(),
            cancel: None,
            receiver: None,
            _ticker: None,
            _query_sub: subscription,
            menu: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn running(&self) -> bool {
        matches!(self.state, State::Running | State::Cancelling)
    }

    fn start_search(&mut self, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let root = if self.scope_installation {
            self.installation.clone()
        } else {
            self.archive.as_ref().map(|(path, _)| path.clone())
        };
        let Some(root) = root else {
            self.state = State::Partial;
            self.error = Some("No archive or installation is configured.".to_string());
            cx.notify();
            return;
        };
        let query = self.query.read(cx).text().trim().to_string();
        let filters = Filters {
            name: (!query.is_empty()).then_some(query),
            group: self.group,
            ..Filters::default()
        };
        let recursive = self.scope_installation || self.include_nested;
        let core = self.explorer.read(cx).core_access();
        let cancel = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(Activity::new());
        let thread_activity = Arc::clone(&activity);
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Message>(32);
        let thread_cancel = cancel.clone();
        std::thread::Builder::new()
            .name("archive-search".into())
            .spawn(move || {
                let mut batch = Vec::with_capacity(BATCH);
                let mut skipped: Vec<String> = Vec::new();
                let options = SearchOptions {
                    recursive,
                    depth: None,
                    nested: Default::default(),
                    max_matches: Some(RETENTION),
                    executable: core.executable(),
                    executable_error: core.executable_error(),
                    name_files: &[],
                    // Leave cores for the window: the run is already CPU-heavy
                    // per root archive.
                    workers: std::thread::available_parallelism()
                        .map(|count| count.get().min(4))
                        .unwrap_or(1),
                    activity: Some(&thread_activity),
                };
                let result = search::search(
                    &root,
                    &filters,
                    &options,
                    &mut |event| {
                        match event {
                            Event::Match(row) => {
                                batch.push(*row);
                                if batch.len() >= BATCH {
                                    let rows =
                                        std::mem::replace(&mut batch, Vec::with_capacity(BATCH));
                                    if sender.send(Message::Rows(rows)).is_err() {
                                        return Flow::Stop;
                                    }
                                }
                            }
                            Event::Skipped { archive, error } => {
                                skipped.push(format!("{archive}: {error}"));
                            }
                            Event::Progress {
                                archives_done: done,
                                total,
                            } => {
                                // Rows come in batches, and a query with few
                                // matches would show none until the run ends. A
                                // root boundary is a natural place to hand over
                                // what has accumulated.
                                if !batch.is_empty() {
                                    let rows =
                                        std::mem::replace(&mut batch, Vec::with_capacity(BATCH));
                                    if sender.send(Message::Rows(rows)).is_err() {
                                        return Flow::Stop;
                                    }
                                }
                                let _ = sender.send(Message::Progress { done, total });
                            }
                            Event::ArchiveStarted { .. } => {}
                        }
                        Flow::Continue
                    },
                    &thread_cancel,
                );
                if !batch.is_empty() {
                    let _ = sender.send(Message::Rows(batch));
                }
                match result {
                    Ok(summary) => {
                        let _ = sender.send(Message::Done(Box::new(summary)));
                    }
                    Err(reason) => {
                        let _ = sender.send(Message::Failed(reason));
                    }
                }
            })
            .ok();
        self.rows.clear();
        self.matched = 0;
        self.archives_opened = 0;
        self.archives_done = 0;
        self.archives_total = 0;
        self.skipped.clear();
        self.show_skipped = false;
        self.error = None;
        self.state = State::Running;
        self.live = ActivitySnapshot::default();
        self.activity = Some(activity);
        self.cancel = Some(cancel);
        self.receiver = Some(receiver);
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let finished = this.update(cx, |this, cx| this.drain(cx)).unwrap_or(true);
                if finished {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Moves the messages that arrived into the window. Returns whether the
    /// search finished.
    fn drain(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(receiver) = &self.receiver else {
            return true;
        };
        // The engine keeps these current while a root archive is still being
        // read, so the window can show work instead of waiting for a root to
        // finish.
        if let Some(activity) = &self.activity {
            let live = activity.snapshot();
            if live != self.live {
                self.live = live;
            }
        }
        let mut finished = false;
        for _ in 0..2048 {
            match receiver.try_recv() {
                Ok(Message::Rows(rows)) => {
                    append_with_cap(&mut self.rows, rows, RETENTION);
                }
                Ok(Message::Progress { done, total }) => {
                    self.archives_done = done;
                    self.archives_total = total;
                }
                Ok(Message::Done(summary)) => {
                    self.matched = summary.matched;
                    self.archives_opened = summary.archives_opened;
                    self.skipped = summary.skipped;
                    self.state = if summary.cancelled {
                        State::Cancelled
                    } else if summary.complete {
                        State::Complete
                    } else {
                        State::Partial
                    };
                    finished = true;
                }
                Ok(Message::Failed(reason)) => {
                    self.state = State::Partial;
                    self.error = Some(reason);
                    finished = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.running() {
                        self.state = State::Partial;
                    }
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.receiver = None;
            self.cancel = None;
            self.activity = None;
        }
        cx.notify();
        finished
    }

    fn cancel_search(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
            self.state = State::Cancelling;
            cx.notify();
        }
    }

    fn scope_root(&self) -> Option<PathBuf> {
        if self.scope_installation {
            self.installation.clone()
        } else {
            self.archive.as_ref().map(|(path, _)| path.clone())
        }
    }

    fn reveal(&mut self, index: usize, open: bool, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(root) = reveal_root(&row.path) else {
            return;
        };
        self.menu = None;
        let resource = row.path;
        self.explorer.update(cx, |explorer, cx| {
            explorer.reveal_entry(&root, &resource, open, cx);
        });
        cx.notify();
    }

    fn inspect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(root) = self.scope_root() else {
            return;
        };
        self.menu = None;
        let resource = row.path;
        self.explorer.update(cx, |explorer, cx| {
            explorer.open_resource_inspector(&root, &resource, cx);
        });
        cx.notify();
    }

    fn save_as(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let Some(root) = self.scope_root() else {
            return;
        };
        self.menu = None;
        let label = row.entry.display();
        let total = row.entry.logical_size;
        let resource = Arc::new(row.path);
        self.explorer.update(cx, |explorer, cx| {
            explorer.start_export_resource(root, resource, label, total, cx);
        });
        cx.notify();
    }

    fn cycle_scope(&mut self, installation: bool, cx: &mut Context<Self>) {
        self.scope_installation = installation;
        cx.notify();
    }

    fn cycle_group(&mut self, cx: &mut Context<Self>) {
        self.group = match self.group {
            None => Some(TypeGroup::Models),
            Some(TypeGroup::Models) => Some(TypeGroup::Scripts),
            Some(TypeGroup::Scripts) => Some(TypeGroup::Audio),
            Some(TypeGroup::Audio) => Some(TypeGroup::Video),
            Some(TypeGroup::Video) => Some(TypeGroup::Textures),
            Some(TypeGroup::Textures) => Some(TypeGroup::Other),
            Some(TypeGroup::Other) => None,
        };
        cx.notify();
    }

    fn status_text(&self) -> String {
        let skipped = self.skipped.len();
        match self.state {
            State::Idle => "Press Search to scan.".to_string(),
            State::Running => running_text(&self.live, skipped),
            State::Cancelling => format!("Cancelling… {}", running_text(&self.live, skipped)),
            State::Complete => {
                complete_text(self.matched, self.archives_opened.max(self.archives_done))
            }
            State::Cancelled => format!(
                "Cancelled (partial) · {} matches",
                self.matched.max(self.rows.len())
            ),
            State::Partial => {
                let mut parts = vec![format!("{} matches", self.matched.max(self.rows.len()))];
                if skipped > 0 {
                    parts.push(format!("{skipped} branches skipped"));
                }
                if self.matched >= RETENTION {
                    parts.push(format!("showing first {RETENTION}"));
                }
                if let Some(error) = &self.error {
                    parts.push(error.clone());
                }
                format!("Incomplete · {}", parts.join(" · "))
            }
        }
    }

    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement {
        let archive_label = self
            .archive
            .as_ref()
            .map(|(_, label)| label.clone())
            .unwrap_or_else(|| "No archive".to_string());
        let installation_available = self.installation.is_some();
        let group = self.group.map(TypeGroup::label).unwrap_or("all types");
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(div().w(px(320.)).child(self.query.clone()))
            .child(
                ui::button("scope-archive", format!("Archive: {archive_label}"))
                    .when(!self.scope_installation, |el| el.bg(rgb(theme::SELECTION)))
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_scope(false, cx))),
            )
            .child(
                ui::button("scope-installation", "Installation")
                    .when(self.scope_installation, |el| el.bg(rgb(theme::SELECTION)))
                    .when(!installation_available, |el| {
                        el.text_color(rgb(theme::TEXT_DISABLED))
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_scope(true, cx))),
            )
            .child(
                ui::button(
                    "include-nested",
                    if self.include_nested {
                        "Nested: on"
                    } else {
                        "Nested: off"
                    },
                )
                .when(self.include_nested, |el| el.bg(rgb(theme::SELECTION)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.include_nested = !this.include_nested;
                    cx.notify();
                })),
            )
            .child(
                ui::button("type-group", format!("Type: {group}"))
                    .on_click(cx.listener(|this, _, _, cx| this.cycle_group(cx))),
            )
            .child(div().flex_1())
            .child(
                ui::button("search-run", "Search").when(!self.running(), |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.start_search(cx)))
                }),
            )
            .when(self.running(), |el| {
                el.child(
                    ui::button("search-cancel", "Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_search(cx))),
                )
            })
    }

    fn render_status(&self) -> impl IntoElement {
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .text_xs()
            .text_color(rgb(theme::TEXT_MUTED))
            .child(self.status_text());
        if !self.skipped.is_empty() {
            row = row.child(ui::small_button(
                "toggle-skipped",
                if self.show_skipped {
                    "Hide skipped"
                } else {
                    "Show skipped"
                },
            ));
        }
        row
    }

    fn render_row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let name = row.entry.display();
        let path = row.path.display();
        let extension = row.extension().unwrap_or_else(|| "-".to_string());
        let kind = row.entry.type_id.map_or_else(
            || "unknown type".to_string(),
            |type_id| format!("type {type_id}"),
        );
        let item = div()
            .id(("search-row", index))
            .flex()
            .items_center()
            .gap_2()
            .h(px(26.))
            .px_2()
            .rounded_sm()
            .hover(|el| el.bg(rgb(theme::HOVER)))
            .child(ui::icon(Icon::File, px(14.), theme::TEXT_MUTED))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(
                div()
                    .w(px(420.))
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(path),
            )
            .child(
                div()
                    .w(px(110.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("{extension} · {kind}")),
            );
        item.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.menu = Some((index, event.position));
                cx.notify();
            }),
        )
        .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
            cx.stop_propagation();
            if event.click_count() >= 2 {
                this.reveal(index, true, cx);
            }
        }))
        .into_any_element()
    }

    fn render_menu(&self, index: usize, cx: &Context<Self>) -> impl IntoElement {
        ui::menu_panel()
            .occlude()
            .child(
                ui::menu_item("search-reveal", "Reveal in Explorer", false, true, None)
                    .on_click(cx.listener(move |this, _, _, cx| this.reveal(index, false, cx))),
            )
            .child(
                ui::menu_item("search-open", "Open", false, true, None)
                    .on_click(cx.listener(move |this, _, _, cx| this.reveal(index, true, cx))),
            )
            .child(
                ui::menu_item(
                    "search-inspector",
                    "Open in Binary Inspector",
                    false,
                    true,
                    None,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.inspect(index, cx))),
            )
            .child(
                ui::menu_item("search-save", "Save As…", false, true, None)
                    .on_click(cx.listener(move |this, _, _, cx| this.save_as(index, cx))),
            )
    }
}

impl Render for SearchWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.len();
        let menu = self.menu;
        let skipped = self.skipped.clone();
        let show_skipped = self.show_skipped;
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .font_family(theme::UI_FONT)
            .text_sm()
            .child(self.render_header(cx))
            .child(self.render_status())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(px(24.))
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(theme::BORDER))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(div().flex_1().child("Name"))
                    .child(div().w(px(420.)).child("Canonical path"))
                    .child(div().w(px(110.)).child("Type")),
            )
            .child(
                uniform_list(
                    "search-results",
                    rows,
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range
                            .map(|index| this.render_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1()
                .px_2(),
            )
            .when(show_skipped && !skipped.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .max_h(px(160.))
                        .overflow_hidden()
                        .border_t_1()
                        .border_color(rgb(theme::BORDER))
                        .px_3()
                        .py_2()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .children(
                            skipped
                                .into_iter()
                                .take(50)
                                .map(|line| div().truncate().child(line)),
                        ),
                )
            })
            .when_some(menu, |el, (index, position)| {
                el.child(
                    deferred(
                        anchored()
                            .position(position)
                            .snap_to_window_with_margin(px(4.))
                            .child(self.render_menu(index, cx)),
                    )
                    .priority(3),
                )
            })
    }
}

/// Adds a batch to `rows`, keeping at most `cap` rows. Returns how many rows
/// the batch held that the cap dropped, so the status can say the list is the
/// first `cap` results.
fn append_with_cap<T>(rows: &mut Vec<T>, batch: Vec<T>, cap: usize) -> usize {
    let room = cap.saturating_sub(rows.len());
    let mut batch = batch;
    let dropped = batch.len().saturating_sub(room);
    batch.truncate(room);
    rows.extend(batch);
    dropped
}

/// The line a finished run shows. `archives` counts every archive the engine
/// opened, root and nested, which is the figure the CLI reports.
fn complete_text(matched: usize, archives: usize) -> String {
    format!("Complete · {matched} matches in {archives} archives")
}

/// The archive file a row was found in, which is where revealing it starts.
///
/// A row's path begins at the root archive the sweep read, so the scope root
/// is the wrong start whenever the scope is the installation: it would drop
/// the archive file and look for the entry in a directory that does not exist.
fn reveal_root(path: &ResourcePath) -> Option<PathBuf> {
    let name = path.root_name();
    if name.is_empty() {
        return None;
    }
    Some(PathBuf::from(
        name.replace('/', std::path::MAIN_SEPARATOR_STR),
    ))
}

/// The line a running search shows.
///
/// The engine keeps these counters current while a root archive is still being
/// read, so a long branch moves the line instead of freezing it. The count is
/// a running one, not a percentage: how many nested archives a scope holds is
/// only known once the walk reaches them.
fn running_text(live: &ActivitySnapshot, skipped: usize) -> String {
    let mut text = format!(
        "Scanning {} of {} roots · {} archives opened · {} matches",
        live.roots_done, live.roots_total, live.archives_opened, live.matched
    );
    let reading = live.roots_started.saturating_sub(live.roots_done);
    if reading > 1 {
        text.push_str(&format!(" · {reading} in flight"));
    }
    if skipped > 0 {
        text.push_str(&format!(" · {skipped} skipped"));
    }
    if !live.current.is_empty() {
        text.push_str(" · ");
        text.push_str(&shorten(&live.current, 32));
    }
    text
}

/// Keeps the end of `text`, which is the part that names an archive.
fn shorten(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    let tail: String = text.chars().skip(count - limit + 1).collect();
    format!("…{tail}")
}

impl Drop for SearchWindow {
    fn drop(&mut self) {
        // The worker thread outlives the window unless it is told to stop; the
        // channel alone only ends it when it next tries to send a batch.
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_is_kept_up_to_the_retention_cap() {
        let mut rows = vec![1u32, 2];
        assert_eq!(append_with_cap(&mut rows, vec![3, 4, 5], 3), 2);
        assert_eq!(rows, [1, 2, 3]);
        // A batch for a full list retains nothing and says so.
        assert_eq!(append_with_cap(&mut rows, vec![6], 3), 1);
        assert_eq!(rows, [1, 2, 3]);
    }

    #[test]
    fn a_batch_inside_the_cap_is_kept_whole() {
        let mut rows = Vec::new();
        assert_eq!(append_with_cap(&mut rows, vec![1, 2, 3], 10), 0);
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn the_completion_line_counts_the_archives_the_engine_opened() {
        // A nested run opens far more archives than the scope holds files, so
        // the window reports the opened count the CLI prints, not the sweep.
        assert_eq!(
            complete_text(17, 4373),
            "Complete · 17 matches in 4373 archives"
        );
    }

    #[test]
    fn a_row_is_revealed_from_the_archive_file_it_was_found_in() {
        // An installation-wide sweep roots every row at the archive it read,
        // so the reveal has to start there and not at the installation.
        let path = ResourcePath::root("D:/GTA VI/audio.rpf");
        let root = reveal_root(&path).expect("a row names its archive");
        assert!(root.to_string_lossy().ends_with("audio.rpf"), "{root:?}");
        assert!(!root.to_string_lossy().contains('/'), "{root:?}");
    }

    #[test]
    fn the_running_line_moves_while_a_root_is_still_being_read() {
        // No root has been handed over yet, so a line built only from root
        // completions would sit still for minutes.
        let live = ActivitySnapshot {
            roots_total: 22,
            roots_started: 3,
            roots_done: 0,
            archives_opened: 431,
            matched: 2,
            skipped: 0,
            current: "0xCCC9D2997C8D6F95.rpf".to_string(),
        };
        let text = running_text(&live, 0);
        assert_eq!(
            text,
            "Scanning 0 of 22 roots · 431 archives opened · 2 matches · 3 in flight · 0xCCC9D2997C8D6F95.rpf"
        );
    }

    #[test]
    fn the_running_line_mentions_skips_only_when_there_are_some() {
        let live = ActivitySnapshot {
            roots_total: 1,
            roots_started: 1,
            roots_done: 1,
            archives_opened: 104,
            matched: 3,
            skipped: 0,
            current: String::new(),
        };
        assert!(!running_text(&live, 0).contains("skipped"));
        assert!(running_text(&live, 2).contains("2 skipped"));
        assert!(!running_text(&live, 0).contains("reading"));
    }

    #[test]
    fn a_long_current_archive_keeps_its_tail() {
        let live = ActivitySnapshot {
            current: "audio.rpf!0xCCC9D2997C8D6F95.rpf!0x0000000F13923C".to_string(),
            ..ActivitySnapshot::default()
        };
        let text = running_text(&live, 0);
        assert!(text.ends_with("0x0000000F13923C"), "{text}");
        assert!(text.contains('…'));
    }
}
