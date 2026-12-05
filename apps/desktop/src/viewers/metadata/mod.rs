//! A read-only view of a decoded metadata document.
//!
//! Both encodings the census found open here: a `PSIN` container (its schema
//! and instance blocks) and an `RBF0` payload (its name table and element
//! tree). The rows are a pre-order walk of the decoded document, built by
//! [`tree`] on a background thread so the window never stalls on a large one. A
//! row expands and collapses, a filter keeps the rows that match and the
//! ancestors that hold them, and a row can be copied as text.
//!
//! A `PSIN` container keeps its stored hashes as the identity: a name the name
//! table reproduces is shown beside its hash, never in place of it. An `RBF0`
//! payload stores its names, and they are shown as they are.

mod tree;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, ScrollStrategy, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, rgb, uniform_list,
};
use lforge_core::resource::ResourcePath;
use lforge_rage9::schema::Catalog;

use crate::files::Access;
use crate::ui;
use crate::ui::theme;

const TOOLBAR_HEIGHT: f32 = 40.;
const STATUS_BAR_HEIGHT: f32 = 26.;
const ROW_HEIGHT: f32 = 22.;
const INDENT: f32 = 14.;
const CANDIDATES_WIDTH: f32 = 240.;

/// What the window shows.
enum State {
    Loading,
    Failed(String),
    Ready(Box<Ready>),
}

struct Ready {
    tree: tree::Tree,
    /// The path the container was read from, for the status bar.
    source: String,
    /// What naming the document offers: the hashes a name table resolves, or
    /// the names the payload itself defines.
    names: String,
    /// The decoded container, kept so the rows after the first page can be
    /// built without reading the file again.
    document: Arc<lforge_core::metadata::Document>,
    /// The names that label the rows of a later page.
    catalog: Arc<Catalog>,
}

impl Ready {
    /// Whether `index` is the row that loads the next page rather than a row of
    /// the document. It sits last while the document holds more rows.
    fn at_more(&self, index: usize) -> bool {
        self.tree.has_more && index + 1 == self.tree.rows.len()
    }
}

/// A decoded container and the two things a later page needs: the document and
/// the names that label it.
struct Decoded {
    tree: tree::Tree,
    names: String,
    document: Arc<lforge_core::metadata::Document>,
    catalog: Arc<Catalog>,
}

/// A window over one metadata container.
pub struct MetadataViewer {
    title: String,
    state: State,
    /// Indices of the rows the user collapsed.
    collapsed: HashSet<usize>,
    /// The index of the selected row in the visible list.
    selected: usize,
    filter: Entity<ui::text_field::TextField>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _load: Task<()>,
    /// The page read in progress, if any.
    _page: Option<Task<()>>,
}

impl MetadataViewer {
    pub fn new(
        path: PathBuf,
        resource: Option<Arc<ResourcePath>>,
        access: Access,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = identity(&path, resource.as_deref());
        let filter =
            cx.new(|cx| ui::text_field::TextField::new("Filter structures, fields, values", cx));
        let decode = cx.background_spawn({
            let path = path.clone();
            async move { decode(&path, &access) }
        });
        let load = cx.spawn(async move |this, cx| {
            let result = decode.await;
            this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(decoded) => {
                        let source = this.title.clone();
                        let Decoded {
                            mut tree,
                            names,
                            document,
                            catalog,
                        } = decoded;
                        if tree.has_more {
                            tree.rows.push(more_row(tree.loaded));
                        }
                        State::Ready(Box::new(Ready {
                            tree,
                            source,
                            names,
                            document,
                            catalog,
                        }))
                    }
                    Err(err) => State::Failed(err),
                };
                this.selected = 0;
                cx.notify();
            })
            .ok();
        });
        Self {
            title,
            state: State::Loading,
            collapsed: HashSet::new(),
            selected: 0,
            filter,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _load: load,
            _page: None,
        }
    }

    fn ready(&self) -> Option<&Ready> {
        match &self.state {
            State::Ready(ready) => Some(ready),
            _ => None,
        }
    }

    fn ready_mut(&mut self) -> Option<&mut Ready> {
        match &mut self.state {
            State::Ready(ready) => Some(ready),
            _ => None,
        }
    }

    /// Whether the row at `index` is the row that loads the next page.
    fn at_more(&self, index: usize) -> bool {
        self.ready().is_some_and(|ready| ready.at_more(index))
    }

    /// Builds the page after the rows already loaded and appends its rows.
    ///
    /// The rows already on screen keep their indices, so the collapse set and
    /// the selection stay on the rows the user chose.
    fn extend_page(&mut self, cx: &mut Context<Self>) {
        if self._page.is_some() {
            return;
        }
        let Some(ready) = self.ready() else {
            return;
        };
        if !ready.tree.has_more {
            return;
        }
        let skip = ready.tree.loaded;
        let document = ready.document.clone();
        let catalog = ready.catalog.clone();
        self._page = Some(cx.spawn(async move |this, cx| {
            let page = cx
                .background_spawn(async move { tree::page_of(&document, &catalog, skip) })
                .await;
            this.update(cx, |this, cx| {
                this._page = None;
                this.append_page(page, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    fn append_page(&mut self, page: tree::Tree, cx: &mut Context<Self>) {
        let Some(ready) = self.ready_mut() else {
            return;
        };
        if ready.tree.has_more {
            ready.tree.rows.pop();
        }
        ready.tree.rows.extend(page.rows);
        ready.tree.has_more = page.has_more;
        ready.tree.loaded = page.loaded;
        ready.tree.status = page.status;
        ready.tree.issues.extend(page.issues);
        if ready.tree.has_more {
            let loaded = ready.tree.loaded;
            ready.tree.rows.push(more_row(loaded));
        }
        cx.notify();
    }

    fn visible(&self, cx: &Context<Self>) -> Vec<usize> {
        let Some(ready) = self.ready() else {
            return Vec::new();
        };
        let filter = self.filter.read(cx).text().to_string();
        ready.tree.visible(&self.collapsed, &filter)
    }

    fn toggle(&mut self, row: usize) {
        let Some(ready) = self.ready() else {
            return;
        };
        if !ready.tree.rows.get(row).is_some_and(|row| row.expandable) {
            return;
        }
        if !self.collapsed.remove(&row) {
            self.collapsed.insert(row);
        }
    }

    fn copy_row(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible(cx);
        let Some(&row) = visible.get(self.selected) else {
            return;
        };
        if self.at_more(row) {
            return;
        }
        let Some(item) = self.ready().and_then(|ready| ready.tree.rows.get(row)) else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(item.copy.clone()));
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        let visible = self.visible(cx);
        if visible.is_empty() {
            return;
        }
        self.selected = index.min(visible.len() - 1);
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Center);
        cx.notify();
    }

    fn move_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        let visible = self.visible(cx);
        if visible.is_empty() {
            return;
        }
        let next = (self.selected as isize + delta).clamp(0, visible.len() as isize - 1) as usize;
        self.select(next, cx);
    }

    fn collapse_selected(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible(cx);
        let Some(&row) = visible.get(self.selected) else {
            return;
        };
        if self.ready().is_some_and(|ready| {
            ready
                .tree
                .rows
                .get(row)
                .is_some_and(|entry| entry.expandable)
        }) && !self.collapsed.contains(&row)
        {
            self.collapsed.insert(row);
            cx.notify();
            return;
        }
        // Already collapsed or a leaf: step to the row that holds it.
        if let Some(parent) = self.ready().and_then(|ready| ready.tree.parent(row))
            && let Some(position) = visible.iter().position(|index| *index == parent)
        {
            self.select(position, cx);
        }
    }

    fn expand_selected(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible(cx);
        let Some(&row) = visible.get(self.selected) else {
            return;
        };
        if self.collapsed.remove(&row) {
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let shortcut = keystroke.modifiers.control || keystroke.modifiers.platform;
        match keystroke.key.as_str() {
            "down" => self.move_by(1, cx),
            "up" => self.move_by(-1, cx),
            "pagedown" => self.move_by(page_rows(window), cx),
            "pageup" => self.move_by(-page_rows(window), cx),
            "left" => self.collapse_selected(cx),
            "right" => self.expand_selected(cx),
            "home" => self.select(0, cx),
            "end" => {
                let last = self.visible(cx).len().saturating_sub(1);
                self.select(last, cx);
            }
            "enter" | "space" => {
                let visible = self.visible(cx);
                if let Some(&row) = visible.get(self.selected) {
                    if self.at_more(row) {
                        self.extend_page(cx);
                    } else {
                        self.toggle(row);
                        cx.notify();
                    }
                }
            }
            "c" if shortcut => self.copy_row(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn rows(
        &self,
        range: std::ops::Range<usize>,
        visible: &[usize],
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(ready) = self.ready() else {
            return Vec::new();
        };
        range
            .map(|position| match visible.get(position) {
                Some(&index) => match ready.tree.rows.get(index) {
                    Some(row) => self.row(position, index, row, &ready.tree, cx),
                    None => div().into_any_element(),
                },
                None => div().into_any_element(),
            })
            .collect()
    }

    fn row(
        &self,
        position: usize,
        index: usize,
        row: &tree::Row,
        whole: &tree::Tree,
        cx: &Context<Self>,
    ) -> AnyElement {
        let selected = position == self.selected;
        let collapsed = self.collapsed.contains(&index);
        let color = match row.tone {
            tree::Tone::Normal => theme::TEXT,
            tree::Tone::Muted => theme::TEXT_MUTED,
            tree::Tone::Accent => theme::ACCENT,
            tree::Tone::Warning => theme::ERROR,
        };
        let chevron = if row.expandable {
            if collapsed { "▸" } else { "▾" }
        } else {
            " "
        };
        let below = whole.descendants(index);
        div()
            .id(("metadata-row", index))
            .flex()
            .items_center()
            .gap_1()
            .h(px(ROW_HEIGHT))
            .pl(px(8. + row.depth as f32 * INDENT))
            .pr_2()
            .whitespace_nowrap()
            .overflow_hidden()
            .rounded_sm()
            .cursor_pointer()
            .when(selected, |el| el.bg(rgb(theme::SELECTION)))
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.focus.focus(window, cx);
                    this.selected = position;
                    // The last row of a document larger than one page loads
                    // the next page; every other row folds and unfolds.
                    if this.at_more(index) {
                        this.extend_page(cx);
                    } else {
                        this.toggle(index);
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(12.))
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(chevron),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(theme::MONO_FONT)
                    .text_color(rgb(color))
                    .child(row.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(row.detail.clone()),
            )
            .children((row.expandable && below > 0).then(|| {
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(theme::TEXT_DISABLED))
                    .child(format!("{below} below"))
            }))
            .into_any_element()
    }
}

impl Render for MetadataViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let visible = self.visible(cx);
        // A filter can hide the row the selection pointed at. The selection
        // must stay on a row that is actually shown, so copying and the next
        // key press act on what the window displays.
        clamp_selected(&mut self.selected, visible.len());
        let (status, summary, source, names) = match &self.state {
            State::Loading => (
                "loading",
                "Reading the document…".to_string(),
                String::new(),
                String::new(),
            ),
            State::Failed(err) => ("failed", err.clone(), String::new(), String::new()),
            State::Ready(ready) => (
                ready.tree.status,
                ready.tree.summary.clone(),
                ready.source.clone(),
                ready.names.clone(),
            ),
        };
        let issues = self.ready().map_or(0, |ready| ready.tree.issues.len());
        let more = self.ready().is_some_and(|ready| ready.tree.has_more);
        let loaded = self.ready().map_or(0, |ready| ready.tree.loaded);
        let rows_line = if more {
            format!("{loaded} rows loaded")
        } else {
            format!("{loaded} rows")
        };

        let content: AnyElement = match content_area(&self.state, visible.len()) {
            ContentArea::Rows => uniform_list(
                "metadata-rows",
                visible.len(),
                cx.processor(move |this, range, _window, cx| {
                    let visible = this.visible(cx);
                    this.rows(range, &visible, cx)
                }),
            )
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .into_any_element(),
            ContentArea::Message { title, detail } => ui::centered_message(title, detail),
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .font_family(theme::UI_FONT)
            .text_sm()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus.focus(window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1p5()
                    .h(px(TOOLBAR_HEIGHT))
                    .px_2()
                    .border_b_1()
                    .border_color(rgb(theme::BORDER))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(summary.clone()),
                    )
                    .child(div().w(px(CANDIDATES_WIDTH)).child(self.filter.clone()))
                    .child(ui::button("meta-expand", "Expand").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.collapsed.clear();
                            cx.notify();
                        },
                    )))
                    .child(
                        ui::button("meta-collapse", "Collapse").on_click(cx.listener(
                            |this, _, _, cx| {
                                let Some(ready) = this.ready() else {
                                    return;
                                };
                                this.collapsed = ready
                                    .tree
                                    .rows
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, row)| row.expandable)
                                    .map(|(index, _)| index)
                                    .collect();
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        ui::button("meta-copy", "Copy Row")
                            .on_click(cx.listener(|this, _, _, cx| this.copy_row(cx))),
                    ),
            )
            .child(
                // The list is a flex item that takes the height left between
                // the toolbar and the status bar. It must sit in a flex column:
                // in a block box its `flex_1` means nothing, it measures its
                // own intrinsic height and paints nothing.
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(rgb(theme::PANEL))
                    .child(content),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .h(px(STATUS_BAR_HEIGHT))
                    .px_3()
                    .border_t_1()
                    .border_color(rgb(theme::BORDER))
                    .text_xs()
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(if source.is_empty() {
                                self.title.clone()
                            } else {
                                source
                            }),
                    )
                    .child(format!(
                        "{status}  \u{00B7}  {rows_line}  \u{00B7}  {names}{}{}{}",
                        if issues > 0 {
                            format!("  \u{00B7}  {issues} issues")
                        } else {
                            String::new()
                        },
                        if more {
                            "  \u{00B7}  more rows below, click the last row"
                        } else {
                            ""
                        },
                        if focused {
                            ""
                        } else {
                            "  \u{00B7}  click to use the keyboard"
                        },
                    )),
            )
    }
}

/// Opens the metadata viewer on `path`, described by its canonical resource
/// path when the entry came from an archive.
pub(crate) fn open(
    path: PathBuf,
    resource: Option<Arc<ResourcePath>>,
    access: Access,
    cx: &mut App,
) {
    let title = identity(&path, resource.as_deref());
    let options = gpui::WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
            None,
            gpui::size(px(1100.), px(760.)),
            cx,
        ))),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(format!("{title} — Leonida Forge").into()),
            ..Default::default()
        }),
        window_min_size: Some(gpui::size(px(720.), px(420.))),
        ..Default::default()
    };
    if let Err(err) = cx.open_window(options, |window, cx| {
        ui::close_through_gpui(window, cx);
        let viewer = cx.new(|cx| MetadataViewer::new(path, resource, access, window, cx));
        let focus = viewer.read(cx).focus.clone();
        focus.focus(window, cx);
        viewer
    }) {
        log::error!("failed to open metadata viewer: {err:#}");
    }
}

/// The rows one Page Up or Page Down moves: the rows the viewport shows
/// between the toolbar and the status bar, less one for context.
fn page_rows(window: &Window) -> isize {
    page_rows_for(f32::from(window.viewport_size().height))
}

fn page_rows_for(viewport_height: f32) -> isize {
    let rows = ((viewport_height - TOOLBAR_HEIGHT - STATUS_BAR_HEIGHT) / ROW_HEIGHT).floor();
    (rows as isize - 1).max(1)
}

/// The row a document longer than one page ends with. It is not a document
/// row: clicking it or pressing Enter on it loads the next page.
fn more_row(loaded: usize) -> tree::Row {
    tree::Row {
        depth: 0,
        label: "Load more rows".to_string(),
        detail: format!("{loaded} rows loaded so far"),
        copy: String::new(),
        expandable: false,
        tone: tree::Tone::Accent,
    }
}

/// Keeps the selected position inside a list of `visible` rows.
fn clamp_selected(selected: &mut usize, visible: usize) {
    if *selected >= visible {
        *selected = visible.saturating_sub(1);
    }
}

/// The detail line a document with no rows reports, so the reason is visible
/// rather than implied.
fn empty_document_detail(tree: &tree::Tree) -> String {
    if !tree.issues.is_empty() {
        return tree.issues.join("; ");
    }
    "the document carries no elements, fields, attributes or text".to_string()
}

/// What the area between the toolbar and the status bar shows.
///
/// A decoded document with rows is a list. Everything else is a message, so a
/// viewer never presents an unexplained blank area: a document with no rows, a
/// filter that matches nothing and a failed decode each say what they are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ContentArea {
    Rows,
    Message {
        title: &'static str,
        detail: Option<String>,
    },
}

fn content_area(state: &State, visible: usize) -> ContentArea {
    match state {
        State::Loading => ContentArea::Message {
            title: "Reading the metadata document.",
            detail: None,
        },
        State::Failed(err) => ContentArea::Message {
            title: "This metadata document cannot be decoded.",
            detail: Some(err.clone()),
        },
        State::Ready(ready) if ready.tree.rows.is_empty() => ContentArea::Message {
            title: "This metadata document has no rows to show.",
            detail: Some(empty_document_detail(&ready.tree)),
        },
        State::Ready(_) if visible == 0 => ContentArea::Message {
            title: "No row matches the filter.",
            detail: Some("Clear the filter to see the whole document.".to_string()),
        },
        State::Ready(_) => ContentArea::Rows,
    }
}

/// Reads and decodes `path`.
///
/// The format comes from the payload's own signature: a `PSIN` container is
/// decoded by its schema, an `RBF0` payload by its grammar, and both become the
/// same rows. What names the document is what its status line reports.
fn decode(path: &Path, access: &Access) -> Result<Decoded, String> {
    let bytes = crate::files::read_with(path, access).map_err(|err| err.to_string())?;
    // A `0DRP` resource stores a graphics segment after its system pages. The
    // row's page table says where the second segment starts, so it is read
    // before decoding; without it the decoder can only read a resource whose
    // pages are all system data.
    let split = if lforge_rage9::odrp::is_odrp(&bytes) {
        crate::files::open_binary_with(path, access)
            .ok()
            .and_then(|binary| {
                crate::files::resource_split_with(path, access, &binary.source)
                    .ok()
                    .flatten()
            })
    } else {
        None
    };
    let document =
        lforge_core::metadata::decode_with_split(&bytes, split).map_err(|err| err.to_string())?;
    let (catalog, naming) = names_for(path);
    let catalog = Arc::new(catalog);
    let mut tree = tree::page_of(&document, &catalog, 0);
    note_naming(&mut tree, naming);
    let names = match &document {
        lforge_core::metadata::Document::Pso(_) => named_line(&catalog),
        lforge_core::metadata::Document::Pmap(document) => format!(
            "{}  \u{00B7}  {} types  \u{00B7}  {} records",
            named_line(&catalog),
            document.types.len(),
            document.record_count()
        ),
        lforge_core::metadata::Document::Rbf0(document) => {
            format!("{} names in the document", document.names.len())
        }
        lforge_core::metadata::Document::Odrp(document) => format!(
            "{}  \u{00B7}  {} text values",
            named_line(&catalog),
            document.text_count()
        ),
    };
    Ok(Decoded {
        tree,
        names,
        document: Arc::new(document),
        catalog,
    })
}

/// A name table that could not be read is reported with the row list, because
/// an archive with no names and an archive whose names failed to load look the
/// same otherwise.
fn note_naming(tree: &mut tree::Tree, naming: Option<String>) {
    if let Some(note) = naming {
        tree.issues.push(note);
    }
}

/// How the viewer names what it shows: the canonical resource path when the
/// entry came from an archive, else the file name. A payload read through a
/// temporary spool file is never named by that file.
fn identity(path: &Path, resource: Option<&ResourcePath>) -> String {
    match resource {
        Some(resource) => resource.display(),
        None => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
    }
}

/// What the status bar says about naming: how many hashes have a candidate,
/// and how many of those are ambiguous.
fn named_line(names: &Catalog) -> String {
    let counts = names.status_counts();
    let ambiguous = counts
        .get(&lforge_rage9::schema::Status::Ambiguous)
        .copied()
        .unwrap_or(0);
    format!(
        "{} hashes named  \u{00B7}  {} ambiguous",
        names.len(),
        ambiguous
    )
}

/// The name tables of the archive holding `path`, read by the same loader the
/// CLI uses: a `--name-file`-style sidecar, a metadata name file beside the
/// archive, then the built-in tables. The second value is what the loader said
/// when it refused a file, so the viewer can report it.
fn names_for(path: &Path) -> (Catalog, Option<String>) {
    let catalog = Catalog::new();
    let Some((archive, _)) = crate::files::split_location(path) else {
        return (catalog, None);
    };
    let tables = match lforge_core::access::load_name_tables(archive, &[]) {
        Ok(tables) => tables,
        Err(err) => {
            return (
                catalog,
                Some(format!(
                    "the name tables beside the archive were not read: {err}"
                )),
            );
        }
    };
    let mut catalog = tables.catalog();
    for (_, schema) in tables.schema {
        catalog.merge(schema);
    }
    (catalog, None)
}

#[cfg(test)]
mod tests {
    use lforge_core::resource::{EntryId, ResourcePath};
    use lforge_rage9::rpf::names::Key;

    use super::{ContentArea, Ready, State, content_area, identity};

    fn named(key: u64, name: &'static str, type_id: u8) -> EntryId {
        EntryId::new(
            Some(Key::Hash64(key)),
            Some(type_id),
            Some(name.to_string()),
        )
    }

    #[test]
    fn a_window_names_the_row_by_its_canonical_path() {
        let path = ResourcePath::root("data.rpf")
            .push(named(0x11, "packs/camera.rpf", 0))
            .with_entry(named(0x22, "packs/camera/cam.zmt", 11));
        assert_eq!(
            identity(std::path::Path::new("/tmp/spool-1234"), Some(&path)),
            "data.rpf!packs/camera.rpf!packs/camera/cam.zmt"
        );
    }

    #[test]
    fn a_payload_without_a_resource_path_is_named_by_its_file() {
        assert_eq!(
            identity(std::path::Path::new("C:/game/data/thing.zmt"), None),
            "thing.zmt"
        );
    }

    fn ready(rows: usize, issues: &[&str]) -> State {
        ready_with(rows, issues, false)
    }

    /// A ready state over `rows` document rows, optionally ending with the row
    /// that loads the next page.
    fn ready_with(rows: usize, issues: &[&str], more: bool) -> State {
        let mut tree = super::tree::Tree {
            rows: (0..rows)
                .map(|index| super::tree::Row {
                    depth: 0,
                    label: format!("row {index}"),
                    detail: String::new(),
                    copy: String::new(),
                    expandable: false,
                    tone: super::tree::Tone::Normal,
                })
                .collect(),
            status: "decoded",
            summary: String::new(),
            issues: issues.iter().map(|issue| issue.to_string()).collect(),
            has_more: more,
            loaded: rows,
        };
        if more {
            tree.rows.push(super::more_row(rows));
        }
        State::Ready(Box::new(Ready {
            tree,
            source: String::new(),
            names: String::new(),
            document: std::sync::Arc::new(lforge_core::metadata::Document::Pso(
                lforge_rage9::psin::pso::Document {
                    structures: Vec::new(),
                    enums: Vec::new(),
                    blocks: Vec::new(),
                    header: None,
                    truncated: false,
                    issues: Vec::new(),
                },
            )),
            catalog: std::sync::Arc::new(lforge_rage9::schema::Catalog::new()),
        }))
    }

    #[test]
    fn the_row_that_loads_the_next_page_is_last_and_not_a_document_row() {
        let State::Ready(paged) = ready_with(3, &[], true) else {
            panic!("a ready state");
        };
        assert!(paged.at_more(3), "the last row loads the next page");
        assert!(!paged.at_more(2), "a document row does not load a page");
        let State::Ready(done) = ready(3, &[]) else {
            panic!("a ready state");
        };
        assert!(!done.at_more(3), "a whole document has no load-more row");
    }

    #[test]
    fn a_decoded_document_with_rows_is_a_list() {
        assert_eq!(content_area(&ready(3, &[]), 3), ContentArea::Rows);
        // A filtered list still has rows to draw.
        assert_eq!(content_area(&ready(3, &[]), 1), ContentArea::Rows);
    }

    #[test]
    fn a_document_with_no_rows_says_so() {
        match content_area(&ready(0, &[]), 0) {
            ContentArea::Message { title, detail } => {
                assert!(title.contains("no rows"), "{title}");
                let detail = detail.unwrap_or_default();
                assert!(detail.contains("no elements"), "{detail}");
            }
            ContentArea::Rows => panic!("an empty document must not be drawn as an empty list"),
        }
    }

    #[test]
    fn a_document_with_no_rows_reports_why() {
        match content_area(&ready(0, &["the parse stopped: Unterminated"]), 0) {
            ContentArea::Message { detail, .. } => assert_eq!(
                detail.as_deref(),
                Some("the parse stopped: Unterminated"),
                "the reason the document is empty is shown, not implied"
            ),
            ContentArea::Rows => panic!("an empty document must not be drawn as an empty list"),
        }
    }

    #[test]
    fn a_filter_that_matches_nothing_says_so() {
        match content_area(&ready(4, &[]), 0) {
            ContentArea::Message { title, .. } => {
                assert!(title.contains("No row matches"), "{title}");
            }
            ContentArea::Rows => panic!("no visible row must not be a blank list"),
        }
    }

    #[test]
    fn a_failed_decode_shows_the_reason() {
        match content_area(&State::Failed("not a PSIN or RBF0 document".to_string()), 0) {
            ContentArea::Message { detail, .. } => {
                assert_eq!(detail.as_deref(), Some("not a PSIN or RBF0 document"));
            }
            ContentArea::Rows => panic!("a failed decode is not a list"),
        }
    }

    #[test]
    fn the_loading_state_says_it_is_reading() {
        match content_area(&State::Loading, 0) {
            ContentArea::Message { title, detail } => {
                assert!(title.contains("Reading"), "{title}");
                assert!(detail.is_none());
            }
            ContentArea::Rows => panic!("nothing is decoded yet"),
        }
    }

    #[test]
    fn a_page_is_one_viewport_of_rows_less_one() {
        // 760 - 40 toolbar - 26 status = 694 px of list, which is 31 rows.
        assert_eq!(super::page_rows_for(760.), 30);
        // A window too short for a viewport still pages by a row.
        assert_eq!(super::page_rows_for(100.), 1);
    }

    #[test]
    fn a_selection_beyond_the_shown_rows_moves_inside_them() {
        let mut selected = 7;
        super::clamp_selected(&mut selected, 3);
        assert_eq!(selected, 2, "the last shown row stays selectable");
        super::clamp_selected(&mut selected, 0);
        assert_eq!(
            selected, 0,
            "an empty list leaves no selection past its end"
        );
    }
}
