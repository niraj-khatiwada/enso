// Release builds on Windows open as a window, without a console behind it;
// debug builds keep the console for their log messages.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app_icon;
mod brand;
mod export;
mod files;
mod file_icons;
mod find;
mod focus;
mod http;
mod logging;
mod lock;
mod links;
mod wiki;
mod markdown;
mod media;
mod outline;
mod palette;
mod search;
mod session;
mod settings;
mod spellcheck;
mod stats;
mod typography;
mod ui;
mod update;
mod workspaces;

use crate::markdown::{callout, diagram, live, math, reader, rich};
use gpui_markdown::{edit as markdown_edit, top_level_blocks};
use gpui_kit::assets::IconName;
use gpui_kit::base::{ResizeHandleContext, ResizeHandleState, Transition, transition};
extern crate gpui_kit as gpui;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, Sizable, TitleBar,
    button::{Button, ButtonVariants},
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    popover::Popover,
    resizable::{
        HandleEdge, h_resizable, resizable_panel, resize_handle, resize_handle_appearance,
    },
    text::{RenderedText, TextView, TextViewState},
    v_flex,
};
use gpui_kit::{prelude::FluentBuilder, *};
use ui::SurfaceExt as _;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

actions!(
    enso,
    [
        OpenFile,
        OpenSettings,
        OpenFolder,
        NewFile,
        CloseFile,
        ReopenClosedTab,
        Save,
        ToggleView,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ToggleSplit,
        SwapSplitSides,
        ToggleSidebar,
        NextTab,
        PreviousTab,
        NewFolder,
        RenameSelected,
        DeleteSelected,
        Quit,
        OpenCommandPalette,
        SearchEverything,
        PasteFiles,
        FindInPage,
        ToggleFocusMode,
        ConfirmWikiLink,
        NextWikiLink,
        PreviousWikiLink,
        DismissWikiLinks,
        CopySelected,
        CutSelected,
        ExportNote,
        DismissExport,
        DismissLightbox,
        ToggleLock,
        TogglePin,
        CopyRichText,
        DismissCommandPalette,
        DismissRichControls,
        OpenInsertMenu,
        OpenSelectionInsertMenu
    ]
);

// Markdown formatting in the document editor; see `bind_markdown_keys`.
actions!(
    markdown,
    [
        Bold,
        Italic,
        Strikethrough,
        InlineCode,
        InsertLink,
        Heading1,
        Heading2,
        Heading3,
        Heading4,
        Heading5,
        Heading6,
        BodyText,
        BulletList,
        NumberedList,
        TaskList,
        ToggleTaskDone,
        Quote,
        CodeBlock,
        ContinueList,
        IndentListItem,
        OutdentListItem
    ]
);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Read,
    Edit,
    Split,
}

struct Document {
    path: Option<PathBuf>,
    editor: Entity<EditorState>,
    preview: Entity<TextViewState>,
    /// Whether `preview` holds this document's rendered Markdown. Only the few
    /// most recently viewed documents keep it; see `Enso::warm_documents`.
    preview_loaded: bool,
    outline: Vec<outline::Heading>,
    /// When this document was last the active one (`Enso::view_clock`).
    last_viewed: u64,
    saved: Arc<String>,
    dirty: bool,
    editor_loaded: bool,
    large_reader: Option<Entity<reader::LargeReader>>,
    /// Live Preview's editable page, for ordinary Markdown notes.
    live: Option<Entity<live::LiveView>>,
    stats: String,
    _stats_task: Option<Task<()>>,
    spellcheck: Option<Entity<spellcheck::Spellcheck>>,
    last_reader_cursor: Option<usize>,
    last_preview_text: Option<RenderedText>,
    _preview_task: Option<Task<()>>,
    _autosave_timer: Option<Task<()>>,
    revision: u64,
    saving: bool,
    close_after_save: bool,
    markdown: bool,
    /// The file's modified time and size when enso last matched it with
    /// `saved`; `None` until the first check. See `Enso::check_disk`.
    disk_stamp: Option<(std::time::SystemTime, u64)>,
    /// A "changed on disk" question is open for this document.
    disk_prompt: bool,
    /// Locked: readable, not changeable (see `lock`).
    locked: bool,
    /// Pinned tabs stay first and must be unpinned before closing by hand.
    pinned: bool,
    /// The file was gone at the last check (already reported).
    missing: bool,
    _subscriptions: Vec<Subscription>,
}
impl Document {
    /// Large notes retain their source without filling the editor. Reader
    /// controls must use that source until an editing action loads it.
    fn source_slice(&self, range: std::ops::Range<usize>, cx: &App) -> Option<String> {
        if !self.editor_loaded {
            return self.saved.get(range).map(str::to_owned);
        }
        let text = self.editor.read(cx).text();
        // Ropey's try_slice can still panic when an endpoint exceeds len.
        if range.start > range.end || range.end > text.len() { return None; }
        text.try_slice(range).ok().map(|slice| slice.to_string())
    }

    fn dirty(&self, _: &App) -> bool {
        self.dirty
    }
    fn title(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled.md".into())
    }
}

#[derive(Clone)]
struct SidebarResize;

/// An image pasted into a note: raw data (a screenshot) or a file copied in a
/// file manager.
enum PastedImage {
    Data(gpui_kit::Image),
    File(PathBuf),
}

/// An entry being named in the sidebar before it exists on disk.
struct NewEntry {
    dir: PathBuf,
    folder: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseTarget {
    Window,
    App,
}

/// Every open workspace window, so a workspace is only ever open in one.
#[derive(Default)]
struct OpenWindows {
    views: Vec<(AnyWindowHandle, WeakEntity<Enso>)>,
    opening: usize,
    queued_urls: Vec<String>,
}
impl Global for OpenWindows {}

fn open_views(cx: &App) -> Vec<(AnyWindowHandle, Entity<Enso>)> {
    cx.try_global::<OpenWindows>()
        .map(|w| {
            w.views.iter()
                .filter_map(|(handle, view)| Some((*handle, view.upgrade()?)))
                .collect()
        })
        .unwrap_or_default()
}

/// The window already showing the workspace at `path`, if any. `except` is
/// the view asking: it is mid-update, so reading it would panic.
fn window_for(path: &PathBuf, except: EntityId, cx: &App) -> Option<AnyWindowHandle> {
    open_views(cx)
        .into_iter()
        .filter(|(_, view)| view.entity_id() != except)
        .find(|(_, view)| view.read(cx).root.as_ref() == Some(path))
        .map(|(handle, _)| handle)
}

fn activate(handle: AnyWindowHandle, cx: &mut App) {
    let _ = handle.update(cx, |_, window, _| window.activate_window());
}

/// Quit once no window has unsaved or in-flight edits left.
fn quit_when_saved(cx: &mut App) {
    let pending = open_views(cx).into_iter().any(|(_, view)| {
        let view = view.read(cx);
        view.documents.iter().any(|d| d.dirty || d.saving)
    });
    if !pending {
        cx.quit();
    }
}

fn quit_all(cx: &mut App) {
    let views = open_views(cx);
    if views.is_empty() {
        cx.quit();
        return;
    }
    for (handle, view) in views {
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.request_close(CloseTarget::App, window, cx))
        });
    }
}

/// One visible line of the file tree.
struct TreeRow {
    entry: files::Entry,
    depth: usize,
    /// The placeholder for a file or folder being named, not yet on disk.
    pending: bool,
}

const TREE_INDENT: f32 = 16.;
/// Widest a tab's file name gets before it ends in "…".
const TAB_TITLE_WIDTH: f32 = 200.;
/// Height of the macOS title bar strip that sits over the top of the window.
const TITLEBAR_HEIGHT: f32 = 38.;
/// Left inset GPUI Kit's title bar keeps: room for the macOS traffic lights,
/// a margin on Windows (its window controls are on the right).
const TRAFFIC_LIGHTS_WIDTH: f32 = if cfg!(target_os = "macos") { 80. } else { 12. };
/// macOS and Windows draw Enso's own title bar (tabs and view buttons in it,
/// the sidebar running up beside the window controls); Linux keeps the
/// window manager's.
const CUSTOM_TITLEBAR: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// The system backdrop behind the window: a blurred tint of the desktop on
/// macOS, Mica on Windows 11, nothing elsewhere. Only the sidebar lets it show.
fn window_backdrop() -> WindowBackgroundAppearance {
    if cfg!(target_os = "macos") {
        WindowBackgroundAppearance::Blurred
    } else if cfg!(target_os = "windows") {
        WindowBackgroundAppearance::MicaBackdrop
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

fn translucent() -> bool {
    window_backdrop() != WindowBackgroundAppearance::Opaque
}

/// The content column's background. Over a system backdrop it lets a little of
/// the tint through, so the sidebar and content read as one surface rather
/// than a hard light/dark split.
/// Whether the system backdrop actually shows: there is one, and it is as
/// light or dark as Enso's theme. macOS's follows the appearance Enso sets;
/// Windows' Mica follows the system theme, so a Light Enso on a dark Windows
/// (or the reverse) would show a dark backdrop under light content. Then
/// everything is painted solid instead.
fn backdrop_visible(window: &Window, cx: &App) -> bool {
    let backdrop_dark = matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    translucent() && backdrop_dark == cx.theme().mode.is_dark()
}

fn content_background(window: &Window, cx: &App) -> Hsla {
    let theme = cx.theme();
    if backdrop_visible(window, cx) {
        theme
            .background
            .opacity(if theme.mode.is_dark() { 0.72 } else { 0.78 })
    } else {
        theme.background
    }
}
const TREE_ROW_HEIGHT: f32 = 26.;
impl Render for SidebarResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The source offset under `point` in a reader: the block whose rows it's
/// on, then the line within that block at the same fraction of its height.
fn source_at_point(source: &str, list: &ListState, point: Point<Pixels>) -> Option<usize> {
    let blocks = top_level_blocks(source);
    // A reader that split the note differently can't be mapped this way.
    if blocks.len() != list.item_count() {
        return None;
    }
    let first = list.logical_scroll_top().item_ix;
    for ix in first..blocks.len() {
        let bounds = list.bounds_for_item(ix)?;
        if point.y > bounds.bottom() {
            continue;
        }
        let block = blocks[ix].clone();
        let fraction = ((point.y - bounds.top()) / bounds.size.height.max(px(1.))).clamp(0., 1.);
        let text = &source[block.clone()];
        let lines: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .filter(|&i| i < text.len())
            .collect();
        let line = ((fraction * lines.len() as f32) as usize).min(lines.len().saturating_sub(1));
        return Some(block.start + lines.get(line).copied().unwrap_or(0));
    }
    None
}

/// A tab being dragged along the tab strip. `from` is where it started; the
/// drag preview is the tab's name in a pill.
#[derive(Clone)]
struct DraggedTab {
    from: usize,
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .h(px(28.))
            .px_2p5()
            .flex()
            .items_center()
            .rounded_md()
            .text_sm()
            .bg(theme.secondary)
            .text_color(theme.foreground)
            .opacity(0.9)
            .max_w(px(TAB_TITLE_WIDTH))
            .truncate()
            .child(self.title.clone())
    }
}

/// A toast on screen, or leaving it.
struct ToastEntry {
    toast: ui::toast::Toast,
    /// Which showing this is: an autohide timer only ends its own.
    serial: u64,
    leaving: bool,
}

/// Background work under way (see `Enso::busy`). Toasts that report its
/// outcome use the same `id`, so they replace its spinner.
struct Busy {
    id: SharedString,
    done: Arc<std::sync::atomic::AtomicBool>,
}

/// A sidebar entry being dragged; the preview is its icon and name.
#[derive(Clone)]
struct DraggedEntry {
    path: PathBuf,
    directory: bool,
    /// Everything that moves: the selection when the row is part of it.
    paths: Vec<PathBuf>,
}

impl Render for DraggedEntry {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let name = files::tree_label(&self.path, self.directory);
        h_flex()
            .h(px(TREE_ROW_HEIGHT))
            .px_2()
            .gap_1p5()
            .items_center()
            .rounded_md()
            .text_sm()
            .bg(theme.secondary)
            .text_color(theme.foreground)
            .opacity(0.9)
            .child(
                Icon::new(if self.directory { IconName::Folder } else { IconName::File })
                    .size_4()
                    .text_color(theme.muted_foreground),
            )
            .child(div().max_w(px(TAB_TITLE_WIDTH)).truncate().child(name))
            .when(self.paths.len() > 1, |row| {
                row.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("+{}", self.paths.len() - 1)),
                )
            })
    }
}

/// `paths` without the ones inside another of them, in order.
fn outermost(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut kept: Vec<PathBuf> = Vec::new();
    for path in &paths {
        if !kept.contains(path) && !paths.iter().any(|other| other != path && path.starts_with(other)) {
            kept.push(path.clone());
        }
    }
    kept
}

/// A web address alone on the clipboard, pasted over a selection on one
/// line: the selection becomes `[selection](address)`. False when the paste
/// is anything else, to go ahead as usual.
fn link_pasted_url(editor: &Entity<EditorState>, item: &ClipboardItem, window: &mut Window, cx: &mut App) -> bool {
    let Some(url) = item.text().map(|t| t.trim().to_string()).filter(|t| is_web_address(t)) else {
        return false;
    };
    let state = editor.read(cx);
    let range = state.selected_range();
    if range.is_empty() || !state.is_editable() {
        return false;
    }
    let value = state.value();
    let Some(selected) = value.get(range) else { return false };
    if selected.contains('\n') || is_web_address(selected.trim()) {
        return false;
    }
    let label = selected.replace('[', "\\[").replace(']', "\\]");
    let link = format!("[{label}]({url})");
    editor.update(cx, |state, cx| state.replace(link, window, cx));
    true
}

fn is_web_address(text: &str) -> bool {
    (text.starts_with("https://") || text.starts_with("http://"))
        && text.len() > "https://".len()
        && !text.chars().any(char::is_whitespace)
}

/// Files copied or cut in the sidebar, with the text the clipboard got (all
/// it keeps on Linux and Windows, where paste recognises it as these files).
struct CopiedFiles {
    paths: Vec<PathBuf>,
    text: String,
    cut: bool,
}

struct ClosedTab {
    path: Option<PathBuf>,
    // Unsaved notes have no file to reload. Saved files stay lightweight.
    source: Option<String>,
    workspace: Option<PathBuf>,
}

struct Enso {
    focus: FocusHandle,
    documents: Vec<Document>,
    closed_tabs: Vec<ClosedTab>,
    /// The files last copied or cut in the sidebar.
    copied_files: Option<CopiedFiles>,
    /// Rows picked with Cmd/Ctrl- or Shift-click; two or more make the
    /// sidebar's selection (one is just `selected`).
    marked: Vec<PathBuf>,
    active: Option<usize>,
    root: Option<PathBuf>,
    file_icons: file_icons::Metadata,
    icon_picker: Option<(PathBuf, Entity<file_icons::Picker>)>,
    icon_error: Option<String>,
    folders: HashMap<PathBuf, Arc<[files::Entry]>>,
    tree_sort: files::TreeSort,
    /// Each listed folder's modified time when it was read: adding, removing
    /// or renaming an entry moves it, which is when the listing is redone.
    folder_stamps: HashMap<PathBuf, std::time::SystemTime>,
    expanded: HashSet<PathBuf>,
    mode: Mode,
    previous_mode: Mode,
    error: bool,
    tree_scroll: ScrollHandle,
    naming: Option<NewEntry>,
    filename: Entity<InputState>,
    /// The tree row last clicked, file or folder; new entries go beside it.
    selected: Option<PathBuf>,
    palette: Option<palette::Palette>,
    controls: Option<rich::Controls>,
    closing_controls: Option<rich::Controls>,
    media_resize: Option<rich::MediaResize>,
    outline_hover: Option<(EntityId, f32)>,
    outline_bounds: Arc<std::sync::Mutex<Bounds<Pixels>>>,
    closing_palette: Option<palette::Palette>,
    switcher_open: bool,
    switcher_hovered: bool,
    window_handle: AnyWindowHandle,
    renaming: Option<PathBuf>,
    rename_input: Entity<InputState>,
    closing: Option<CloseTarget>,
    sidebar_open: bool,
    sidebar_width: Pixels,
    /// The active tab changed (opened, reopened, switched to or closed): the
    /// keyboard follows it on the next frame. Left on a tab that's no longer
    /// shown, keys would reach nothing, not even app shortcuts like Reopen.
    refocus: bool,
    hovered_tab: Option<EntityId>,
    /// The tab strip's scroll position, and the tab last scrolled into view.
    tab_scroll: ScrollHandle,
    scrolled_to_tab: Option<EntityId>,
    /// Counts document switches, to tell which documents were viewed last.
    view_clock: u64,
    warmed_doc: Option<EntityId>,
    /// The active file the sidebar last followed: switching to another one
    /// (a tab, the palette, a link) selects and reveals its row.
    followed_path: Option<PathBuf>,
    /// The workspace session last saved from this window, and whether the
    /// saved one is still being reopened (and must not be overwritten yet).
    saved_session: Option<(PathBuf, session::Session)>,
    restoring_session: bool,
    _disk_watch: Task<()>,
    /// Note texts kept between "Search everything" queries.
    search_cache: Arc<search::Cache>,
    link_index: Arc<std::sync::Mutex<links::Index>>,
    link_snapshot: links::Snapshot,
    link_moves: Vec<links::Move>,
    link_task: Option<Task<()>>,
    repairing_links: bool,
    wiki_completion: Option<wiki::Completion>,
    /// A cursor position to show once its document is laid out: the
    /// document, the byte offset, and frames left to wait.
    pending_jump: Option<(EntityId, usize, u8)>,
    /// The match a search result opened at, highlighted once it's shown.
    pending_flash: Option<(EntityId, Vec<std::ops::Range<usize>>)>,
    flash_task: Option<Task<()>>,
    /// Split: the Markdown of what was clicked on the page, filled in the
    /// editor for a moment, and the wait before it goes.
    editor_flash: Option<(gpui_kit::component::input::RangeDecorationCollection, Task<()>)>,

    page_find: Option<find::PageFind>,
    /// Focus Mode: only the page, centred.
    focus_mode: bool,
    focus_track: Option<focus::FocusTrack>,
    /// Split was on when Focus Mode began; it comes back when it ends.
    split_before_focus: bool,
    /// The cursor last moved by a click: Focus Mode leaves the view where it
    /// is then, and only centres on moves from the keyboard.
    clicked: bool,
    /// While a tab is dragged: where it came from and the tab it's over.
    dragging_tab: Option<usize>,
    tab_drop: Option<usize>,
    /// While a file, folder or Finder item is dragged over the sidebar: the
    /// folder it would land in.
    tree_drop: Option<PathBuf>,
    /// Where the pointer was when a row last claimed the drop, so the list
    /// behind the rows doesn't take it back for the workspace root.
    tree_drop_point: Option<Point<Pixels>>,
    /// The Export dialog while open (and while it fades out), and the
    /// format and image choice it last ran with.
    export_dialog: Option<export::ExportDialog>,
    closing_export: Option<export::ExportDialog>,
    export_choice: export::ExportChoice,
    toasts: Vec<ToastEntry>,
    /// A picture shown full size (and the one fading out), with the focus
    /// that takes Escape.
    lightbox: Option<(media::Lightbox, FocusHandle)>,
    closing_lightbox: Option<(media::Lightbox, FocusHandle)>,
    toast_serial: u64,
    _subscriptions: Vec<Subscription>,
}

impl Enso {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_window_title("enso");
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let filename = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&filename, window, |this, _, event, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.create_entry(window, cx),
                // Clicking away abandons the new entry rather than creating
                // one by accident.
                InputEvent::Blur => this.cancel_naming(window, cx),
                _ => {}
            }
        });
        let rename_input = cx.new(|cx| InputState::new(window, cx));
        let rename_subscription =
            cx.subscribe_in(&rename_input, window, |this, _, event, window, cx| {
                // Enter commits, and so does clicking away, as in Finder.
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.commit_rename(window, cx);
                }
            });
        let weak = cx.entity().downgrade();
        let window_handle = window.window_handle();
        cx.default_global::<OpenWindows>()
            .views
            .push((window_handle, weak.clone()));
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| {
                if this.documents.iter().any(|d| d.dirty(cx)) {
                    this.request_close(CloseTarget::Window, window, cx);
                    false
                } else {
                    true
                }
            })
            .unwrap_or(true)
        });
        let history = cx.observe_global::<workspaces::Workspaces>(|_, cx| cx.notify());
        let preferences =
            cx.observe_global_in::<settings::Preferences>(window, |this, window, cx| {
                let on = settings::line_numbers(cx);
                for doc in &this.documents {
                    doc.editor
                        .update(cx, |editor, cx| editor.set_line_number(on, window, cx));
                    doc.preview.update(cx, |preview, cx| preview.invalidate_inline_layout(cx));
                    if let Some(reader) = &doc.large_reader {
                        reader.update(cx, |reader, cx| reader.refresh_layout(cx));
                    }
                }
                if !settings::document_outline(cx) { this.outline_hover = None; }
                // The split view's side order is a preference too.
                cx.notify();
            });
        Self {
            focus,
            documents: Vec::new(),
            closed_tabs: Vec::new(),
            copied_files: None,
            marked: Vec::new(),
            active: None,
            root: None,
            file_icons: Default::default(),
            icon_picker: None,
            icon_error: None,
            folders: HashMap::new(),
            tree_sort: files::TreeSort::default(),
            folder_stamps: HashMap::new(),
            expanded: HashSet::new(),
            mode: Mode::Read,
            previous_mode: Mode::Read,
            error: false,
            tree_scroll: ScrollHandle::new(),
            naming: None,
            filename,
            selected: None,
            palette: None,
            controls: None,
            closing_controls: None,
            media_resize: None,
            outline_hover: None,
            outline_bounds: Arc::new(std::sync::Mutex::new(Bounds::default())),
            closing_palette: None,
            switcher_open: false,
            switcher_hovered: false,
            window_handle,
            renaming: None,
            rename_input,
            closing: None,
            sidebar_open: settings::sidebar_open(cx),
            sidebar_width: px(248.),
            refocus: false,
            hovered_tab: None,
            tab_scroll: ScrollHandle::new(),
            scrolled_to_tab: None,
            view_clock: 0,
            warmed_doc: None,
            followed_path: None,
            saved_session: None,
            restoring_session: false,
            _disk_watch: Self::watch_disk(window, cx),
            search_cache: Default::default(),
            link_index: Default::default(),
            link_snapshot: Default::default(),
            link_moves: Vec::new(),
            link_task: None,
            repairing_links: false,
            wiki_completion: None,
            pending_jump: None,
            pending_flash: None,
            flash_task: None,
            editor_flash: None,

            page_find: None,
            focus_mode: false,
            focus_track: None,
            split_before_focus: false,
            clicked: false,
            dragging_tab: None,
            tab_drop: None,
            tree_drop: None,
            tree_drop_point: None,
            export_dialog: None,
            closing_export: None,
            export_choice: Default::default(),
            toasts: Vec::new(),
            lightbox: None,
            closing_lightbox: None,
            toast_serial: 0,
            _subscriptions: vec![
                subscription,
                rename_subscription,
                history,
                preferences,
                settings::watch_system(window),
            ],
        }
    }

    /// Live Preview shows one view, the editable page: no Edit or Split.
    /// Cmd/Ctrl + = and −: the reading text a point larger or smaller (as
    /// the ⋯ menu's slider sets it, and kept); Cmd/Ctrl + 0: back to 16.
    fn zoom(&mut self, step: Option<i8>, cx: &mut Context<Self>) {
        let style = typography::current(cx);
        let size = match step {
            Some(step) => style.size.saturating_add_signed(step),
            None => typography::ReadingStyle::default().size,
        };
        if let Err(error) = typography::set(typography::ReadingStyle { size, ..style }, true, cx) {
            self.message(error.to_string(), true, cx);
        }
        cx.notify();
    }

    /// Whether the active note's page is the live one (View and Split of a
    /// Markdown note that isn't too large for it).
    pub(crate) fn live_view(&self, _: &App) -> bool {
        self.mode != Mode::Edit && self.active.is_some_and(|i| self.documents[i].live.is_some())
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        // Focus Mode is one page: Read or Edit, never Split.
        if self.focus_mode && mode == Mode::Split {
            return;
        }
        if !self.documents[index].markdown {
            return;
        }
        if mode != Mode::Read && !self.documents[index].editor_loaded {
            let started = std::time::Instant::now();
            let source = self.documents[index].saved.clone();
            log::info!(target: "enso::document", "editor.load.begin path={:?} bytes={}", self.documents[index].path, source.len());
            self.documents[index].editor.update(cx, |editor, cx| {
                editor.set_value(source.as_str(), window, cx)
            });
            self.documents[index].editor_loaded = true;
            log::info!(target: "enso::document", "editor.load.complete path={:?} elapsed_ms={}", self.documents[index].path, started.elapsed().as_millis());
        }
        if mode == Mode::Split && self.mode != Mode::Split {
            self.previous_mode = self.mode;
        }
        if self.mode != mode {
            // A hidden page no longer renders, so its focus-loss handler
            // cannot finish the live typing group after a mode switch.
            if let Some(live) = &self.documents[index].live {
                let from_view = self.mode == Mode::Read || live.read(cx).focus.is_focused(window);
                live.update(cx, |live, cx| live.switch_mode(from_view, cx));
            }
            log::info!(target: "enso::document", "view.change path={:?} from={:?} to={mode:?}", self.documents[index].path, self.mode);
        }
        self.mode = mode;
        // Hidden reader entities can retain a frame measured in a different
        // pane. Invalidate layout when bringing them back without reparsing
        // the complete document or resetting their own scroll position.
        if mode != Mode::Edit {
            if let Some(reader) = &self.documents[index].large_reader {
                reader.update(cx, |reader, cx| reader.refresh_layout(cx));
            } else {
                self.documents[index]
                    .preview
                    .update(cx, |preview, cx| preview.invalidate_inline_layout(cx));
            }
            self.reveal_editor_cursor(index, cx);
        }
        // View: the page takes the keys (the live page, to type in).
        let focus = if mode == Mode::Read {
            match &self.documents[index].live {
                Some(live) => live.read(cx).focus.clone(),
                None => self.focus.clone(),
            }
        } else {
            self.documents[index].editor.focus_handle(cx)
        };
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    /// Keep the rendered preview only for the documents viewed most recently:
    /// parse the active one's if it has none, and drop the rest's. Background
    /// tabs then cost a file's text, not a parsed and laid-out document.
    fn warm_documents(&mut self, cx: &mut Context<Self>) {
        const KEEP: usize = 3;
        let Some(active) = self.active else {
            return;
        };
        self.view_clock += 1;
        self.documents[active].last_viewed = self.view_clock;
        let doc = &mut self.documents[active];
        if doc.markdown && doc.live.is_none() && doc.large_reader.is_none() && !doc.preview_loaded {
            let text = doc.editor.read(cx).value();
            // Large files read through `large_reader`; their editor may not be
            // filled yet, and the preview stays empty either way.
            if text.len() < reader::LARGE_DOCUMENT_BYTES {
                doc.preview.update(cx, |preview, cx| preview.set_text(&wiki::preview_source(&text, self.root.is_some()), cx));
                doc.preview_loaded = true;
            }
        }
        let mut recent: Vec<_> = (0..self.documents.len()).collect();
        recent.sort_by_key(|&i| std::cmp::Reverse(self.documents[i].last_viewed));
        for &i in recent.iter().skip(KEEP) {
            let doc = &mut self.documents[i];
            if doc.preview_loaded {
                doc.preview.update(cx, |preview, cx| preview.set_text("", cx));
                doc.preview_loaded = false;
            }
        }
    }

    /// Whether the note behind `editor_id` is locked.
    pub(crate) fn is_locked(&self, editor_id: EntityId) -> bool {
        self.documents.iter().any(|d| d.editor.entity_id() == editor_id && d.locked)
    }

    /// Lock or unlock a note: its editor turns read-only, and every way of
    /// changing it from enso checks `is_editable` (or `is_locked`) first.
    fn set_locked(&mut self, index: usize, locked: bool, cx: &mut Context<Self>) {
        let doc = &mut self.documents[index];
        doc.locked = locked;
        doc.editor.update(cx, |editor, cx| editor.set_readonly(locked, cx));
        if let Some(path) = doc.path.clone() {
            lock::set_locked(&path, locked, cx);
        }
        cx.notify();
    }

    /// Move to the next tab (`step` 1) or the previous one (-1), wrapping
    /// around at either end, as clicking it would.
    pub(crate) fn cycle_tab(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.documents.len() as isize;
        if count < 2 {
            return;
        }
        let current = self.active.unwrap_or(0) as isize;
        self.active = Some((current + step).rem_euclid(count) as usize);
        self.selected = None;
        self.refocus = true;
        cx.notify();
    }

    /// Collapse or expand the sidebar, and remember it for every window and
    /// session.
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        if let Err(error) = settings::set_sidebar_open(self.sidebar_open, cx) {
            eprintln!("enso: couldn't remember the sidebar: {error}");
        }
        cx.notify();
    }

    /// Lock Page / Unlock Page, for the active note.
    pub(crate) fn toggle_lock(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        let locked = !self.documents[index].locked;
        self.set_locked(index, locked, cx);
        let title = self.documents[index].title();
        let toast = if locked {
            ui::toast::done("page-lock", "Page locked", title)
        } else {
            ui::toast::done("page-lock", "Page unlocked", title)
        };
        self.toast(toast, cx);
    }

    /// Split: the page beside the editor was clicked at `offset` (in the
    /// note); the editor's caret goes there, so it scrolls there too.
    /// `focus`: the editor takes the keys (a block's Edit button).
    pub(crate) fn live_clicked(
        &mut self,
        editor_id: EntityId,
        offset: usize,
        block: Option<std::ops::Range<usize>>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != Mode::Split {
            return;
        }
        let Some(doc) = self.documents.iter_mut().find(|d| d.editor.entity_id() == editor_id) else { return };
        // The editor's caret moving would bring the page there again; it's
        // already there.
        doc.last_reader_cursor = Some(offset);
        let editor = doc.editor.clone();
        editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let mut at = offset.min(text.len());
            while at > 0 && !text.is_char_boundary(at) {
                at -= 1;
            }
            // In one move with the caret: a line that would land near the
            // editor's top or bottom edge (or off it) is brought a third of
            // the way down instead; one well in view stays where it is.
            editor.set_selected_range(at..at, cx);
            if let Some(line_height) = editor.line_height() {
                let line = text.slice(0..at).to_string().matches('\n').count();
                let row = editor.display_map().buffer_line_to_display_row(line);
                let view = editor.input_bounds().size.height;
                let offset = editor.scroll_offset();
                let y = line_height * row as f32 + offset.y;
                if view > px(0.) && (y < view * 0.2 || y > view * 0.8) {
                    let wanted = -(line_height * row as f32 - view / 3.);
                    editor.set_scroll_offset(point(offset.x, wanted.min(px(0.))), cx);
                }
            }
        });
        if focus {
            let handle = editor.focus_handle(cx);
            window.focus(&handle, cx);
        }

        // Briefly indicate the matching block without mimicking a selection.
        if let Some((old, _)) = self.editor_flash.take() {
            old.dispose(cx);
        }
        if let Some(block) = block.filter(|b| !b.is_empty()) {
            use gpui_kit::component::input::{RangeDecoration, RangeDecorationStyle};
            let color = cx.theme().selection.opacity(0.45);
            let fill = RangeDecoration::new(block).with_style(RangeDecorationStyle::Fill).with_color(color);
            let flash = editor.update(cx, |editor, cx| editor.create_range_decorations_collection(vec![fill], cx));
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(450)).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some((flash, _)) = this.editor_flash.take() {
                        flash.dispose(cx);
                    }
                });
            });
            self.editor_flash = Some((flash, task));
        }
        cx.notify();
    }

    /// The reader was clicked at `position`: put the editor's caret on the
    /// source behind it, so Split's editor scrolls there (and Edit opens
    /// there). A drag follows its selection's start, exactly; a plain click
    /// finds the block under the pointer and the line within it.
    fn reader_clicked(&mut self, editor_id: EntityId, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(index) = self.documents.iter().position(|d| d.editor.entity_id() == editor_id) else {
            return;
        };
        let doc = &self.documents[index];
        if !doc.markdown || !doc.editor_loaded || !doc.preview_loaded {
            return;
        }
        let preview = doc.preview.read(cx);
        let offset = preview.selected_source_range().map(|r| r.start).or_else(|| {
            let rendered = preview.rendered_text();
            source_at_point(rendered.source(), preview.list_state(), position)
        });
        let Some(offset) = offset else {
            return;
        };
        let doc = &mut self.documents[index];
        // The editor's caret moving would reveal it in the reader again;
        // the reader is already there.
        doc.last_reader_cursor = Some(offset);
        doc.editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let mut at = offset.min(text.len());
            while at > 0 && !text.is_char_boundary(at) {
                at -= 1;
            }
            editor.set_selected_range(at..at, cx);
        });
        cx.notify();
    }

    fn reveal_editor_cursor(&mut self, index: usize, cx: &mut Context<Self>) {
        let doc = &mut self.documents[index];
        if !doc.markdown || !doc.editor_loaded {
            return;
        }
        let cursor = doc.editor.read(cx).cursor();
        doc.last_reader_cursor = Some(cursor);
        // The live page: the same place brought into view.
        if let Some(live) = doc.live.clone() {
            live.update(cx, |live, cx| live.reveal_source(cursor, cx));
            return;
        }
        if let Some(reader) = &doc.large_reader {
            reader.update(cx, |reader, cx| reader.reveal_source(cursor, cx));
        } else {
            let rendered = doc.preview.read(cx).rendered_text();
            doc.last_preview_text = Some(rendered.clone());
            let source = rendered.source();
            let mut cursor = cursor.min(source.len());
            while !source.is_char_boundary(cursor) {
                cursor -= 1;
            }
            let start = source[..cursor].rfind('\n').map_or(0, |offset| offset + 1);
            // If the caret is on an empty/markup-only line, try the next
            // rendered line so the preview still follows the surrounding text.
            let mut offset = start;
            let mut target = None;
            for line in source[start..].split_inclusive('\n') {
                let end = offset + line.len();
                if let Some(range) = rendered.range_for_source(offset..end) {
                    target = Some(range);
                    break;
                }
                offset = end;
            }
            // A trailing blank line has no rendered span; show the nearest
            // preceding passage rather than leaving the preview elsewhere.
            let mut end = start.saturating_sub(1);
            while target.is_none() && end > 0 {
                let begin = source[..end].rfind('\n').map_or(0, |offset| offset + 1);
                target = rendered.range_for_source(begin..end);
                end = begin.saturating_sub(1);
            }
            if let Some(range) = target {
                doc.preview.update(cx, |preview, cx| {
                    let _ = preview.reveal_range(range, cx);
                });
            }
        }
    }

    fn schedule_word_count(&mut self, index: usize, immediate: bool, cx: &mut Context<Self>) {
        let editor_id = self.documents[index].editor.entity_id();
        self.documents[index]._stats_task = Some(cx.spawn(async move |this, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
            }
            let Ok(Some((revision, rope, saved))) = this.read_with(cx, |this, cx| {
                this.documents
                    .iter()
                    .find(|doc| doc.editor.entity_id() == editor_id)
                    .map(|doc| {
                        (
                            doc.revision,
                            doc.editor_loaded
                                .then(|| doc.editor.read(cx).text().clone()),
                            doc.saved.clone(),
                        )
                    })
            }) else {
                return;
            };
            let (count, headings) = cx
                .background_executor()
                .spawn(async move {
                    let source = rope.map(|r| r.to_string()).unwrap_or_else(||saved.as_ref().clone());
                    (stats::word_count(source.chars()), outline::headings(&source))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(doc) = this
                    .documents
                    .iter_mut()
                    .find(|doc| doc.editor.entity_id() == editor_id && doc.revision == revision)
                {
                    doc.stats = stats::label(count);
                    doc.outline = headings;
                    cx.notify();
                }
            });
        }));
    }

    /// Report an error (as a toast), or note that things are fine again.
    /// `error` stays set until the next fine message: quitting relies on it
    /// to know whether auto-save failed. Messages that aren't errors show
    /// nothing; confirmations use `toast` directly.
    fn message(&mut self, message: impl Into<String>, error: bool, cx: &mut Context<Self>) {
        let message = message.into();
        if error && !message.is_empty() { log::error!(target: "enso::ui", "error message={message:?}"); }
        self.error = error;
        if error && !message.is_empty() {
            self.toast(ui::toast::error(message), cx);
        }
        cx.notify();
    }

    /// Show a toast; one with the same id is replaced in place.
    fn toast(&mut self, toast: ui::toast::Toast, cx: &mut Context<Self>) {
        self.toast_serial += 1;
        let serial = self.toast_serial;
        let id = toast.id.clone();
        let autohide = toast.autohide;
        match self.toasts.iter_mut().find(|t| t.toast.id == id) {
            Some(entry) => {
                entry.toast = toast;
                entry.serial = serial;
                entry.leaving = false;
            }
            None => {
                self.toasts.push(ToastEntry { toast, serial, leaving: false });
                // At most four at once: the oldest gives way.
                let showing = self.toasts.iter().filter(|t| !t.leaving).count();
                if showing > 4 {
                    if let Some(oldest) = self.toasts.iter_mut().find(|t| !t.leaving) {
                        oldest.leaving = true;
                    }
                }
            }
        }
        if autohide {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(4)).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(entry) = this.toasts.iter_mut().find(|t| t.serial == serial) {
                        entry.leaving = true;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn dismiss_toast(&mut self, id: &SharedString, cx: &mut Context<Self>) {
        if let Some(entry) = self.toasts.iter_mut().find(|t| t.toast.id == *id) {
            entry.leaving = true;
            cx.notify();
        }
    }

    /// The toasts, stacked at the bottom middle of the window, newest last.
    fn toast_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.toasts.is_empty() {
            return None;
        }
        let easing = cx.theme().motion_tokens().easing_move.clone();
        let mut shown = Vec::new();
        let mut gone = Vec::new();
        for entry in &self.toasts {
            let presence = transition(
                ElementId::from((ElementId::from(entry.toast.id.clone()), "toast")),
                if entry.leaving { 0.0_f32 } else { 1.0 },
                Transition::new(std::time::Duration::from_millis(220)).easing(easing.clone()),
                window,
                cx,
            )
            .clamp(0., 1.);
            if entry.leaving && presence <= 0.001 {
                gone.push(entry.serial);
                continue;
            }
            let weak = cx.entity().downgrade();
            let id = entry.toast.id.clone();
            shown.push(ui::toast::render(
                &entry.toast,
                presence,
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| this.dismiss_toast(&id, cx));
                },
                cx,
            ));
        }
        if !gone.is_empty() {
            self.toasts.retain(|t| !gone.contains(&t.serial));
        }
        Some(
            v_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(36.))
                .px_4()
                .gap_2()
                .items_center()
                .children(shown)
                .into_any_element(),
        )
    }

    /// Work has started in the background: if it's still going after a
    /// moment, a spinner toast says so (quick work shows nothing). Pass the
    /// result to `finish`.
    fn busy(&mut self, id: impl Into<SharedString>, text: impl Into<SharedString>, cx: &mut Context<Self>) -> Busy {
        let busy = Busy { id: id.into(), done: Default::default() };
        let (id, done, text) = (busy.id.clone(), busy.done.clone(), text.into());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
            if !done.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = this.update(cx, |this, cx| this.toast(ui::toast::working(id, text), cx));
            }
        })
        .detach();
        busy
    }

    /// The work behind `busy` is over: its spinner (if it came up) gives way
    /// to `then`, or just goes.
    fn finish(&mut self, busy: Busy, then: Option<ui::toast::Toast>, cx: &mut Context<Self>) {
        busy.done.store(true, std::sync::atomic::Ordering::SeqCst);
        match then {
            Some(toast) => self.toast(toast, cx),
            None => self.dismiss_toast(&busy.id, cx),
        }
    }

    fn add_document(
        &mut self,
        path: Option<PathBuf>,
        source: String,
        sections: Option<Vec<reader::Section>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self
            .documents
            .iter()
            .position(|d| path.is_some() && d.path == path)
        {
            self.active = Some(index);
            self.refocus = true;
            cx.notify();
            return;
        }
        let markdown = path.as_ref().is_none_or(|p| files::is_markdown(p));
        let large = source.len() >= reader::LARGE_DOCUMENT_BYTES;
        log::info!(target: "enso::document", "document.open path={path:?} bytes={} renderer={}", source.len(),
            if !markdown { "text" } else if sections.is_some() { "large" } else if classic_reader() { "classic" } else { "live" });
        let stats = if source.is_empty() {
            stats::label(0)
        } else {
            "Counting words…".into()
        };
        let source = Arc::new(source);
        let large_reader = sections.map(|sections| {
            cx.new(|_| {
                reader::LargeReader::new(
                    source.clone(),
                    sections,
                    path.as_ref().and_then(|p| p.parent()).map(PathBuf::from),
                )
            })
        });
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(if markdown && !large {
                    "markdown"
                } else {
                    "plaintext"
                })
                // No fold column: it widens the line-number gutter for a
                // feature prose rarely needs.
                .folding(false)
                .auto_close(!large)
                .line_number(settings::line_numbers(cx))
                .default_value(if large && markdown {
                    String::new()
                } else {
                    source.as_ref().clone()
                })
        });
        let wrap = source.len() < reader::NO_WRAP_BYTES;
        editor.update(cx, |editor, cx| editor.set_soft_wrap(wrap, window, cx));
        // Parsed when the document is first shown, not on open: opening many
        // files at once only reads them (see `warm_documents`).
        let preview = cx.new(|cx| TextViewState::markdown("", cx));
        let preview_ref = preview.clone();
        let subscription = cx.subscribe(
            &editor,
            move |this: &mut Self,
                  editor: Entity<EditorState>,
                  event: &InputEvent,
                  cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Change) {
                    if let Some(doc) = this
                        .documents
                        .iter_mut()
                        .find(|d| d.editor.entity_id() == editor.entity_id())
                    {
                        doc.dirty = true;
                        doc.revision += 1;
                        if markdown
                            && (large
                                || doc.large_reader.is_some()
                                || editor.read(cx).text().len() >= reader::LARGE_DOCUMENT_BYTES)
                        {
                            let editor = editor.clone();
                            let editor_id = editor.entity_id();
                            doc._preview_task = Some(cx.spawn(async move |this, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(200))
                                    .await;
                                let value =
                                    editor.read_with(cx, |state, _| state.value().to_string());
                                let source = Arc::new(value);
                                let worker_source = source.clone();
                                let sections = cx
                                    .background_executor()
                                    .spawn(
                                        async move { reader::LargeReader::index(&worker_source) },
                                    )
                                    .await;
                                let _ = this.update(cx, |this, cx| {
                                    if let Some(doc) = this
                                        .documents
                                        .iter_mut()
                                        .find(|d| d.editor.entity_id() == editor_id)
                                    {
                                        if let Some(reader) = &doc.large_reader {
                                            reader.update(cx, |reader, cx| {
                                                reader.replace(source, sections, cx)
                                            });
                                        } else {
                                            let base = doc
                                                .path
                                                .as_ref()
                                                .and_then(|p| p.parent())
                                                .map(PathBuf::from);
                                            doc.large_reader = Some(cx.new(|_| {
                                                reader::LargeReader::new(source, sections, base)
                                            }));
                                        }
                                    }
                                });
                            }));
                        }
                        if markdown
                            && !large
                            && doc.preview_loaded
                            && doc.large_reader.is_none()
                            && editor.read(cx).text().len() < reader::LARGE_DOCUMENT_BYTES
                        {
                            let value = editor.read(cx).value();
                            preview_ref.update(cx, |view, cx| view.set_text(&wiki::preview_source(&value, this.root.is_some()), cx));
                        }
                    }
                    let editor_id = editor.entity_id();
                    if let Some(index) = this
                        .documents
                        .iter()
                        .position(|d| d.editor.entity_id() == editor_id)
                    {
                        this.schedule_save(index, cx);
                        this.schedule_word_count(index, false, cx);
                    }
                    cx.notify();
                }
            },
        );
        let cursor_subscription = cx.observe(&editor, |this, editor, cx| {
            if this.wiki_completion.is_some() { cx.notify(); }
            if this.mode != Mode::Split {
                return;
            }
            let Some(index) = this.active else {
                return;
            };
            let doc = &this.documents[index];
            if doc.editor.entity_id() == editor.entity_id()
                && doc.last_reader_cursor != Some(editor.read(cx).cursor())
            {
                this.reveal_editor_cursor(index, cx);
            }
        });
        let preview_subscription = cx.observe(&preview, |this, preview, cx| {
            if this.mode != Mode::Split {
                return;
            }
            let Some(index) = this.active else {
                return;
            };
            let doc = &this.documents[index];
            // The classic reader, kept in step for exports, isn't the page
            // shown: its changes don't move the live page.
            if doc.live.is_some() {
                return;
            }
            if doc.preview.entity_id() == preview.entity_id()
                && doc.last_preview_text.as_ref() != Some(&preview.read(cx).rendered_text())
            {
                this.reveal_editor_cursor(index, cx);
            }
        });
        let spellcheck = markdown.then(|| cx.new(|cx| spellcheck::Spellcheck::new(&editor, source.len(), cx)));
        // Live Preview's page, for ordinary Markdown notes.
        let live = (markdown && large_reader.is_none() && !classic_reader()).then(|| {
            let owner = cx.entity().downgrade();
            let base = path.as_ref().and_then(|p| p.parent()).map(PathBuf::from);
            let editor = editor.clone();
            cx.new(|cx| live::LiveView::new(editor, owner, base, cx))
        });
        self.documents.push(Document {
            path,
            saved: source,
            dirty: false,
            editor_loaded: !large || !markdown,
            large_reader,
            stats,
            _stats_task: None,
            spellcheck,
            last_reader_cursor: None,
            last_preview_text: None,
            _preview_task: None,
            _autosave_timer: None,
            revision: 0,
            saving: false,
            close_after_save: false,
            disk_stamp: None,
            disk_prompt: false,
            missing: false,
            locked: false,
            pinned: false,
            live,
            editor,
            preview,
            preview_loaded: false,
            outline: Vec::new(),
            last_viewed: 0,
            markdown,
            _subscriptions: vec![subscription, cursor_subscription, preview_subscription],
        });
        self.active = Some(self.documents.len() - 1);
        self.refocus = true;
        if let Some(path) = self.documents.last().and_then(|d| d.path.clone()) {
            self.reveal_in_tree(&path, cx);
            if lock::is_locked(&path, cx) {
                self.set_locked(self.documents.len() - 1, true, cx);
            }
        }
        self.schedule_word_count(self.documents.len() - 1, true, cx);
        self.mode = if markdown { Mode::Read } else { Mode::Edit };
        self.message("Ready", false, cx);
    }

    fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        log::info!(target: "enso::document", "file.open.request path={path:?}");
        if path.is_dir() {
            self.switch_workspace(path, false, window, cx);
            return;
        }
        if let Some(index) = self
            .documents
            .iter()
            .position(|d| d.path.as_ref() == Some(&path))
        {
            self.active = Some(index);
            self.refocus = true;
            cx.notify();
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let busy = self.busy(format!("open:{}", path.display()), format!("Opening “{name}”…"), cx);
        let task = cx.background_executor().spawn(async move {
            let started = std::time::Instant::now();
            files::read_text(&path).inspect_err(|error| {
                log::error!(target: "enso::document", "file.open.failed path={path:?} error={error:?}");
            }).map(|text| {
                let sections =
                    if files::is_markdown(&path) && text.len() >= reader::LARGE_DOCUMENT_BYTES {
                        Some(reader::LargeReader::index(&text))
                    } else {
                        None
                    };
                log::info!(target: "enso::document", "file.open.loaded path={path:?} bytes={} sections={} elapsed_ms={}", text.len(), sections.as_ref().map_or(0, Vec::len), started.elapsed().as_millis());
                (path, text, sections)
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish(busy, None, cx);
                match result {
                    Ok((path, source, sections)) => {
                        this.add_document(Some(path), source, sections, window, cx)
                    }
                    Err(error) => this.message(error.to_string(), true, cx),
                }
            });
        })
        .detach();
    }

    /// Open `path` (or switch to its tab) with the cursor at byte `offset`,
    /// `matches` (what a search found) highlighted for a moment.
    fn open_path_at(
        &mut self,
        path: PathBuf,
        offset: usize,
        matches: Vec<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.documents.iter().position(|d| d.path.as_ref() == Some(&path)) {
            self.active = Some(index);
            self.refocus = true;
            let id = self.documents[index].editor.entity_id();
            self.pending_jump = Some((id, offset, 120));
            self.pending_flash = (!matches.is_empty()).then(|| (id, matches));
            cx.notify();
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let busy = self.busy(format!("open:{}", path.display()), format!("Opening “{name}”…"), cx);
        let task = cx.background_executor().spawn({
            let path = path.clone();
            async move {
                files::read_text(&path).map(|text| {
                    let sections = (files::is_markdown(&path)
                        && text.len() >= reader::LARGE_DOCUMENT_BYTES)
                        .then(|| reader::LargeReader::index(&text));
                    (text, sections)
                })
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish(busy, None, cx);
                match result {
                Ok((text, sections)) => {
                    this.add_document(Some(path), text, sections, window, cx);
                    if let Some(doc) = this.active.and_then(|i| this.documents.get(i)) {
                        this.pending_jump = Some((doc.editor.entity_id(), offset, 120));
                        this.pending_flash = (!matches.is_empty()).then(|| (doc.editor.entity_id(), matches));
                    }
                }
                Err(error) => this.message(error.to_string(), true, cx),
                }
            });
        })
        .detach();
    }

    /// Run `pending_jump` once its document can show the position: the
    /// editor at once, the reader after its text has been laid out.
    fn run_pending_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, offset, frames)) = self.pending_jump else {
            return;
        };
        let Some(doc) = self.documents.iter().find(|d| d.editor.entity_id() == id) else {
            self.pending_jump = None;
            return;
        };
        let ready = self.mode == Mode::Edit
            || doc.live.is_some()
            || doc.large_reader.is_some()
            || (doc.preview_loaded && !doc.preview.read(cx).rendered_text().source().is_empty());
        if ready || frames == 0 {
            self.pending_jump = None;
            let flash = self.pending_flash.take().filter(|(of, _)| *of == id).map(|(_, range)| range);
            cx.defer_in(window, move |this, window, cx| {
                this.jump_to_heading(id, offset, window, cx);
                if let Some(range) = flash {
                    this.flash_match(id, range, cx);
                }
            });
        } else {
            self.pending_jump = Some((id, offset, frames - 1));
            window.request_animation_frame();
        }
    }

    fn pick(&mut self, directory: bool, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: !directory,
            directories: directory,
            multiple: false,
            prompt: Some(
                if directory {
                    "Open folder"
                } else {
                    "Open text file"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.open_path(path, window, cx);
                    }
                }
                Ok(Err(error)) => this.message(error.to_string(), true, cx),
                _ => {}
            });
        })
        .detach();
    }

    fn open_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        log::info!(target: "enso::workspace", "workspace.open path={path:?}");
        self.link_task = None;
        self.link_index = Default::default();
        self.link_snapshot = Default::default();
        self.link_moves.clear();
        self.repairing_links = false;
        self.wiki_completion = None;
        self.root = Some(path.clone());
        self.file_icons = Default::default();
        self.icon_picker = None;
        self.icon_error = None;
        self.refresh_file_icons(file_icons::reconcile(&path, &[], &[]), cx);
        self.refresh_links(cx);
        self.folders.clear();
        self.folder_stamps.clear();
        self.expanded.clear();
        self.selected = None;
        self.naming = None;
        self.renaming = None;
        self.expanded.insert(path.clone());
        workspaces::record(&path, cx);
        let title = path
            .file_name()
            .map(|n| format!("{} — enso", n.to_string_lossy()))
            .unwrap_or_else(|| "enso".into());
        let handle = self.window_handle;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.set_window_title(&title));
        });
        self.restore_session(path.clone(), cx);
        self.load_folder(path, cx);
    }

    /// Check the open files against the disk every so often. Polling, not
    /// file-system events: it works the same on network drives and in synced
    /// folders (iCloud, Dropbox), where events are unreliable, and a file is
    /// only read when its modified time or size moved.
    fn watch_disk(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1500))
                    .await;
                let Ok((open, shown)) = this.read_with(cx, |this, _| {
                    let open = this
                        .documents
                        .iter()
                        .filter(|d| !d.saving && !d.disk_prompt)
                        .filter_map(|d| {
                            Some((d.editor.entity_id(), d.path.clone()?, d.disk_stamp, d.saved.clone()))
                        })
                        .collect::<Vec<_>>();
                    (open, this.shown_folders())
                }) else {
                    return;
                };
                if !open.is_empty() {
                    let changes = cx
                        .background_executor()
                        .spawn(async move { files::changed_on_disk(open) })
                        .await;
                    if !changes.is_empty() {
                        let _ = this.update_in(cx, |this, window, cx| {
                            for change in changes {
                                this.apply_disk_change(change, window, cx);
                            }
                        });
                    }
                }
                let _ = this.update(cx, |this, cx| this.refresh_links(cx));
                if !shown.is_empty() {
                    let changed = cx
                        .background_executor()
                        .spawn(async move { files::changed_folders(shown) })
                        .await;
                    if !changed.is_empty() {
                        let _ = this.update(cx, |this, cx| this.refresh_folders(changed, cx));
                    }
                }
            }
        })
    }

    /// The folders the sidebar shows (the workspace and every expanded folder
    /// in it) with the stamp each was listed at. Only these are watched:
    /// a collapsed folder is read again when it's opened.
    fn shown_folders(&self) -> Vec<files::FolderWatch> {
        let Some(root) = &self.root else {
            return Vec::new();
        };
        self.expanded
            .iter()
            .filter(|folder| folder.starts_with(root))
            .filter_map(|folder| {
                let entries = self.folders.get(folder)?;
                Some(files::FolderWatch {
                    path: folder.clone(),
                    stamp: self.folder_stamps.get(folder).copied(),
                    watch_modified: (self.tree_sort.by == files::SortBy::Modified).then(|| entries.clone()),
                })
            })
            .collect()
    }

    /// Folders that changed on disk: list them again; ones that are gone
    /// leave the sidebar (their parent's new listing drops their row).
    fn refresh_folders(&mut self, changed: Vec<(PathBuf, bool)>, cx: &mut Context<Self>) {
        for (folder, exists) in changed {
            if exists {
                self.load_folder(folder, cx);
            } else {
                self.folders.retain(|p, _| !p.starts_with(&folder));
                self.folder_stamps.retain(|p, _| !p.starts_with(&folder));
                self.expanded.retain(|p| !p.starts_with(&folder));
                cx.notify();
            }
        }
    }

    fn apply_disk_change(
        &mut self,
        change: files::DiskChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.documents.iter().position(|d| d.editor.entity_id() == change.id)
        else {
            return;
        };
        let doc = &mut self.documents[index];
        // A save started since the check: it will compare with the disk itself.
        if doc.saving {
            return;
        }
        let Some((stamp, text)) = change.now else {
            if !std::mem::replace(&mut doc.missing, true) {
                let title = doc.title();
                self.message(format!("“{title}” was moved or deleted outside enso."), true, cx);
            }
            return;
        };
        doc.missing = false;
        doc.disk_stamp = Some(stamp);
        let Some(text) = text else {
            return; // Same text as enso's copy, only the timestamp moved.
        };
        if !doc.dirty {
            log::info!(target: "enso::document", "file.external_change path={:?} bytes={}", doc.path, text.len());
            self.reload_document(index, text, window, cx);
            return;
        }
        // Edits here that the file doesn't have yet, and a different file:
        // the user picks which one wins.
        doc.disk_prompt = true;
        log::warn!(target: "enso::document", "file.conflict path={:?} unsaved_edits=true", doc.path);
        let title = doc.title();
        let editor_id = change.id;
        let receiver = window.prompt(
            PromptLevel::Warning,
            &format!("“{title}” changed on disk"),
            Some("Another app changed this file while you had unsaved edits in enso."),
            &["Keep My Version", "Use the Version on Disk"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = receiver.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(index) =
                    this.documents.iter().position(|d| d.editor.entity_id() == editor_id)
                else {
                    return;
                };
                this.documents[index].disk_prompt = false;
                if answer == Ok(1) {
                    this.reload_document(index, text, window, cx);
                } else {
                    // Overwrite the file with the edits: the next save expects
                    // the disk's text, so its conflict check passes.
                    this.documents[index].saved = Arc::new(text);
                    this.start_save(index, cx);
                }
            });
        })
        .detach();
    }

    /// Replace a document's text with what's on disk, keeping the cursor.
    fn reload_document(
        &mut self,
        index: usize,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doc = &mut self.documents[index];
        let text = Arc::new(text);
        doc.saved = text.clone();
        doc.dirty = false;
        doc._autosave_timer = None;
        // `set_value` raises no change event, so this isn't taken for an edit;
        // the preview and word count are refreshed here instead.
        if doc.editor_loaded || doc.large_reader.is_none() {
            doc.editor.update(cx, |editor, cx| {
                let cursor = editor.cursor().min(text.len());
                editor.set_value(text.as_str(), window, cx);
                if text.is_char_boundary(cursor) {
                    editor.set_selected_range(cursor..cursor, cx);
                }
            });
        }
        if let Some(reader) = doc.large_reader.clone() {
            let source = text.clone();
            let task = cx
                .background_executor()
                .spawn(async move { reader::LargeReader::index(&source) });
            let source = text.clone();
            cx.spawn(async move |_, cx| {
                let sections = task.await;
                let _ = reader.update(cx, |reader, cx| reader.replace(source, sections, cx));
            })
            .detach();
        }
        if doc.preview_loaded && doc.large_reader.is_none() {
            doc.preview.update(cx, |preview, cx| preview.set_text(&wiki::preview_source(&text, self.root.is_some()), cx));
        }
        doc.revision += 1;
        self.schedule_word_count(index, true, cx);
        let title = self.documents[index].title();
        self.toast(
            ui::toast::done(SharedString::from(format!("reloaded:{title}")), format!("Reloaded “{title}”"), "It changed outside enso."),
            cx,
        );
        cx.notify();
    }

    /// Expand the folders between the workspace and `path`, so a file opened
    /// from deep inside the workspace shows in the sidebar.
    fn reveal_in_tree(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let mut folders: Vec<_> = path
            .ancestors()
            .skip(1)
            .take_while(|folder| folder.starts_with(&root) && *folder != root)
            .map(std::path::Path::to_path_buf)
            .collect();
        folders.reverse();
        for folder in folders {
            if self.expanded.insert(folder.clone()) {
                self.load_folder(folder, cx);
            }
        }
    }

    /// This window's workspace session as it stands: its saved files in tab
    /// order, the active one, the view mode and the sidebar.
    fn current_session(&self) -> Option<(PathBuf, session::Session)> {
        let root = self.root.clone()?;
        // A tab only waiting to finish saving before it closes isn't part of it.
        let saved: Vec<_> = self
            .documents
            .iter()
            .filter(|d| d.path.is_some() && !d.close_after_save)
            .collect();
        let active = self.active.and_then(|i| {
            let id = self.documents[i].editor.entity_id();
            saved.iter().position(|d| d.editor.entity_id() == id)
        });
        Some((
            root,
            session::Session {
                tabs: saved.iter().filter_map(|d| d.path.clone()).collect(),
                pinned: saved.iter().filter(|d| d.pinned).filter_map(|d| d.path.clone()).collect(),
                active,
                mode: match self.mode {
                    Mode::Read => "read",
                    Mode::Edit => "edit",
                    Mode::Split => "split",
                }
                .into(),
                sidebar_open: self.sidebar_open,
                sidebar_width: f32::from(self.sidebar_width),
                tree_sort: self.tree_sort,
                // Sorted: `expanded` is a set, and an unchanged session must
                // compare equal so it isn't written again.
                expanded: {
                    let mut folders: Vec<_> =
                        self.expanded.iter().filter(|p| self.root.as_ref() != Some(*p)).cloned().collect();
                    folders.sort();
                    folders
                },
            },
        ))
    }

    fn save_session(&mut self, cx: &mut App) {
        if self.restoring_session {
            return;
        }
        if let Some(current) = self.current_session() {
            if self.saved_session.as_ref() != Some(&current) {
                session::save(&current.0, current.1.clone(), cx);
                self.saved_session = Some(current);
            }
        }
    }

    /// Reopen what `root` had open last time: the view and sidebar at once,
    /// the tabs once their files are read, in their old order.
    fn restore_session(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some(saved) = session::get(&root, cx) else {
            self.tree_sort = files::TreeSort::default();
            return;
        };
        let mode = match saved.mode.as_str() {
            "edit" => Mode::Edit,
            "split" => Mode::Split,
            _ => Mode::Read,
        };
        // Width and sorting belong to the workspace. Visibility is app-wide.
        self.sidebar_width = px(saved.sidebar_width.clamp(160., 480.));
        self.tree_sort = saved.tree_sort;
        for folder in &saved.expanded {
            if folder.starts_with(&root) && folder.is_dir() && self.expanded.insert(folder.clone()) {
                self.load_folder(folder.clone(), cx);
            }
        }
        if saved.tabs.is_empty() {
            return;
        }
        self.restoring_session = true;
        let count = saved.tabs.len();
        let busy = self.busy(
            format!("restore:{}", root.display()),
            if count == 1 { "Opening your note…".to_string() } else { format!("Opening your {count} notes…") },
            cx,
        );
        let tabs = saved.tabs.clone();
        let task = cx.background_executor().spawn(async move {
            tabs.into_iter()
                .map(|path| {
                    // Moved or deleted files are skipped.
                    let loaded = files::read_text(&path).ok().map(|text| {
                        let sections = (files::is_markdown(&path)
                            && text.len() >= reader::LARGE_DOCUMENT_BYTES)
                            .then(|| reader::LargeReader::index(&text));
                        (text, sections)
                    });
                    (path, loaded)
                })
                .collect::<Vec<_>>()
        });
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let files = task.await;
            let _ = handle.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.finish(busy, None, cx);
                    this.restoring_session = false;
                    // The user moved on to another workspace meanwhile.
                    if this.root.as_ref() != Some(&root) {
                        return;
                    }
                    let mut active = None;
                    for (i, (path, loaded)) in files.into_iter().enumerate() {
                        let Some((text, sections)) = loaded else {
                            continue;
                        };
                        this.add_document(Some(path.clone()), text, sections, window, cx);
                        if let Some(doc) = this.documents.iter_mut().find(|d| d.path.as_ref() == Some(&path)) {
                            doc.pinned = saved.pinned.contains(&path);
                        }
                        if saved.active == Some(i) {
                            active = this.documents.iter().position(|d| d.path.as_ref() == Some(&path));
                        }
                    }
                    let active_id = active.or(this.active).map(|i| this.documents[i].editor.entity_id());
                    this.documents.sort_by_key(|doc| !doc.pinned);
                    this.active = active_id.and_then(|id| this.documents.iter().position(|doc| doc.editor.entity_id() == id));
                    // Opening a file shows it in Read; set_mode also fills the
                    // editor that Edit and Split show.
                    this.set_mode(mode, window, cx);
                    cx.notify();
                })
            });
        })
        .detach();
    }

    /// Show the workspace at `path`: in the window that already has it, in a
    /// new window, or in place of this window's workspace.
    fn switch_workspace(
        &mut self,
        path: PathBuf,
        new_window: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switcher_open = false;
        cx.notify();
        if !path.is_dir() {
            self.message(
                format!("“{}” is no longer available.", path.display()),
                true,
                cx,
            );
            return;
        }
        if self.root.as_ref() == Some(&path) {
            return;
        }
        if let Some(handle) = window_for(&path, cx.entity_id(), cx) {
            cx.defer(move |cx| activate(handle, cx));
            return;
        }
        if new_window {
            cx.defer(move |cx| open_workspace_window(Some(path), cx));
            return;
        }
        if self.repairing_links || !self.link_moves.is_empty() {
            let handle = self.window_handle;
            self.after_tree_change(move |_, cx| {
                let weak = cx.entity().downgrade();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = weak.update(cx, |app, cx| app.switch_workspace(path, false, window, cx));
                    });
                });
            }, cx);
            return;
        }
        // Tabs belong to the workspace they were opened from. Closing flushes
        // pending edits first, as closing a tab by hand does. Remember them
        // first, to bring them back when this workspace is opened again.
        self.save_session(cx);
        for index in (0..self.documents.len()).rev() {
            self.flush_and_close_document(index, cx);
        }
        self.open_folder(path, cx);
        self.focus.focus(window, cx);
    }

    /// Where a new file or folder goes: into the selected folder, beside the
    /// selected file, or at the top of the workspace.
    fn target_dir(&self) -> Option<PathBuf> {
        let root = self.root.as_ref()?;
        let dir = match &self.selected {
            Some(path) if path.is_dir() => path.clone(),
            Some(path) => path.parent()?.to_path_buf(),
            None => root.clone(),
        };
        Some(if dir.starts_with(root) { dir } else { root.clone() })
    }

    fn start_naming(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.target_dir() else {
            return;
        };
        self.start_naming_in(dir, folder, window, cx);
    }

    fn start_naming_in(&mut self, dir: PathBuf, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_open = true;
        self.reveal_in_tree(&dir, cx);
        if Some(&dir) != self.root.as_ref() && self.expanded.insert(dir.clone()) {
            self.load_folder(dir.clone(), cx);
        }
        let value = if folder { "New Folder" } else { "New Document" };
        self.naming = Some(NewEntry { dir, folder });
        self.filename.update(cx, |s, cx| {
            s.set_placeholder(value, window, cx);
            s.set_value(value, window, cx);
            s.set_selected_range(0..value.len(), cx);
        });
        self.filename.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn cancel_naming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.naming.take().is_some() {
            if self.filename.focus_handle(cx).is_focused(window) {
                self.focus.focus(window, cx);
            }
            cx.notify();
        }
    }

    fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_some() {
            self.start_naming(true, window, cx);
        } else {
            self.message("Open a folder to add folders to it.", true, cx);
        }
    }

    fn reload_tree(&mut self, cx: &mut Context<Self>) {
        for path in self.expanded.iter().cloned().collect::<Vec<_>>() {
            self.load_folder(path, cx);
        }
    }

    fn load_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let root = self.root.clone();
        let sort = self.tree_sort;
        let task = cx.background_executor().spawn(async move {
            // Stamped before reading, so a change made while it's read is
            // still seen by the next check.
            let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            (path.clone(), stamp, files::list_folder(&path, sort))
        });
        cx.spawn(async move |this, cx| {
            let (path, stamp, result) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.root != root || this.tree_sort != sort {
                    return;
                }
                match result {
                    Ok(entries) => {
                        if let Some(stamp) = stamp {
                            this.folder_stamps.insert(path.clone(), stamp);
                        }
                        this.folders.insert(path, entries.into());
                        cx.notify();
                    }
                    Err(error) => this.message(error.to_string(), true, cx),
                }
            });
        })
        .detach();
    }

    fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_some() {
            self.start_naming(false, window, cx);
        } else {
            let folder = std::env::current_dir().unwrap_or_default();
            let receiver = cx.prompt_for_new_path(&folder, Some("Untitled.md"));
            cx.spawn_in(window, async move |this, cx| {
                let result = receiver.await;
                let _ = this.update_in(cx, |this, window, cx| match result {
                    Ok(Ok(Some(path))) => match files::save_as(&path, "") {
                        Ok(()) => {
                            this.add_document(Some(path), String::new(), None, window, cx);
                            this.mode = Mode::Edit;
                            if let Some(i) = this.active {
                                this.documents[i].editor.focus_handle(cx).focus(window, cx);
                            }
                        }
                        Err(error) => this.message(error.to_string(), true, cx),
                    },
                    Ok(Err(error)) => this.message(error.to_string(), true, cx),
                    _ => {}
                });
            })
            .detach();
        }
    }

    fn create_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(NewEntry { dir, folder }) = self.naming.take() else {
            return;
        };
        let name = self.filename.read(cx).value().to_string();
        let created = if folder {
            files::create_folder(&dir, &name)
        } else {
            files::create_document(&dir, &name)
        };
        match created {
            Ok(path) => {
                self.load_folder(dir, cx);
                self.marked.clear();
                self.selected = Some(path.clone());
                if folder {
                    self.focus.focus(window, cx);
                } else {
                    self.add_document(Some(path), String::new(), None, window, cx);
                    self.mode = Mode::Edit;
                    if let Some(i) = self.active {
                        self.documents[i].editor.focus_handle(cx).focus(window, cx);
                    }
                }
                cx.notify();
            }
            Err(error) => {
                // Keep the field open so the name can be corrected.
                self.naming = Some(NewEntry { dir, folder });
                let message = if error.kind() == std::io::ErrorKind::AlreadyExists {
                    "An item with that name already exists in this folder.".to_string()
                } else {
                    error.to_string()
                };
                self.toast(ui::toast::error(message), cx);
            }
        }
    }

    /// Save pasted images under the workspace's hidden `.assets/images` and
    /// insert an `<img>` for each at the cursor, one per line. A file outside the workspace keeps
    /// its images beside it instead, in its own folder's `.assets/images`.
    fn paste_images(
        &mut self,
        images: Vec<PastedImage>,
        editor: Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_locked(editor.entity_id()) {
            self.message("This page is locked. Unlock it to add images.", true, cx);
            return;
        }
        let Some(doc_path) = self
            .documents
            .iter()
            .find(|doc| doc.editor.entity_id() == editor.entity_id())
            .and_then(|doc| doc.path.clone())
        else {
            self.message("Save this note before pasting images into it.", true, cx);
            return;
        };
        let Some(doc_dir) = doc_path.parent().map(PathBuf::from) else {
            return;
        };
        let root = self
            .root
            .clone()
            .filter(|root| doc_dir.starts_with(root))
            .unwrap_or_else(|| doc_dir.clone());
        // Saving the images happens off the window's thread (a big
        // screenshot takes a moment), then the links go in where the cursor
        // was when they were pasted.
        let selection = editor.read(cx).selected_range();
        let count = images.len();
        let busy = self.busy(
            format!("images:{}", editor.entity_id()),
            if count == 1 { "Adding the image…".to_string() } else { format!("Adding {count} images…") },
            cx,
        );
        let task = cx.background_executor().spawn(async move {
            images
                .into_iter()
                .map(|image| {
                    let saved = match &image {
                        PastedImage::Data(image) => {
                            files::save_image(&root, None, &image.bytes, image.format.extension())
                        }
                        PastedImage::File(path) => files::import_image(&root, path),
                    }?;
                    let alt = saved
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "image".into());
                    // An <img> tag rather than ![](): Markdown images cannot be
                    // sized, and this one starts at the reading column's width.
                    let attr = |value: &str| {
                        value
                            .replace('&', "&amp;")
                            .replace('"', "&quot;")
                            .replace('<', "&lt;")
                    };
                    let link = files::relative_link(&doc_dir, &saved);
                    Ok(format!(
                        "<img src=\"{}\" alt=\"{}\" width=\"100%\" />",
                        attr(&link),
                        attr(&alt)
                    ))
                })
                .collect::<Vec<std::io::Result<String>>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let results = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish(busy, None, cx);
                let mut links = Vec::new();
                for result in results {
                    match result {
                        Ok(link) => links.push(link),
                        Err(error) => {
                            this.message(format!("Could not save the image: {error}"), true, cx)
                        }
                    }
                }
                if !links.is_empty() {
                    editor.update(cx, |editor, cx| {
                        let text = editor.text().clone();
                        let len = text.len();
                        let start = selection.start.min(len);
                        let end = selection.end.clamp(start, len);
                        if text.is_char_boundary(start) && text.is_char_boundary(end) {
                            editor.set_selected_range(start..end, cx);
                        }
                        editor.replace(links.join("\n"), window, cx)
                    });
                }
            });
        })
        .detach();
    }

    /// Files dropped on the document area: images are inserted into the open
    /// note at its cursor (as pasting them would), other files open as tabs.
    fn drop_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let (images, others): (Vec<_>, Vec<_>) =
            paths.into_iter().partition(|path| files::is_image(path));
        if !images.is_empty() {
            match self.active.map(|i| &self.documents[i]).filter(|d| d.markdown) {
                Some(doc) => {
                    let editor = doc.editor.clone();
                    // In View the page's caret is the one that counts:
                    // the hidden editor's selection is wherever it was left.
                    if self.mode == Mode::Read
                        && let Some(live) = &doc.live
                        && let Some(range) = live.read(cx).caret_range()
                    {
                        live.update(cx, |live, cx| live.commit_tx(cx));
                        editor.update(cx, |e, cx| e.set_selected_range(range, cx));
                    }
                    let images = images.into_iter().map(PastedImage::File).collect();
                    self.paste_images(images, editor, window, cx);
                }
                None => self.message("Open a note to drop images into it.", true, cx),
            }
        }
        for path in others {
            if path.is_file() {
                self.open_path(path, window, cx);
            }
        }
    }

    /// The tree row last clicked, if it is still inside the open workspace.
    /// The sidebar's selection: the picked rows, or the one selected row.
    /// What's inside a selected folder goes with the folder, not on its own.
    fn selection(&self) -> Vec<PathBuf> {
        let Some(root) = &self.root else { return Vec::new() };
        let picked: Vec<PathBuf> = if self.marked.len() > 1 {
            self.marked
                .iter()
                .filter(|p| *p != root && p.starts_with(root) && p.exists())
                .cloned()
                .collect()
        } else {
            self.selected_entry().into_iter().collect()
        };
        outermost(picked)
    }

    /// What an action on `path`'s row works on: the whole selection when
    /// the row is part of it, else just that row.
    fn selection_with(&self, path: &PathBuf) -> Vec<PathBuf> {
        if self.marked.len() > 1 && self.marked.contains(path) {
            self.selection()
        } else {
            vec![path.clone()]
        }
    }

    /// A Cmd/Ctrl-click (`toggle`) adds the row to the selection or takes it
    /// out; a Shift-click picks every row from the selected one to it, when
    /// both are in the same folder. False when the click is a plain one.
    fn pick_row(&mut self, path: &PathBuf, shift: bool, toggle: bool) -> bool {
        if toggle {
            if self.marked.is_empty() {
                self.marked.extend(self.selected_entry());
            }
            if let Some(i) = self.marked.iter().position(|p| p == path) {
                self.marked.remove(i);
                if self.selected.as_ref() == Some(path) {
                    self.selected = self.marked.last().cloned();
                }
            } else {
                self.marked.push(path.clone());
                self.selected = Some(path.clone());
            }
            return true;
        }
        if !shift {
            return false;
        }
        let Some(anchor) = self.selected_entry() else { return false };
        // Ranges stay within one folder.
        if anchor.parent() != path.parent() {
            return false;
        }
        let Some(siblings) = path.parent().and_then(|p| self.folders.get(p)) else {
            return false;
        };
        let at = |p: &PathBuf| siblings.iter().position(|e| &e.path == p);
        let (Some(a), Some(b)) = (at(&anchor), at(path)) else { return false };
        // The selected row stays the anchor, so another Shift-click extends
        // or shrinks the range from it.
        self.marked = siblings[a.min(b)..=a.max(b)].iter().map(|e| e.path.clone()).collect();
        true
    }

    fn selected_entry(&self) -> Option<PathBuf> {
        let root = self.root.as_ref()?;
        self.selected
            .clone()
            .filter(|path| path != root && path.starts_with(root) && path.exists())
    }

    /// Delete from the sidebar or the palette: to the Trash, after a system
    /// prompt unless Settings › Confirm Before Deleting is off.
    fn delete_entry(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !settings::confirm_delete(cx) {
            self.trash_entry(path, cx);
            return;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
        let detail = if path.is_dir() {
            format!("The folder and everything in it go to the {bin}.")
        } else {
            format!("You can restore it from the {bin}.")
        };
        let receiver = window.prompt(
            PromptLevel::Warning,
            &format!("Delete “{name}”?"),
            Some(&detail),
            &[format!("Move to {bin}").as_str(), "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if receiver.await == Ok(0) {
                let _ = this.update(cx, |this, cx| this.trash_entry(path, cx));
            }
        })
        .detach();
    }

    /// Delete several sidebar items at once, after one prompt.
    fn delete_entries(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.len() <= 1 {
            if let Some(path) = paths.into_iter().next() {
                self.delete_entry(path, window, cx);
            }
            return;
        }
        if !settings::confirm_delete(cx) {
            self.trash_entries(paths, cx);
            return;
        }
        let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
        let receiver = window.prompt(
            PromptLevel::Warning,
            &format!("Delete {} items?", paths.len()),
            Some(&format!("You can restore them from the {bin}.")),
            &[format!("Move to {bin}").as_str(), "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if receiver.await == Ok(0) {
                let _ = this.update(cx, |this, cx| this.trash_entries(paths, cx));
            }
        })
        .detach();
    }

    /// Move a file or folder to the Trash (Recycle Bin on Windows). Only an
    /// item that can't be recycled is ever deleted outright, and then the
    /// system asks first (Windows) or the move fails and nothing is deleted
    /// (macOS, Linux).
    fn trash_entry(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.trash_entries(vec![path], cx);
    }

    /// Trash each item, then say once what went: "Moved “note.md” to the
    /// Trash", or "Moved 3 items to the Trash".
    fn trash_entries(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut gone = Vec::new();
        for path in paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // On the main thread: Windows' "delete permanently?" dialog needs it.
            if let Some(root) = self.root.clone() {
                self.refresh_file_icons(file_icons::reconcile(&root, &[], &[]), cx);
            }
            match files::move_to_trash(&path) {
                Ok(()) => {
                    self.forget_entry(&path, cx);
                    gone.push(name);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                    self.toast(ui::toast::done(SharedString::from(format!("kept:{name}")), format!("Kept “{name}”"), error.to_string()), cx)
                }
                Err(error) => self.message(format!("Could not delete “{name}”: {error}"), true, cx),
            }
        }
        let bin = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
        let message = match gone.as_slice() {
            [] => return,
            [name] => format!("Moved “{name}” to the {bin}"),
            _ => format!("Moved {} items to the {bin}", gone.len()),
        };
        self.toast(ui::toast::done("trashed", message, ""), cx);
    }

    /// Drop everything that pointed at a file or folder that is gone: its
    /// tabs (their edits went with it), tree state and selection.
    fn forget_entry(&mut self, path: &PathBuf, cx: &mut Context<Self>) {
        if let Some(root) = self.root.clone() {
            self.refresh_file_icons(file_icons::reconcile(&root, &[], &[]), cx);
        }
        if self.icon_picker.as_ref().is_some_and(|(p, _)| p.starts_with(path)) { self.icon_picker = None; }
        for index in (0..self.documents.len()).rev() {
            if self.documents[index]
                .path
                .as_ref()
                .is_some_and(|p| p.starts_with(path))
            {
                self.remove_document(index, cx);
            }
        }
        self.folders.retain(|p, _| !p.starts_with(path));
        self.expanded.retain(|p| !p.starts_with(path));
        self.marked.retain(|p| !p.starts_with(path));
        if self.selected.as_ref().is_some_and(|p| p.starts_with(path)) {
            self.selected = None;
        }
        if self.renaming.as_ref().is_some_and(|p| p.starts_with(path)) {
            self.renaming = None;
        }
        if self.naming.as_ref().is_some_and(|n| n.dir.starts_with(path)) {
            self.naming = None;
        }
        if let Some(parent) = path.parent() {
            self.load_folder(parent.to_path_buf(), cx);
        }
        cx.notify();
    }

    /// Rename a note from anywhere (the command palette): its row in the
    /// sidebar, shown and opened up to it, takes the new name inline.
    pub(crate) fn rename_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !self.root.as_ref().is_some_and(|root| path.starts_with(root)) {
            self.message("Open its folder as the workspace to rename it.", true, cx);
            return;
        }
        self.sidebar_open = true;
        self.reveal_in_tree(&path, cx);
        self.selected = Some(path.clone());
        self.start_rename(path, window, cx);
    }

    fn start_rename(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let directory = path.is_dir();
        let name = files::tree_label(&path, directory);
        let stem = if directory || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
            name.len()
        } else {
            name.rfind('.').filter(|dot| *dot > 0).unwrap_or(name.len())
        };
        self.renaming = Some(path);
        self.rename_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.set_selected_range(0..stem, cx);
        });
        self.rename_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.renaming.take() else {
            return;
        };
        let name = self.rename_input.read(cx).value().to_string();
        self.rename_entry_when_ready(old, name, cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// A file or folder went from `old` to `new` (renamed or moved): open
    /// tabs, the selection and expanded folders follow it, and both folders
    /// it touched are listed again.
    fn entry_moved(&mut self, old: &PathBuf, new: &PathBuf, cx: &mut Context<Self>) {
        self.follow_entry_move(old, new, cx);
        self.queue_link_move(old, new, cx);
    }

    fn follow_entry_move(&mut self, old: &PathBuf, new: &PathBuf, cx: &mut Context<Self>) {
        if let Some(root) = self.root.clone() {
            self.refresh_file_icons(file_icons::reconcile(&root, &[links::Move { old: old.clone(), new: new.clone() }], &[]), cx);
        }
        if self.icon_picker.as_ref().is_some_and(|(p, _)| p.starts_with(old)) { self.icon_picker = None; }
        lock::moved(old, new, cx);
        let moved = |path: &PathBuf| {
            path.strip_prefix(old)
                .ok()
                .map(|rest| if rest.as_os_str().is_empty() { new.clone() } else { new.join(rest) })
        };
        if let Some(path) = self.selected.as_ref().and_then(|p| moved(p)) {
            self.selected = Some(path);
        }
        for path in &mut self.marked {
            if let Some(new) = moved(path) {
                *path = new;
            }
        }
        for doc in &mut self.documents {
            if let Some(path) = doc.path.as_ref().and_then(|p| moved(p)) {
                doc.markdown = files::is_markdown(&path);
                if let Some(reader) = &doc.large_reader {
                    let base = path.parent().map(PathBuf::from);
                    reader.update(cx, |reader, cx| reader.set_base(base, cx));
                }
                if let Some(live) = &doc.live {
                    live.update(cx, |live, cx| live.set_base(path.parent().map(PathBuf::from), cx));
                }
                doc.path = Some(path);
                doc.missing = false;
            }
        }
        self.folders.retain(|path, _| !path.starts_with(old));
        self.expanded = self
            .expanded
            .drain()
            .map(|path| moved(&path).unwrap_or(path))
            .collect();
        let reload: Vec<_> = old
            .parent()
            .into_iter()
            .chain(new.parent())
            .map(PathBuf::from)
            .chain(self.expanded.iter().filter(|p| p.starts_with(new)).cloned())
            .collect();
        for path in reload {
            self.load_folder(path, cx);
        }
    }

    /// Drag and drop in the sidebar: move a file or folder into `dir`.
    fn move_entry(&mut self, path: PathBuf, dir: PathBuf, cx: &mut Context<Self>) -> Option<PathBuf> {
        self.tree_drop = None;
        if self.tree_change_busy() {
            self.after_tree_change(move |app, cx| { app.move_entry(path, dir, cx); }, cx);
            return None;
        }
        // Let go where it already is (or on itself): nothing to do.
        if path.parent() == Some(dir.as_path()) || path == dir {
            return None;
        }
        let new = match files::move_into(&path, &dir) {
            Ok(new) => {
                if self.root.as_ref() != Some(&dir) && self.expanded.insert(dir.clone()) {
                    self.load_folder(dir, cx);
                }
                self.entry_moved(&path, &new, cx);
                self.selected = Some(new.clone());
                Some(new)
            }
            Err(error) => {
                self.message(error.to_string(), true, cx);
                None
            }
        };
        cx.notify();
        new
    }

    /// Move several sidebar items into `dir`; they stay selected there.
    fn move_entries(&mut self, paths: Vec<PathBuf>, dir: PathBuf, cx: &mut Context<Self>) {
        let paths = outermost(paths);
        if paths.len() == 1 {
            self.move_entry(paths[0].clone(), dir, cx);
            return;
        }
        // Moving a folder into one of the items being moved isn't possible.
        if paths.iter().any(|p| dir.starts_with(p)) {
            self.tree_drop = None;
            self.message("A folder can't be moved into itself.", true, cx);
            return;
        }
        let moved: Vec<PathBuf> = paths
            .into_iter()
            .map(|path| self.move_entry(path.clone(), dir.clone(), cx).unwrap_or(path))
            .collect();
        self.marked = moved;
        cx.notify();
    }

    /// A drag over the sidebar is over a row (or the list behind the rows)
    /// whose drop folder is `dir`.
    fn hover_tree_drop(
        &mut self,
        bounds: Bounds<Pixels>,
        point: Point<Pixels>,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if bounds.contains(&point) {
            self.tree_drop_point = Some(point);
            if self.tree_drop.as_ref() != Some(&dir) {
                self.tree_drop = Some(dir);
                cx.notify();
            }
        }
    }

    /// Files or folders from Finder (dropped or pasted) copied into `dir`.
    fn copy_into_folder(&mut self, paths: Vec<PathBuf>, dir: PathBuf, cx: &mut Context<Self>) {
        self.tree_drop = None;
        if !self.root.as_ref().is_some_and(|root| dir.starts_with(root)) || paths.is_empty() {
            return;
        }
        if self.tree_change_busy() || !self.link_moves.is_empty() {
            self.after_tree_change(move |app, cx| app.copy_into_folder(paths, dir, cx), cx);
            return;
        }
        let target = dir.clone();
        let root = self.root.clone().unwrap();
        let count = paths.len();
        let busy = self.busy(
            format!("copy-in:{}", dir.display()),
            if count == 1 { "Copying 1 item…".to_string() } else { format!("Copying {count} items…") },
            cx,
        );
        let task = cx.background_executor().spawn(async move {
            let results = paths
                .iter()
                .map(|path| (path.clone(), files::copy_into(path, &target)))
                .collect::<Vec<_>>();
            results
        });
        cx.spawn(async move |this, cx| {
            let results = task.await;
            let _ = this.update(cx, |this, cx| {
                this.finish(busy, None, cx);
                if this.root.as_ref() != Some(&root) { return; }
                let mut copied = Vec::new();
                let mut icon_copies = Vec::new();
                for (old, result) in results {
                    match result {
                        Ok(path) => { icon_copies.push(links::Move { old, new: path.clone() }); copied.push(path); },
                        Err(error) => this.message(error.to_string(), true, cx),
                    }
                }
                this.refresh_file_icons(file_icons::reconcile(&root, &[], &icon_copies), cx);
                // Wake the same filesystem reconciliation used for external
                // file-manager changes and sync arrivals. No link rewriting here.
                this.refresh_links(cx);
                // Show the copies: the folder and the folders above it open.
                this.reveal_in_tree(&dir, cx);
                this.expanded.insert(dir.clone());
                this.load_folder(dir, cx);
                if let Some(first) = copied.first() {
                    this.selected = Some(first.clone());
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Cmd/Ctrl+V in the sidebar: files copied in Finder go into the selected
    /// folder (or beside the selected file).
    /// Copy (or cut) the sidebar's selected file or folder, only while the
    /// sidebar has focus: in the editor or reader the keys work on text as
    /// usual. The file itself goes on the clipboard, so Finder can paste a
    /// copy. A cut item fades until it's pasted, which moves it.
    fn copy_selected(&mut self, cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selection();
        if paths.is_empty() || !self.focus.is_focused(window) {
            cx.propagate();
            return;
        }
        let text = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(paths.iter().cloned().collect())),
                ClipboardEntry::String(ClipboardString::new(text.clone())),
            ],
        });
        // Where the system clipboard keeps only text (Linux, Windows), paste
        // recognises that text as these files.
        self.copied_files = Some(CopiedFiles { paths, text, cut });
        cx.notify();
    }

    fn paste_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            cx.propagate();
            return;
        }
        let Some(dir) = self.target_dir() else {
            return;
        };
        let item = cx.read_from_clipboard();
        let mut paths: Vec<PathBuf> = item
            .as_ref()
            .map(|item| {
                item.entries()
                    .iter()
                    .filter_map(|entry| match entry {
                        ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().to_vec()),
                        _ => None,
                    })
                    .flatten()
                    .collect()
            })
            .unwrap_or_default();
        // Files copied in the sidebar, on a clipboard that kept only their text.
        if paths.is_empty()
            && let Some(copied) = &self.copied_files
            && item.as_ref().and_then(|i| i.text()).as_deref() == Some(copied.text.as_str())
        {
            paths = copied.paths.clone();
        }
        // Cut in the sidebar: pasting moves them, once.
        if let Some(copied) = self.copied_files.take_if(|c| c.cut && c.paths == paths) {
            self.move_entries(copied.paths, dir, cx);
            cx.write_to_clipboard(ClipboardItem { entries: Vec::new() });
            return;
        }
        if paths.is_empty() {
            cx.propagate();
            return;
        }
        self.copy_into_folder(paths, dir, cx);
    }

    fn close_current_file(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        self.close_document(index, cx);
    }

    fn close_document(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.documents[index].pinned {
            return;
        }
        self.flush_and_close_document(index, cx);
    }

    /// Workspace changes flush every tab, including pins; manual close does not.
    fn flush_and_close_document(&mut self, index: usize, cx: &mut Context<Self>) {
        let doc = &mut self.documents[index];
        if doc.dirty || doc.saving || self.repairing_links || !self.link_moves.is_empty() {
            doc.close_after_save = true;
            self.start_save(index, cx);
        } else {
            self.remove_document(index, cx);
        }
    }

    pub(crate) fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.active {
            self.toggle_tab_pin(index, cx);
        }
    }

    fn toggle_tab_pin(&mut self, index: usize, cx: &mut Context<Self>) {
        let pinned = self.documents.iter().filter(|doc| doc.pinned).count();
        let doc = &mut self.documents[index];
        doc.pinned = !doc.pinned;
        // Pinning while an autosave finishes cancels a pending tab close.
        if doc.pinned {
            doc.close_after_save = false;
        }
        let to = if doc.pinned { pinned } else { pinned - 1 };
        self.move_tab(index, to, cx);
        self.save_session(cx);
        cx.notify();
    }

    /// Move the tab at `from` to `to`, keeping the same document active.
    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.documents.len() || to >= self.documents.len() {
            return;
        }
        let pinned = self.documents.iter().filter(|doc| doc.pinned).count();
        let to = if self.documents[from].pinned {
            to.min(pinned - 1)
        } else {
            to.max(pinned)
        };
        if from == to { return; }
        let active = self.active.map(|i| self.documents[i].editor.entity_id());
        let doc = self.documents.remove(from);
        self.documents.insert(to, doc);
        self.active = active.and_then(|id| {
            self.documents.iter().position(|doc| doc.editor.entity_id() == id)
        });
        cx.notify();
    }

    /// Insertion boundary under the pointer, including gaps and trailing space.
    /// ScrollHandle stores item bounds before its scroll offset is applied.
    fn tab_insertion_slot(&self, x: Pixels) -> usize {
        let offset = self.tab_scroll.offset().x;
        let slot = (0..self.documents.len())
            .find(|&i| self.tab_scroll.bounds_for_item(i).is_some_and(|bounds| {
                x < bounds.center().x + offset
            }))
            .unwrap_or(self.documents.len());
        // Show the insertion marker where this tab can actually be dropped.
        let pinned = self.documents.iter().filter(|doc| doc.pinned).count();
        match self.dragging_tab.and_then(|i| self.documents.get(i)) {
            Some(doc) if doc.pinned => slot.min(pinned),
            Some(_) => slot.max(pinned),
            None => slot,
        }
    }

    fn remove_document(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.hovered_tab == Some(self.documents[index].editor.entity_id()) {
            self.hovered_tab = None;
        }
        let doc = self.documents.remove(index);
        log::info!(target: "enso::document", "document.close path={:?} bytes={}", doc.path, doc.saved.len());
        self.closed_tabs.push(ClosedTab {
            path: doc.path.clone(),
            source: doc.path.is_none().then(|| doc.editor.read(cx).value().to_string()),
            workspace: self.root.clone(),
        });
        if self.closed_tabs.len() > 30 { self.closed_tabs.remove(0); }
        self.active = match self.active {
            _ if self.documents.is_empty() => None,
            Some(active) if active > index => Some(active - 1),
            Some(active) if active == index => Some(index.min(self.documents.len() - 1)),
            other => other,
        };
        self.refocus = true;
        cx.notify();
    }

    fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(tab) = self.closed_tabs.pop() {
            if tab.workspace != self.root { continue; }
            if let Some(path) = tab.path {
                // Deleted files are skipped; manually reopened files are already
                // present and should not prevent restoring the next closed tab.
                if !path.is_file() || self.documents.iter().any(|doc| doc.path.as_ref() == Some(&path)) {
                    continue;
                }
                self.open_path(path, window, cx);
            } else {
                self.add_document(None, tab.source.unwrap_or_default(), None, window, cx);
            }
            return;
        }
    }

    fn schedule_save(&mut self, index: usize, cx: &mut Context<Self>) {
        let editor_id = self.documents[index].editor.entity_id();
        self.documents[index]._autosave_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(index) = this
                    .documents
                    .iter()
                    .position(|doc| doc.editor.entity_id() == editor_id)
                {
                    this.start_save(index, cx);
                }
            });
        }));
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.active {
            self.start_save(index, cx);
        }
    }

    fn start_save(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.repairing_links || !self.link_moves.is_empty() { return; }
        let doc = &mut self.documents[index];
        if !doc.dirty || doc.saving {
            return;
        }
        let Some(path) = doc.path.clone() else {
            return;
        };
        let source = Arc::new(doc.editor.read(cx).value().to_string());
        let expected = doc.saved.clone();
        let revision = doc.revision;
        let editor_id = doc.editor.entity_id();
        doc.saving = true;
        let written = source.clone();
        let task = cx
            .background_executor()
            .spawn(async move { files::save(&path, &expected, &written) });
        // A write in progress is never cancelled by another keystroke. Newer
        // revisions queue behind it so the next conflict check sees our last save.
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(index) = this
                    .documents
                    .iter()
                    .position(|doc| doc.editor.entity_id() == editor_id)
                else {
                    return;
                };
                let doc = &mut this.documents[index];
                doc.saving = false;
                match result {
                    Ok(()) => {
                        doc.saved = source;
                        doc.dirty = doc.revision != revision;
                        if doc.dirty {
                            this.schedule_save(index, cx);
                        } else if doc.close_after_save {
                            this.remove_document(index, cx);
                        }
                        this.message("", false, cx);
                        if let Some(target) = this.closing
                            && this.documents.iter().all(|d| !d.dirty && !d.saving)
                        {
                            this.finish_close(target, cx);
                        }
                    }
                    Err(error) => {
                        doc.close_after_save = false;
                        this.closing = None;
                        this.message(format!("Auto-save failed: {error}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Close this window, or take part in quitting the app: flush every
    /// pending edit first, and ask only when auto-save has already failed.
    fn request_close(&mut self, target: CloseTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing.is_some() {
            return;
        }
        if self.repairing_links || !self.link_moves.is_empty() {
            self.closing = Some(target);
            return;
        }
        if !self.documents.iter().any(|d| d.dirty(cx)) {
            self.finish_close(target, cx);
            return;
        }
        if !self.error {
            self.closing = Some(target);
            for index in 0..self.documents.len() {
                self.start_save(index, cx);
            }
            return;
        }
        self.closing = Some(target);
        let (detail, discard) = match target {
            CloseTarget::Window => (
                "Automatic saving failed. Keep editing to preserve your changes, or discard them and close the window.",
                "Discard and Close",
            ),
            CloseTarget::App => (
                "Automatic saving failed. Keep editing to preserve your changes, or discard and quit.",
                "Discard and Quit",
            ),
        };
        let receiver = window.prompt(
            PromptLevel::Warning,
            "You have unsaved changes",
            Some(detail),
            &["Keep Editing", discard],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = receiver.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.closing = None;
                if answer == Ok(1) {
                    match target {
                        CloseTarget::Window => this.remove_window(cx),
                        CloseTarget::App => cx.quit(),
                    }
                }
            });
        })
        .detach();
    }

    fn finish_close(&mut self, target: CloseTarget, cx: &mut Context<Self>) {
        self.closing = None;
        match target {
            CloseTarget::Window => self.remove_window(cx),
            CloseTarget::App => cx.defer(quit_when_saved),
        }
    }

    fn remove_window(&mut self, cx: &mut Context<Self>) {
        let handle = self.window_handle;
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }

    fn tree_sort_button(&self, cx: &Context<Self>) -> AnyElement {
        use files::{SortBy, TreeSort};
        let sort = self.tree_sort;
        let weak = cx.entity().downgrade();
        let icon = if sort.descending { IconName::SortDescending } else { IconName::SortAscending };
        ui::icon_button("tree-sort", icon, "Sort")
            .xsmall()
            .debug_selector(|| "sidebar-sort".into())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let option = |label: &'static str, checked, next: TreeSort| {
                    let weak = weak.clone();
                    // Mirror the checkmark and its gap on the right of each label.
                    PopupMenuItem::element(move |_, _| div().pr_4().whitespace_nowrap().child(label))
                        .accessibility_label(label)
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                if this.tree_sort != next {
                                    this.tree_sort = next;
                                    this.reload_tree(cx);
                                    cx.notify();
                                }
                            });
                        })
                };
                for (label, by) in [
                    ("Title", SortBy::Title),
                    ("Date Created", SortBy::Created),
                    ("Date Modified", SortBy::Modified),
                ] {
                    menu = menu.item(option(label, sort.by == by, TreeSort { by, ..sort }));
                }
                menu.separator()
                    .item(option("Ascending", !sort.descending, TreeSort { descending: false, ..sort }))
                    .item(option("Descending", sort.descending, TreeSort { descending: true, ..sort }))
                    .separator()
                    .item(option("Folders First", sort.folders_first, TreeSort { folders_first: !sort.folders_first, ..sort }))
            })
            .into_any_element()
    }

    fn tree_menu(
        weak: WeakEntity<Self>, menu_path: PathBuf, directory: bool, renaming: bool,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + Clone {
        move |mut menu, _, cx| {
            if renaming { return menu; }
            // Both menu triggers select the row without opening it.
            let _ = weak.update(cx, |this, cx| {
                if this.selected.as_ref() != Some(&menu_path)
                    && !(this.marked.len() > 1 && this.marked.contains(&menu_path))
                {
                    this.marked.clear();
                    this.selected = Some(menu_path.clone());
                    cx.notify();
                }
            });
            if directory {
                for (label, icon, folder) in [
                    ("New Document", IconName::File, false),
                    ("New Folder", IconName::Folder, true),
                ] {
                    let weak = weak.clone();
                    let dir = menu_path.clone();
                    menu = menu.item(PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| this.start_naming_in(dir.clone(), folder, window, cx));
                    }));
                }
                menu = menu.item(PopupMenuItem::separator());
            }
            let reveal = if cfg!(target_os = "macos") {
                "Show in Finder"
            } else {
                "Show in File Explorer"
            };
            menu.item(
                PopupMenuItem::new(reveal)
                    .icon(IconName::FolderOpen)
                    .on_click({
                        let path = menu_path.clone();
                        move |_, _, cx| cx.reveal_path(&path)
                    }),
            )
            // As in Finder: everyday actions together, one
            // separator setting off the destructive one.
            .item(
                PopupMenuItem::new("Rename")
                    .icon(IconName::Pencil)
                    .on_click({
                        let weak = weak.clone();
                        let path = menu_path.clone();
                        move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.start_rename(path.clone(), window, cx)
                            });
                        }
                    }),
            )
            .item(PopupMenuItem::separator())
            .item(
                PopupMenuItem::new("Delete")
                    .icon(IconName::Trash)
                    .on_click({
                        let weak = weak.clone();
                        let path = menu_path.clone();
                        move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.delete_entries(this.selection_with(&path), window, cx)
                            });
                        }
                    }),
            )
        }
    }

    fn tree_rows(&self, path: &PathBuf, depth: usize, rows: &mut Vec<TreeRow>) {
        let entries = self.folders.get(path).map(AsRef::as_ref).unwrap_or_default();
        // A new entry is named in place, at the top of the folder it goes in.
        if let Some(NewEntry { dir, folder }) = &self.naming
            && dir == path
        {
            rows.push(TreeRow {
                entry: files::Entry {
                    path: dir.join(".enso-new-entry"),
                    directory: *folder,
                    date: None,
                },
                depth,
                pending: true,
            });
        }
        for entry in entries {
            rows.push(TreeRow {
                entry: entry.clone(),
                depth,
                pending: false,
            });
            if entry.directory && self.expanded.contains(&entry.path) {
                self.tree_rows(&entry.path, depth + 1, rows);
            }
        }
    }
}

impl Render for Enso {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.wiki_frame(window, cx);
        self.save_session(cx);
        // The first click's file load may finish after the second starts renaming.
        if std::mem::take(&mut self.refocus) && self.renaming.is_none() && self.naming.is_none() {
            let focus = self
                .active
                .filter(|index| self.mode != Mode::Read || !self.documents[*index].markdown)
                .map(|index| self.documents[index].editor.focus_handle(cx))
                .unwrap_or_else(|| self.focus.clone());
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        let mut rows = Vec::new();
        if let Some(root) = &self.root {
            self.tree_rows(root, 0, &mut rows);
            if self.naming.is_some() && let Some(index) = rows.iter().position(|row| row.pending) {
                self.tree_scroll.scroll_to_item(index);
            }
        }
        let theme = cx.theme().clone();
        let backdrop = backdrop_visible(window, cx);
        let motion = theme.motion_tokens();
        self.focus_frame(window, cx);
        let focusing = self.focus_mode;
        let sidebar_reveal = transition(
            "sidebar-reveal",
            if self.sidebar_open && !focusing { 1.0_f32 } else { 0.0_f32 },
            Transition::new(motion.duration_normal).easing(motion.easing_move.clone()),
            window,
            cx,
        )
        .clamp(0., 1.);
        let sidebar_width = self.sidebar_width;

        let active_path = self.active.and_then(|i| self.documents[i].path.clone());
        // Find belongs to the reading view of the tab it was opened in.
        let active_id = self.active.map(|i| self.documents[i].editor.entity_id());
        if let Some(find) = self.page_find.take_if(|f| self.mode == Mode::Edit || Some(f.editor_id) != active_id) {
            if let Some(doc) = self.documents.iter().find(|d| d.editor.entity_id() == find.editor_id) {
                match &doc.large_reader {
                    Some(reader) => reader.update(cx, |reader, cx| reader.clear_highlight(cx)),
                    None => doc.preview.update(cx, |view, cx| view.clear_range_highlights(cx)),
                }
            }
        }
        if active_path != self.followed_path {
            self.followed_path = active_path.clone();
            if let Some(path) = &active_path {
                self.selected = Some(path.clone());
                self.marked.clear();
                self.reveal_in_tree(path, cx);
            }
        }
        let markdown = self.active.is_none_or(|i| self.documents[i].markdown);
        let mode = if markdown { self.mode } else { Mode::Edit };
        let active_doc = self.active.map(|i| self.documents[i].editor.entity_id());
        if active_doc != self.warmed_doc {
            self.warmed_doc = active_doc;
            self.warm_documents(cx);
        }
        self.run_pending_jump(window, cx);
        // A drag ended (dropped, or let go elsewhere): no drop target is shown.
        if !cx.has_active_drag() {
            self.dragging_tab = None;
            self.tab_drop = None;
            self.tree_drop = None;
        }
        // Bring a newly active tab into view, once, so scrolling away stays put.
        // From the last frame's layout (tab bounds there exclude the scroll
        // offset); a tab not laid out yet is revealed on the next frame.
        let active_tab = self.active.map(|i| self.documents[i].editor.entity_id());
        if active_tab != self.scrolled_to_tab {
            match self.active.and_then(|i| self.tab_scroll.bounds_for_item(i)) {
                Some(tab) => {
                    self.scrolled_to_tab = active_tab;
                    let view = self.tab_scroll.bounds();
                    let mut offset = self.tab_scroll.offset();
                    if tab.left() + offset.x < view.left() {
                        offset.x = view.left() - tab.left();
                    } else if tab.right() + offset.x > view.right() {
                        offset.x = view.right() - tab.right();
                    }
                    offset.x = offset.x.clamp(-self.tab_scroll.max_offset().x, px(0.));
                    self.tab_scroll.set_offset(offset);
                }
                None if active_tab.is_some() => window.request_animation_frame(),
                None => self.scrolled_to_tab = None,
            }
        }
        // Scrolls sideways (wheel or trackpad) once tabs overflow; no scrollbar.
        let mut tabs = h_flex()
            .id("tabs")
            .track_scroll(&self.tab_scroll)
            .gap_1()
            .h_full()
            .items_center()
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<DraggedTab>, _, cx| {
                let slot = event.bounds.contains(&event.event.position)
                    .then(|| this.tab_insertion_slot(event.event.position.x));
                if this.tab_drop != slot {
                    this.tab_drop = slot;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, tab: &DraggedTab, window, cx| {
                let slot = this.tab_insertion_slot(window.mouse_position().x);
                // Removing the source shifts every later insertion boundary left.
                let to = if slot > tab.from { slot - 1 } else { slot };
                this.tab_drop = None;
                this.move_tab(tab.from, to, cx);
            }));
        for (i, document) in self.documents.iter().enumerate() {
            let editor_id = document.editor.entity_id();
            let hovered = self.hovered_tab == Some(editor_id);
            let motion = theme.motion_tokens();
            let reveal = transition(
                ElementId::from(("tab-close-reveal", editor_id)),
                if hovered { 1.0_f32 } else { 0.0_f32 },
                Transition::new(motion.duration_fast).easing(motion.easing_move.clone()),
                window,
                cx,
            )
            .clamp(0., 1.);

            let active = self.active == Some(i);
            // One pill: name and close button share the hover and active fill.
            // The wrapper keeps a press on a tab from starting a title-bar
            // window drag (after the tab's own handlers have seen it).
            tabs = tabs.child(div().flex_shrink_0().on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation()
            }).child(
                h_flex()
                    .id(("file-tab", editor_id))
                    .debug_selector(move || format!("file-tab-{i}"))
                    .flex_shrink_0()
                    .h(px(28.))
                    .pl_2p5()
                    .pr_1()
                    .gap_0p5()
                    .items_center()
                    .rounded_md()
                    .cursor_pointer()
                    .text_sm()
                    .on_hover(cx.listener(move |this, hovered, _, cx| {
                        let next = if *hovered {
                            Some(editor_id)
                        } else if this.hovered_tab == Some(editor_id) {
                            None
                        } else {
                            this.hovered_tab
                        };
                        if this.hovered_tab != next {
                            this.hovered_tab = next;
                            cx.notify();
                        }
                    }))
                    // The whole strip handles drops, including between pills.
                    // Each tab only starts the drag and draws its insertion line.
                    .relative()
                    .on_drag(DraggedTab { from: i, title: document.title().into() }, {
                        let weak = cx.entity().downgrade();
                        move |tab, _, _, cx| {
                            let _ = weak.update(cx, |this, _| this.dragging_tab = Some(tab.from));
                            cx.new(|_| tab.clone())
                        }
                    })
                    .when(self.dragging_tab == Some(i), |tab| tab.opacity(0.4))
                    .child({
                        let slot = self.tab_drop;
                        let after = slot == Some(self.documents.len());
                        let shown = (slot == Some(i) || (after && i + 1 == self.documents.len()))
                            && self.dragging_tab.is_some_and(|from| {
                                slot != Some(from) && slot != Some(from + 1)
                            });
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .map(|slot| if after { slot.right(px(-3.)) } else { slot.left(px(-3.)) })
                            .child(ui::drop_line(("tab-drop", editor_id), shown, window, cx))
                    })
                    .when(active, |tab| tab.bg(theme.secondary))
                    .when(!active, |tab| {
                        tab.text_color(theme.muted_foreground)
                            .hover(|tab| tab.bg(theme.secondary.opacity(0.6)))
                    })
                    // Long names end in "…" at a fixed width; the full name is in
                    // the tooltip, and the unsaved dot stays outside the cut.
                    // A locked note says so on its tab.
                    .when(document.locked, |tab| {
                        tab.child(Icon::new(IconName::Lock).size_3().mr_1().text_color(theme.muted_foreground))
                    })
                    .when(document.pinned, |tab| {
                        tab.child(Icon::new(IconName::Pin).size_3().mr_1().text_color(theme.muted_foreground))
                    })
                    .child(
                        div()
                            .max_w(px(TAB_TITLE_WIDTH))
                            .min_w_0()
                            .truncate()
                            .child(document.title()),
                    )
                    .when(document.dirty(cx), |tab| tab.child("•"))
                    .tooltip({
                        let title = document.title();
                        move |window, cx| Tooltip::new(title.clone()).build(window, cx)
                    })
                    // Built only while shown: a hidden button per tab made every
                    // frame cost more with each open file.
                    .when(!document.pinned && reveal > 0.001, |tab| tab.child(
                        h_flex()
                            .w(px(20. * reveal))
                            .h(px(20.))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child(
                                ui::icon_button(("close-tab", editor_id), IconName::X, "Close file")
                                    .xsmall()
                                    .accessibility_label(format!("Close {}", document.title()))
                                    .w(px(20.))
                                    .h(px(20.))
                                    .flex_shrink_0()
                                    .opacity(reveal)
                                    .disabled(!hovered)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        // Not also a click on the tab around it.
                                        cx.stop_propagation();
                                        if let Some(index) = this
                                            .documents
                                            .iter()
                                            .position(|doc| doc.editor.entity_id() == editor_id)
                                        {
                                            this.close_document(index, cx);
                                        }
                                    })),
                            ),
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active = this
                            .documents
                            .iter()
                            .position(|doc| doc.editor.entity_id() == editor_id);
                        this.selected = None;
                        cx.notify();
                    }))
                    .context_menu({
                        let weak = cx.entity().downgrade();
                        let pinned = document.pinned;
                        move |menu, _, _| {
                            menu.item(PopupMenuItem::new(if pinned { "Unpin Tab" } else { "Pin Tab" })
                                .icon(if pinned { IconName::PinOff } else { IconName::Pin })
                                .on_click({
                                    let weak = weak.clone();
                                    move |_, _, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            if let Some(index) = this.documents.iter().position(|doc| doc.editor.entity_id() == editor_id) {
                                                this.toggle_tab_pin(index, cx);
                                            }
                                        });
                                    }
                                }))
                        }
                    }),
            ));
        }
        let highlighted = self.selected.clone().or_else(|| active_path.clone());
        // Selected rows: the focus colour while the sidebar has the keyboard
        // (as Finder does), a neutral tint otherwise. Strong enough to read
        // at a glance in both modes, never a solid block.
        let selected_bg = {
            let dark = cx.theme().mode.is_dark();
            if self.focus.is_focused(window) {
                cx.theme().ring.opacity(if dark { 0.30 } else { 0.18 })
            } else {
                cx.theme().foreground.opacity(if dark { 0.11 } else { 0.07 })
            }
        };
        let switcher = {
            let weak = cx.entity().downgrade();
            let recent = workspaces::recent(cx);
            let current_root = self.root.clone();
            let name = self
                .root
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "No workspace".into());
            Popover::new("workspace-switcher")
                // Rows sit close to the edge, like the other menus.
                .p_1()
                .open(self.switcher_open)
                .on_open_change({
                    let weak = weak.clone();
                    move |open, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.switcher_open = *open;
                            cx.notify();
                        });
                    }
                })
                .trigger(
                    Button::new("workspace")
                        .ghost()
                        .small()
                        // Icon, name and caret stay packed to the left; the caret
                        // is always laid out and only fades in, so hovering or
                        // switching never shifts the name.
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    Icon::new(if self.root.is_some() {
                                        IconName::FolderOpen
                                    } else {
                                        IconName::Folder
                                    })
                                    .size_4()
                                    .flex_shrink_0(),
                                )
                                .child(div().min_w_0().truncate().child(name))
                                .child(
                                    Icon::new(IconName::ChevronDown)
                                        .size_3p5()
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground)
                                        .when(!(self.switcher_hovered || self.switcher_open), |icon| {
                                            icon.opacity(0.)
                                        }),
                                ),
                        )
                        .accessibility_label("Switch workspace")
                        .on_hover({
                            let weak = weak.clone();
                            move |hovered, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if this.switcher_hovered != *hovered {
                                        this.switcher_hovered = *hovered;
                                        cx.notify();
                                    }
                                });
                            }
                        }),
                )
                .content(move |_, _, cx| {
                    let theme = cx.theme().clone();
                    let muted = theme.muted_foreground;
                    let item = |id: ElementId| {
                        h_flex()
                            .id(id)
                            .h(px(28.))
                            .px_2()
                            .gap_1p5()
                            .items_center()
                            .rounded_md()
                            .cursor_pointer()
                            .text_sm()
                            .hover(|row| row.bg(theme.secondary.opacity(0.6)))
                    };
                    v_flex()
                        .w(px(240.))
                        .children(recent.iter().enumerate().map(|(i, recent)| {
                            let path = recent.path.clone();
                            let current = current_root.as_ref() == Some(&recent.path);
                            let exists = recent.exists();
                            let weak = weak.clone();
                            item(("workspace", i).into())
                                .when(!exists, |row| row.opacity(0.55))
                                .child(
                                    Icon::new(if current {
                                        IconName::Check
                                    } else {
                                        IconName::Folder
                                    })
                                    .size_3p5()
                                    .flex_shrink_0()
                                    .text_color(muted),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .when(current, |d| d.font_weight(FontWeight::MEDIUM))
                                        .child(recent.name()),
                                )
                                .when(!exists, |row| {
                                    row.child(div().text_xs().text_color(muted).child("Missing"))
                                })
                                .when(exists, |row| {
                                    let group = SharedString::from(format!("workspace-row-{i}"));
                                    let reveal = if cfg!(target_os = "macos") {
                                        "Show in Finder"
                                    } else {
                                        "Show in File Explorer"
                                    };
                                    let reveal_path = recent.path.clone();
                                    let reveal_weak = weak.clone();
                                    let open_path = recent.path.clone();
                                    let open_weak = weak.clone();
                                    row.group(group.clone()).child(
                                        // Only shown on the row under the pointer.
                                        h_flex()
                                            .flex_shrink_0()
                                            .opacity(0.)
                                            .group_hover(group, |s| s.opacity(1.))
                                            .child(
                                                ui::icon_button(("reveal-workspace", i), IconName::FolderOpen, reveal)
                                                    .xsmall()
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        cx.reveal_path(&reveal_path);
                                                        let _ = reveal_weak.update(cx, |this, cx| {
                                                            this.switcher_open = false;
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                            // The current workspace is already in this window.
                                            .when(!current, |buttons| {
                                                buttons.child(
                                                    ui::icon_button(("window-workspace", i), IconName::ExternalLink, "Open in new window")
                                                        .xsmall()
                                                        .on_click(move |_, window, cx| {
                                                            cx.stop_propagation();
                                                            let path = open_path.clone();
                                                            let _ = open_weak.update(cx, |this, cx| {
                                                                this.switch_workspace(
                                                                    path, true, window, cx,
                                                                )
                                                            });
                                                        }),
                                                )
                                            }),
                                    )
                                })
                                .when(!exists, |row| {
                                    let path = recent.path.clone();
                                    row.child(
                                        ui::icon_button(("forget-workspace", i), IconName::X, "Remove from list")
                                            .xsmall()
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                workspaces::forget(&path, cx);
                                            }),
                                    )
                                })
                                .on_click(move |event: &ClickEvent, window, cx| {
                                    let modifiers = event.modifiers();
                                    let new_window = modifiers.control || modifiers.platform;
                                    let path = path.clone();
                                    let _ = weak.update(cx, |this, cx| {
                                        this.switch_workspace(path, new_window, window, cx)
                                    });
                                })
                        }))
                        .child(div().mx_1().my_1().h(px(1.)).bg(theme.border))
                        .child({
                            let weak = weak.clone();
                            item("workspace-open".into())
                                .child(
                                    Icon::new(IconName::Plus)
                                        .size_3p5()
                                        .flex_shrink_0()
                                        .text_color(muted),
                                )
                                .child("Open New Workspace…")
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.switcher_open = false;
                                        this.pick(true, window, cx);
                                    });
                                })
                        })
                })
        };
        let sidebar = v_flex()
            .w_full()
            .h_full()
            .flex_shrink_0()
            // Over a system backdrop the native sidebar material (tinted by the
            // desktop) shows through. Dark mode lets far more of the wallpaper
            // through, so only there it gets a veil of the sidebar color.
            .when(!backdrop, |sidebar| sidebar.bg(theme.sidebar))
            .when(backdrop && theme.mode.is_dark(), |sidebar| {
                sidebar.bg(theme.sidebar.opacity(0.6))
            })
            .border_r_1()
            .border_color(theme.border)
            // The title bar floats over the top of the sidebar; this
            // keeps the sidebar's own content below it.
            .when(CUSTOM_TITLEBAR, |sidebar| {
                sidebar.child(div().h(px(TITLEBAR_HEIGHT)).flex_shrink_0())
            })
            .child(
                h_flex()
                    .pl_2()
                    // Same right inset as the tree below, so the buttons end
                    // where a row's highlight does.
                    .pr_2()
                    .pt_4()
                    .pb_2()
                    .gap_2()
                    .justify_between()
                    .items_center()
                    .child(h_flex().flex_1().min_w_0().child(switcher))
                    .child(
                        h_flex()
                            .gap_1()
                            // Without a workspace there is nothing to refresh or
                            // add to: the one action is choosing a folder.
                            .when(self.root.is_none(), |row| {
                                row.child(
                                    ui::icon_button("open-workspace", IconName::Plus, "Open new workspace")
                                        .xsmall()
                                        .on_click(
                                            cx.listener(|this, _, w, cx| this.pick(true, w, cx)),
                                        ),
                                )
                            })
                            .when(self.root.is_some(), |row| {
                                row.child(
                                    ui::icon_button("refresh", IconName::RefreshCw, "Refresh folder")
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| this.reload_tree(cx))),
                                )
                                .child(self.tree_sort_button(cx))
                                .child(
                                    ui::icon_button("new", IconName::Plus, "New Document")
                                        .xsmall()
                                        .on_click(
                                            cx.listener(|this, _, w, cx| this.new_file(w, cx)),
                                        ),
                                )
                            }),
                    ),
            )
            .child(
                v_flex()
                    .id("files")
                    .track_scroll(&self.tree_scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    // Below the rows, a drop lands in the workspace itself.
                    .when_some(self.root.clone(), |list, root| {
                        let entry_root = root.clone();
                        let paths_root = root.clone();
                        let drop_entry_root = root.clone();
                        let drop_paths_root = root.clone();
                        list.on_drag_move(cx.listener(move |this, e: &DragMoveEvent<DraggedEntry>, _, cx| {
                            if this.tree_drop_point != Some(e.event.position) {
                                this.hover_tree_drop(e.bounds, e.event.position, entry_root.clone(), cx);
                            }
                        }))
                        .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                            if this.tree_drop_point != Some(e.event.position) {
                                this.hover_tree_drop(e.bounds, e.event.position, paths_root.clone(), cx);
                            }
                        }))
                        .on_drop(cx.listener(move |this, e: &DraggedEntry, _, cx| {
                            this.move_entries(e.paths.clone(), drop_entry_root.clone(), cx)
                        }))
                        .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                            this.copy_into_folder(paths.paths().to_vec(), drop_paths_root.clone(), cx)
                        }))
                        .when(self.tree_drop.as_ref() == Some(&root), |list| {
                            list.bg(theme.ring.opacity(0.06))
                        })
                    })
                    .children(rows.into_iter().enumerate().map(|(i, row)| {
                        let TreeRow { entry, depth, pending } = row;
                        let path = entry.path.clone();
                        let expanded = self.expanded.contains(&path);
                        let active = highlighted.as_ref() == Some(&path)
                            || (self.marked.len() > 1 && self.marked.contains(&path));
                        // Cut, waiting to be pasted somewhere.
                        let cut = self.copied_files.as_ref().is_some_and(|c| c.cut && c.paths.contains(&path));
                        let label = files::tree_label(&path, entry.directory);
                        let indent = px(TREE_INDENT * depth as f32);
                        let renaming = pending || self.renaming.as_ref() == Some(&path);
                        let menu = Self::tree_menu(cx.entity().downgrade(), path.clone(), entry.directory, renaming);
                        let name_input = if pending {
                            self.filename.clone()
                        } else {
                            self.rename_input.clone()
                        };
                        let muted = theme.muted_foreground;
                        // A drop on a folder lands in it; on a file, beside it.
                        let drop_dir = if entry.directory {
                            path.clone()
                        } else {
                            path.parent().map(PathBuf::from).unwrap_or_else(|| path.clone())
                        };
                        let drop_target = entry.directory && self.tree_drop.as_ref() == Some(&path);
                        h_flex()
                            .id(("file", i))
                            .relative()
                            .when(!renaming, |row| {
                                row.on_drag(
                                    DraggedEntry {
                                        path: path.clone(),
                                        directory: entry.directory,
                                        paths: self.selection_with(&path),
                                    },
                                    |entry, _, _, cx| cx.new(|_| entry.clone()),
                                )
                            })
                            .on_drag_move(cx.listener({
                                let dir = drop_dir.clone();
                                move |this, e: &DragMoveEvent<DraggedEntry>, _, cx| {
                                    this.hover_tree_drop(e.bounds, e.event.position, dir.clone(), cx)
                                }
                            }))
                            .on_drag_move(cx.listener({
                                let dir = drop_dir.clone();
                                move |this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                                    this.hover_tree_drop(e.bounds, e.event.position, dir.clone(), cx)
                                }
                            }))
                            .on_drop(cx.listener({
                                let dir = drop_dir.clone();
                                move |this, e: &DraggedEntry, _, cx| {
                                    this.move_entries(e.paths.clone(), dir.clone(), cx)
                                }
                            }))
                            .on_drop(cx.listener({
                                let dir = drop_dir.clone();
                                move |this, paths: &ExternalPaths, _, cx| {
                                    this.copy_into_folder(paths.paths().to_vec(), dir.clone(), cx)
                                }
                            }))
                            .when(drop_target, |row| row.bg(theme.ring.opacity(0.12)))
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left_0()
                                    .child(ui::drop_line(("tree-drop", i), drop_target, window, cx)),
                            )
                            .h(px(TREE_ROW_HEIGHT))
                            .w_full()
                            .pl(indent + px(8.))
                            .pr_1()
                            .items_center()
                            .rounded_md()
                            .cursor_pointer()
                            .text_sm()
                            .when(active, |row| row.font_weight(FontWeight::MEDIUM))
                            .when(cut, |row| row.opacity(0.5))
                            .when(!active && !renaming, |row| row.text_color(muted))
                            .group("tree-row")
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(indent)
                                    .right_0()
                                    .rounded_md()
                                    .when(active || renaming, |fill| fill.bg(selected_bg))
                                    .when(!active && !renaming, |fill| {
                                        fill.group_hover("tree-row", |fill| {
                                            fill.bg(theme.foreground.opacity(0.05))
                                        })
                                    }),
                            )
                            .child(if entry.directory {
                                div().debug_selector(|| "sidebar-folder-icon".into()).w(px(16.)).h(px(16.)).flex_shrink_0().mr_1p5()
                                    .child(Icon::new(if expanded { IconName::FolderOpen } else { IconName::Folder }).size_4().text_color(muted)).into_any_element()
                            } else if pending || renaming {
                                Icon::new(IconName::File).size_4().flex_shrink_0().mr_1p5().text_color(muted).into_any_element()
                            } else {
                                div().flex_shrink_0().w(px(16.)).h(px(24.)).mr_1p5().child(div().relative().left(px(-4.)).w(px(24.)).h(px(24.)).child(self.file_icon_button(&path, cx))).into_any_element()
                            })
                            .when(!renaming, |row| {
                                row.child(
                                    div()
                                        .id(("file-name", i))
                                        .debug_selector(move || if entry.directory { "sidebar-folder-name".into() } else { "sidebar-file-name".into() })
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(label),
                                )
                            })
                            .when(!renaming, |row| {
                                row.child(
                                    div()
                                        .id(("tree-menu-trigger", i))
                                        .debug_selector(move || if entry.directory { "sidebar-folder-menu".into() } else { "sidebar-file-menu".into() })
                                        .flex_shrink_0()
                                        .on_click(|_, _, cx| cx.stop_propagation())
                                        .child(
                                            ui::icon_button(("tree-menu", i), IconName::Ellipsis, "More actions")
                                                .xsmall()
                                                .opacity(0.)
                                                .group_hover("tree-row", |s| s.opacity(1.))
                                                .dropdown_menu_with_anchor(Anchor::TopRight, menu.clone()),
                                        ),
                                )
                            })
                            .when(renaming, |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        // Keep presses in the field from opening the row.
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        // The input emits PressEnter and bubbles Enter. Consume
                                        // it here so the platform cannot replace a selected default.
                                        .on_action(|_: &gpui_kit::component::input::Enter, _, cx| cx.stop_propagation())
                                        .capture_key_down(cx.listener(
                                            move |this, event: &KeyDownEvent, window, cx| {
                                                if event.keystroke.key == "escape" {
                                                    cx.stop_propagation();
                                                    if pending {
                                                        this.cancel_naming(window, cx);
                                                    } else {
                                                        this.cancel_rename(window, cx);
                                                    }
                                                }
                                            },
                                        ))
                                        // Borderless and unpadded, so the name is
                                        // edited where it sits on the row.
                                        .child(
                                            Input::new(&name_input)
                                                .xsmall()
                                                .appearance(false)
                                                .px_0()
                                                .py_0()
                                                .text_sm(),
                                        ),
                                )
                            })
                            .when(active, |row| row.text_color(theme.foreground))
                            .on_click(cx.listener(move |this, event: &ClickEvent, w, cx| {
                                if renaming {
                                    return;
                                }
                                let modifiers = event.modifiers();
                                // Folder clicks always toggle. A second plain file click edits its name.
                                if !entry.directory && event.click_count() >= 2 {
                                    if event.click_count() == 2 && modifiers == Modifiers::none() {
                                        this.start_rename(path.clone(), w, cx);
                                    }
                                    return;
                                }
                                // The tree takes focus, so Rename and Delete
                                // shortcuts act on the row just clicked.
                                if this.pick_row(&path, modifiers.shift, modifiers.secondary(cx)) {
                                    this.focus.focus(w, cx);
                                    cx.notify();
                                    return;
                                }
                                this.marked.clear();
                                this.selected = Some(path.clone());
                                this.focus.focus(w, cx);
                                if entry.directory {
                                    if !this.expanded.remove(&path) {
                                        this.expanded.insert(path.clone());
                                        this.load_folder(path.clone(), cx);
                                    }
                                    cx.notify();
                                } else {
                                    this.open_path(path.clone(), w, cx);
                                }
                            }))
                            .context_menu(menu)
                    }))
                    // The space below the rows: a click there selects nothing,
                    // so a paste or a new file goes in the workspace itself.
                    .child(
                        div()
                            .id("tree-blank")
                            .flex_grow(1.)
                            .min_h(px(TREE_ROW_HEIGHT))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.selected = None;
                                this.marked.clear();
                                this.focus.focus(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex().px_3().py_3().child(
                    ui::icon_button("settings", IconName::Settings, "Settings")
                        .small()
                        .on_click(|_, _, cx| settings::open(cx)),
                ),
            );

        let drop_tint = theme.ring.opacity(0.04);
        let mut body = h_flex()
            .id("document-body")
            .flex_1()
            .min_h_0()
            .w_full()
            // Files from Finder: images go into the note, text files open.
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop_tint))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.drop_files(paths.paths().to_vec(), window, cx)
            }));
        if let Some(i) = self.active {
            let document = &self.documents[i];
            let mut editor_pane = None;
            let mut reading_pane = None;
            if mode != Mode::Read {
                editor_pane = Some(
                    div()
                        .id(("editor-pane", document.editor.entity_id()))
                        .when(document.markdown, |pane| {
                            markdown_commands(pane, &document.editor, document.locked)
                        })
                        .overflow_hidden()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .border_r_1()
                        .border_color(theme.border)
                        .child(
                            Editor::new(&document.editor)
                                .bordered(false)
                                // Locked: readable and selectable, not changeable.
                                .readonly(document.locked)
                                .size_full()
                                .font_family(theme.mono_font_family.clone())
                                .text_sm()
                                .when(document.markdown, |editor_view| {
                                    let editor = document.editor.clone();
                                    let checker = document.spellcheck.clone();
                                    editor_view.context_menu(move |menu, _, cx| {
                                        spellcheck::context_menu(menu, &editor, checker.as_ref(), cx)
                                    })
                                })
                                .on_paste({
                                    let weak = cx.entity().downgrade();
                                    let editor = document.editor.clone();
                                    let markdown = document.markdown;
                                    move |item, window, cx| {
                                        // A web address pasted over selected words links them.
                                        if markdown && link_pasted_url(&editor, item, window, cx) {
                                            return true;
                                        }
                                        // Text pastes as usual. Image data (a screenshot)
                                        // or image files (copied in Finder) are saved into
                                        // the workspace and linked instead.
                                        let mut images = Vec::new();
                                        for entry in item.entries() {
                                            match entry {
                                                ClipboardEntry::Image(image) => {
                                                    images.push(PastedImage::Data(image.clone()))
                                                }
                                                ClipboardEntry::ExternalPaths(paths) => images.extend(
                                                    paths
                                                        .paths()
                                                        .iter()
                                                        .filter(|p| files::is_image(p))
                                                        .cloned()
                                                        .map(PastedImage::File),
                                                ),
                                                _ => {}
                                            }
                                        }
                                        if images.is_empty() {
                                            return false;
                                        }
                                        let editor = editor.clone();
                                        let _ = weak.update(cx, |this, cx| {
                                            this.paste_images(images, editor, window, cx)
                                        });
                                        true
                                    }
                                }),
                        )
                        .into_any_element(),
                );
            }
            if mode != Mode::Edit {
                if let Some(live) = document.live.as_ref() {
                    // The page, edited where it stands.
                    reading_pane = Some(
                        div()
                            .id(("preview-pane", document.editor.entity_id()))
                            .overflow_hidden()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(live.clone())
                            .into_any_element(),
                    );
                } else if let Some(reader) = &document.large_reader {
                    let owner = cx.entity().downgrade();
                    reader.update(cx, |reader, _| reader.set_controls(owner, document.editor.entity_id(), mode == Mode::Split));
                    reading_pane = Some(
                        div()
                            .id(("preview-pane", document.editor.entity_id()))
                            .overflow_hidden()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(reader.clone())
                            .into_any_element(),
                    );
                } else {
                    let base = document
                        .path
                        .as_ref()
                        .and_then(|p| p.parent())
                        .map(PathBuf::from);
                    let link_owner = cx.entity().downgrade();
                    let editor_id = document.editor.entity_id();
                    reading_pane = Some(
                        div()
                            .id(("preview-pane", document.editor.entity_id()))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            // A click in the reader moves the editor there too,
                            // as the editor's caret moves the reader. Seen on
                            // the way down, before the text view handles it.
                            .capture_any_mouse_up(cx.listener(move |_, event: &MouseUpEvent, window, cx| {
                                if event.button == MouseButton::Left {
                                    let position = event.position;
                                    // After the text view has settled its selection.
                                    cx.defer_in(window, move |this, _, cx| this.reader_clicked(editor_id, position, cx));
                                }
                            }))
                            .child(
                                div().size_full().child(
                                    // Spans the whole pane, like the editor, so its
                                    // scrollbar sits at the pane's right edge. The
                                    // padding is inside the scroll box: text starts
                                    // where the editor's does (Read and Edit swap in
                                    // place) and stops short of the overlaid bar.
                                    rich::decorate(TextView::new(&document.preview), cx.entity().downgrade(), document.editor.entity_id(), base.clone(), 0, 0)
                                        .map(|view| typography::style(view, cx))
                                        .selectable(true)
                                        .scrollable(true)
                                        .size_full()
                                        .pl(px(reader::TEXT_INSET_X))
                                        .pr_4()
                                        .pt(px(reader::TEXT_INSET_Y))
                                        .pb(px(reader::TEXT_INSET_Y))
                                        .image_source(move |uri| {
                                            let source = uri.to_string();
                                            if !source.contains(':') {
                                                if let Some(base) = &base {
                                                    return ImageSource::from(base.join(links::decode(&source)));
                                                }
                                            }
                                            ImageSource::from(uri.clone())
                                        })
                                        .on_link_click(move |url, event, window, cx| {
                                            if !event.is_right_click() {
                                                let _ = link_owner.update(cx, |app, cx| app.follow_note_link(editor_id, url, window, cx));
                                            }
                                        }),
                                ),
                            )
                            .into_any_element(),
                    );
                }
            }
            // Find, over the reading view it searches.
            if let Some(pane) = reading_pane.take() {
                let finding = self.page_find.as_ref().is_some_and(|f| f.editor_id == document.editor.entity_id());
                reading_pane = Some(match self.page_find_bar(cx).filter(|_| finding) {
                    Some(bar) => h_flex().relative().flex_1().min_w_0().h_full().child(pane).child(bar).into_any_element(),
                    None => pane,
                });
            }
            // Read and Edit have independent element paths. Only Split owns
            // resizable state, so switching modes never reuses panel zero for
            // a different kind of document view or its cached draw state.
            body = match (editor_pane, reading_pane) {
                (Some(editor), Some(reader)) => {
                    let (first, second) = if settings::reader_first(cx) {
                        (reader, editor)
                    } else {
                        (editor, reader)
                    };
                    body.child(
                        h_resizable(("document-split", document.editor.entity_id()))
                            .with_handle_appearance(std::rc::Rc::new(|handle, window, cx| {
                                Some(split_handle(handle, window, cx))
                            }))
                            .child(
                                resizable_panel()
                                    .size_range(px(180.)..Pixels::MAX)
                                    .child(first),
                            )
                            .child(
                                resizable_panel()
                                    .size_range(px(180.)..Pixels::MAX)
                                    .child(second),
                            ),
                    )
                }
                (Some(editor), None) => body.child(editor),
                (None, Some(reader)) => body.child(reader),
                (None, None) => body,
            };
        } else {
            body = body.child(
                v_flex()
                    .id("empty-workspace")
                    .size_full()
                    .min_w_0()
                    .items_center()
                    .justify_center()
                    .p_6()
                    .gap_5()
                    .child(
                        v_flex()
                            .items_center()
                            .gap_3()
                            .child(brand::logo(104., cx))
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("enso"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Open a file, find a thought, or start something new."),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                ui::secondary_button("start-workspace", "Open Workspace")
                                    .icon(IconName::FolderOpen)
                                    .on_click(cx.listener(|this, _, w, cx| this.pick(true, w, cx))),
                            )
                            .child(
                                ui::secondary_button("start-open", "Open File")
                                    .icon(IconName::File)
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.pick(false, w, cx)),
                                    ),
                            )
                            .child(
                                ui::secondary_button("start-palette", "Command Palette")
                                    .icon(IconName::Search)
                                    .on_click(cx.listener(|this, _, w, cx| this.open_palette(w, cx, true))),
                            ),
                    ),
            );
        }
        // The tab strip and view buttons: in Enso's title bar on macOS and
        // Windows, a bar of the same shape under the native one on Linux.
        let show_document_header = self.active.is_some() && !focusing;
        let document_header = h_flex()
            .h(px(44.))
            // Fills the title bar's width beside the toggle; as a row of the
            // content column (Linux) it keeps its height instead of growing.
            .when(CUSTOM_TITLEBAR, |header| header.flex_1())
            .when(!CUSTOM_TITLEBAR, |header| header.w_full().flex_shrink_0())
            .min_w_0()
            .px_2()
            .gap_2()
            .items_center()
            .when(!CUSTOM_TITLEBAR, |header| {
                header.border_b_1().border_color(theme.border)
            })
            .child(tabs)
            .child(
                h_flex().gap_1().items_center().flex_shrink_0().children(
                    [
                        (Mode::Read, "View", IconName::BookOpen),
                        (Mode::Edit, "Edit", IconName::Pencil),
                        (Mode::Split, "Split", IconName::Columns2),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (value, label, icon))| {
                        ui::icon_button(("mode", i), icon, label)
                            .small()
                            .disabled(!markdown || self.active.is_none())
                            .when(mode == value, |b| b.bg(theme.secondary))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_mode(value, window, cx)
                            }))
                    }),
                )
                // Reading preferences are global, with live size preview.
                .child({
                    let weak = cx.entity().downgrade();
                    div().debug_selector(|| "document-menu-trigger".into()).child(Popover::new("document-menu")
                        .overlay_closable(false)
                        // Compact: the kit's 12px, halved twice; items bring their own.
                        .p_1()
                        .trigger(ui::icon_button("document-menu-button", IconName::Ellipsis, "More")
                            .small().disabled(!markdown || self.active.is_none()))
                        .content(move |_, window, cx| {
                            let controls = window.use_keyed_state("document-reading-controls", cx, |window, cx| {
                                typography::ReadingControls::new(window, cx)
                            });
                            let weak = weak.clone();
                            let popover = cx.entity().downgrade();
                            let theme = cx.theme().clone();
                            let dismiss_controls = controls.clone();
                            let dismiss_popover = popover.clone();
                            let lock_weak = weak.clone();
                            let pin_weak = weak.clone();
                            let pin_popover = popover.clone();
                            let pinned = weak.upgrade().is_some_and(|enso| {
                                let enso = enso.read(cx);
                                enso.active.is_some_and(|i| enso.documents[i].pinned)
                            });
                            let focus_weak = weak.clone();
                            let focus_popover = popover.clone();
                            let focusing = weak.upgrade().is_some_and(|enso| enso.read(cx).focus_mode);
                            let locked = weak.upgrade().is_some_and(|enso| {
                                let enso = enso.read(cx);
                                enso.active.is_some_and(|i| enso.documents[i].locked)
                            });
                            v_flex().debug_selector(|| "document-menu-panel".into()).w(px(240.))
                                // Room under the last row, matching the top.
                                .pb_1()
                                // Select's popup can extend beyond this surface.
                                // Wait for its outside-click handling before
                                // deciding whether the parent should close.
                                .on_mouse_down_out(move |_, window, cx| {
                                    let controls = dismiss_controls.clone();
                                    let popover = dismiss_popover.clone();
                                    window.defer(cx, move |window, cx| {
                                        if !controls.read(cx).font_dropdown_has_focus(window, cx) {
                                            let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                                        }
                                    });
                                })
                                .child(controls)
                                .child(div().h(px(1.)).mx_1().my_1().bg(theme.border))
                                .child(h_flex().id("pin-tab").px_2().h(px(28.)).gap_2()
                                    .items_center().rounded_md().cursor_pointer().text_sm()
                                    .hover(|row| row.bg(theme.secondary))
                                    .child(Icon::new(if pinned { IconName::PinOff } else { IconName::Pin })
                                        .size_4().text_color(theme.muted_foreground))
                                    .child(div().flex_1().child(if pinned { "Unpin Tab" } else { "Pin Tab" }))
                                    .on_click(move |_, window, cx| {
                                        let _ = pin_popover.update(cx, |state, cx| state.dismiss(window, cx));
                                        let _ = pin_weak.update(cx, |this, cx| this.toggle_pin(cx));
                                    }))
                                .child(h_flex().id("focus-mode").px_2().h(px(28.)).gap_2()
                                    .items_center().rounded_md().cursor_pointer().text_sm()
                                    .hover(|row| row.bg(theme.secondary))
                                    .child(Icon::new(IconName::Maximize)
                                        .size_4().text_color(theme.muted_foreground))
                                    .child(div().flex_1().child("Focus Mode"))
                                    .child(gpui_kit::component::switch::Switch::new("focus-mode-switch")
                                        .checked(focusing).small().accessibility_label("Focus Mode"))
                                    .on_click(move |_, window, cx| {
                                        let _ = focus_popover.update(cx, |state, cx| state.dismiss(window, cx));
                                        let _ = focus_weak.update(cx, |this, cx| this.toggle_focus_mode(window, cx));
                                    }))
                                // The switch shows the state; the whole row flips it.
                                .child(h_flex().id("lock-page").px_2().h(px(28.)).gap_2()
                                    .items_center().rounded_md().cursor_pointer().text_sm()
                                    .hover(|row| row.bg(theme.secondary))
                                    .child(Icon::new(if locked { IconName::Lock } else { IconName::LockOpen })
                                        .size_4().text_color(theme.muted_foreground))
                                    .child(div().flex_1().child("Lock Page"))
                                    .child(gpui_kit::component::switch::Switch::new("lock-page-switch")
                                        .checked(locked).small().accessibility_label("Lock Page"))
                                    .on_click(move |_, _, cx| {
                                        let _ = lock_weak.update(cx, |this, cx| this.toggle_lock(cx));
                                    }))
                                // Last, always: the one item that leaves this menu.
                                .child(h_flex().id("export-note").px_2().h(px(28.)).gap_2()
                                    .items_center().rounded_md().cursor_pointer().text_sm()
                                    .hover(|row| row.bg(theme.secondary))
                                    .child(Icon::new(IconName::Share).size_4().text_color(theme.muted_foreground))
                                    .child(div().flex_1().child("Export…"))
                                    .on_click(move |_, window, cx| {
                                        let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                                        let _ = weak.update(cx, |this, cx| this.open_export(window, cx));
                                    }))
                        }))
                }),
            );
        let (custom_titlebar, standard_header) = if CUSTOM_TITLEBAR {
            let toggle_label = if self.sidebar_open {
                "Collapse sidebar"
            } else {
                "Expand sidebar"
            };
            // Keeps the document header lined up with the content column as the
            // sidebar opens, closes and resizes beneath the title bar.
            let toggle_width = 28.;
            let header_offset = (f32::from(sidebar_width) * sidebar_reveal
                - TRAFFIC_LIGHTS_WIDTH
                - toggle_width
                - 8.)
                .max(0.);
            // Transparent and borderless: it floats over the sidebar and the
            // content's own top strip, which draws the only horizontal border.
            let titlebar = TitleBar::new()
                .h(px(TITLEBAR_HEIGHT))
                .bg(gpui_kit::transparent_black())
                .border_color(gpui_kit::transparent_black())
                // Laid out on top of the bar rather than in it, so a full tab
                // strip scrolls within the window instead of widening the bar.
                .child(div().absolute().inset_0().child(
                    h_flex()
                        .size_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .pr_2()
                        .child(
                            // The title bar starts a window move on any press
                            // that then moves; keep presses on the toggle to
                            // itself so a slightly shaky click still toggles.
                            div()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    ui::icon_button("toggle-sidebar", IconName::PanelLeft, toggle_label)
                                        .small()
                                        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                                ),
                        )
                        .child(div().flex_shrink_0().w(px(header_offset)))
                        .when(show_document_header, |bar| bar.child(document_header)),
                ));
            (Some(titlebar.into_any_element()), None)
        } else {
            (None, show_document_header.then(|| document_header.into_any_element()))
        };
        let stats = self
            .active
            .map(|i| self.documents[i].stats.clone())
            .unwrap_or_default();
        let live_edit_off = mode != Mode::Edit && self.active.is_some_and(|i| {
            let doc = &self.documents[i];
            doc.markdown && doc.large_reader.is_some() && doc.live.is_none()
        });
        v_flex()
            .id("enso")
            .key_context(if self.wiki_is_open() { "Enso WikiCompleting" } else { "Enso" })
            .track_focus(&self.focus)
            .relative()
            .size_full()
            // Over a translucent backdrop the window itself stays clear; the
            // content column paints its own opaque background.
            .when(!backdrop, |view| view.bg(theme.background))
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &ConfirmWikiLink, window, cx| this.wiki_accept(window, cx)))
            .on_action(cx.listener(|this, _: &NextWikiLink, _, cx| this.wiki_navigate(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousWikiLink, _, cx| this.wiki_navigate(-1, cx)))
            .on_action(cx.listener(|this, _: &DismissWikiLinks, _, cx| this.wiki_dismiss(cx)))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, w, cx| this.open_palette(w, cx, true)))
            .on_action(cx.listener(|this, _: &SearchEverything, w, cx| this.toggle_content_search(w, cx)))
            .on_action(cx.listener(|this, _: &PasteFiles, w, cx| this.paste_files(w, cx)))
            .on_action(cx.listener(|this, _: &FindInPage, w, cx| this.open_page_find(w, cx)))
            .on_action(cx.listener(|this, _: &ToggleFocusMode, w, cx| this.toggle_focus_mode(w, cx)))
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, _| this.clicked = true))
            .capture_key_down(cx.listener(|this, _: &KeyDownEvent, _, _| this.clicked = false))
            // Escape leaves Focus Mode, once nothing nearer wanted it.
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                if this.focus_mode && event.keystroke.key == "escape" {
                    this.toggle_focus_mode(w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopySelected, w, cx| this.copy_selected(false, w, cx)))
            .on_action(cx.listener(|this, _: &CutSelected, w, cx| this.copy_selected(true, w, cx)))
            .on_action(cx.listener(|this, action: &spellcheck::ReplaceSpelling, w, cx| this.replace_spelling(action, w, cx)))
            .on_action(cx.listener(|this, _: &ExportNote, w, cx| this.open_export(w, cx)))
            .on_action(cx.listener(|this, _: &ToggleLock, _, cx| this.toggle_lock(cx)))
            .on_action(cx.listener(|this, _: &TogglePin, _, cx| this.toggle_pin(cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle_tab(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.cycle_tab(-1, cx)))
            .on_action(cx.listener(|this, _: &CopyRichText, _, cx| {
                let images = this.export_choice.images;
                this.copy_rich_text(images, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSelectionInsertMenu, w, cx| {
                if !this.open_selection_insert_menu(w, cx) { cx.propagate(); }
            }))
            .on_action(cx.listener(|this, _: &OpenInsertMenu, w, cx| {
                if !this.open_insert_menu(w, cx) { cx.propagate(); }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| this.move_media_resize(event,cx)))
            // Finish before a grip, toolbar or split-preview link can consume
            // the release or turn the end of a drag into a click.
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, w, cx| {
                if event.button == MouseButton::Left && this.media_resize.is_some() {
                    this.finish_media_resize(w, cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up_out(MouseButton::Left,cx.listener(|this,_,w,cx|this.finish_media_resize(w,cx)))
            .on_action(cx.listener(|this, _: &OpenFile, w, cx| this.pick(false, w, cx)))
            .on_action(cx.listener(|this, _: &OpenFolder, w, cx| this.pick(true, w, cx)))
            .on_action(cx.listener(|this, _: &NewFile, w, cx| this.new_file(w, cx)))
            .on_action(cx.listener(|this, _: &Save, _, cx| this.save(cx)))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, w, cx| this.reopen_closed_tab(w, cx)))
            // Closes the current tab; with no tabs left, the window, as Cmd-W
            // does in other Mac apps (and quits after the last window).
            .on_action(cx.listener(|this, _: &CloseFile, window, cx| {
                if this.active.is_some() {
                    this.close_current_file(cx);
                } else {
                    this.request_close(CloseTarget::Window, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewFolder, w, cx| this.new_folder(w, cx)))
            // Only handle tree shortcuts when the tree itself has focus.
            .on_action(cx.listener(|this, _: &RenameSelected, w, cx| {
                match this.selected_entry().filter(|_| this.focus.is_focused(w)) {
                    Some(path) => this.start_rename(path, w, cx),
                    None => cx.propagate(),
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteSelected, w, cx| {
                let picked = this.selection();
                if picked.is_empty() || !this.focus.is_focused(w) {
                    cx.propagate();
                } else {
                    this.delete_entries(picked, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(Some(1), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(Some(-1), cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom(None, cx)))
            .on_action(cx.listener(|this, _: &ToggleView, window, cx| {
                let next = if this.mode == Mode::Edit {
                    Mode::Read
                } else {
                    Mode::Edit
                };
                this.set_mode(next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSplit, window, cx| {
                let next = if this.mode == Mode::Split {
                    this.previous_mode
                } else {
                    Mode::Split
                };
                this.set_mode(next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwapSplitSides, _, cx| {
                if this.mode != Mode::Split { return; }
                if let Err(error) = settings::set_reader_first(!settings::reader_first(cx), cx) {
                    this.message(format!("Could not save split order: {error}"), true, cx);
                }
            }))
            .child(
                div().flex_1().min_h_0().w_full().child(
                    h_flex()
                        .id("workspace-panels")
                        .size_full()
                        .on_drag_move(cx.listener(
                            |this, event: &DragMoveEvent<SidebarResize>, _, cx| {
                                if !this.sidebar_open {
                                    return;
                                }
                                // The sidebar starts at the panels' left edge, so the
                                // pointer's offset from it is the new width.
                                let width = (event.event.position.x - event.bounds.left())
                                    .clamp(px(160.), px(480.));
                                if this.sidebar_width != width {
                                    this.sidebar_width = width;
                                    cx.notify();
                                }
                            },
                        ))
                        .child(
                            div()
                                .id("sidebar-viewport")
                                .relative()
                                .h_full()
                                .flex_shrink_0()
                                .w(sidebar_width * sidebar_reveal)
                                .overflow_hidden()
                                .when(sidebar_reveal <= 0.001, |sidebar| sidebar.invisible())
                                .child(div().w(sidebar_width).h_full().child(sidebar))
                                .when(self.sidebar_open && sidebar_reveal >= 0.999, |sidebar| {
                                    sidebar.child(
                                        resize_handle("sidebar-resize", Axis::Horizontal)
                                            .inside(HandleEdge::Trailing)
                                            .on_drag(SidebarResize, |_, _, _, cx| {
                                                cx.new(|_| SidebarResize)
                                            }),
                                    )
                                }),
                        )
                        .child(
                            v_flex()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .bg(content_background(window, cx))
                                // With no tabs the empty workspace extends under
                                // the transparent window controls, without a divider.
                                .when(custom_titlebar.is_some() && self.active.is_some(), |view| {
                                    view.child(
                                        div()
                                            .debug_selector(|| "document-header-spacer".into())
                                            .h(px(TITLEBAR_HEIGHT))
                                            .flex_shrink_0()
                                            .border_b_1()
                                            .border_color(theme.border),
                                    )
                                })
                                .when_some(standard_header, |view, header| view.child(header))
                                .child(if focusing {
                                    // The page alone, in a centred column.
                                    h_flex().flex_1().min_h_0().min_w_0().justify_center().child(
                                        div().h_full().w_full().max_w(px(focus::COLUMN_WIDTH)).child(body.size_full()),
                                    )
                                } else {
                                    h_flex().flex_1().min_h_0().min_w_0().relative().child(self.outline_rail(window,cx)).child(body.h_full().min_w_0())
                                })
                                .when(!focusing && self.active.is_some(), |view| view.child(
                                    // A quiet status pill over the document.
                                    div()
                                        .id("word-count-pill")
                                        .absolute()
                                        .bottom_2()
                                        .right_3()
                                        .h(px(20.))
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .px_2()
                                        .rounded_full()
                                        .bg(theme.background)
                                        .text_size(px(10.))
                                        .line_height(relative(1.))
                                        .text_color(theme.muted_foreground)
                                        .when(live_edit_off, |pill| pill
                                            .child(div().id("live-edit-off")
                                                .child("Live edit is off")
                                                .tooltip(|window, cx| Tooltip::new("This file is too large for live editing. Use Edit or Split mode to edit.").build(window, cx)))
                                            .child("·"))
                                        .child(stats),
                                )),
                        ),
                ),
            )
            .when_some(custom_titlebar, |view, titlebar| {
                view.child(div().absolute().top_0().left_0().right_0().child(titlebar))
            })
            .when_some(self.palette_overlay(window, cx), |view, overlay| view.child(overlay))
            .when_some(self.controls_overlay(window, cx), |view, overlay| view.child(overlay))
            .when_some(self.export_overlay(window, cx), |view, overlay| view.child(overlay))
            .when_some(self.lightbox_overlay(window, cx), |view, overlay| view.child(overlay))
            .when_some(self.wiki_overlay(window, cx), |view, overlay| view.child(overlay))
            .when_some(self.toast_layer(window, cx), |view, layer| view.child(layer))
    }
}

fn bind_view_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f2", RenameSelected, Some("Enso")),
        KeyBinding::new("escape", DismissCommandPalette, Some("CommandPalette > Input")),
        KeyBinding::new("escape", DismissRichControls, Some("RichControls > Input")),
        KeyBinding::new("escape", DismissRichControls, Some("RichControls")),
        KeyBinding::new("escape", DismissExport, Some("ExportDialog")),
        KeyBinding::new("escape", DismissLightbox, Some("Lightbox")),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-shift-t" } else { "ctrl-shift-t" }, ReopenClosedTab, Some("Enso")),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-shift-p" } else { "ctrl-shift-p" }, OpenCommandPalette, Some("Enso")),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-shift-s" } else { "ctrl-shift-s" }, SearchEverything, Some("Enso")),
        // At the window's depth only: in a Markdown editor the same keys are
        // Bold, which its deeper context binds first.
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-b" } else { "ctrl-b" }, ToggleSidebar, Some("Enso")),
        // Only acts while the sidebar has focus; text fields paste as usual.
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" }, PasteFiles, Some("Enso")),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-c" } else { "ctrl-c" }, CopySelected, Some("Enso")),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-x" } else { "ctrl-x" }, CutSelected, Some("Enso")),
        // The editor binds the same keys closer in, for its own Find.
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" }, FindInPage, Some("Enso")),
    ]);
    // Cmd on macOS, Ctrl elsewhere. On macOS, Ctrl+letter belongs to text
    // fields (Ctrl+E is end of line, Ctrl+A start of line, Ctrl+K delete to
    // the end), so enso binds none of them there. Bound at the input's depth
    // too, so a focused editor doesn't keep them.
    let primary = |mac: &'static str, other: &'static str| if cfg!(target_os = "macos") { mac } else { other };
    for context in ["Enso", "Enso > Input"] {
        cx.bind_keys([
            KeyBinding::new(primary("cmd-shift-\\", "ctrl-shift-\\"), SwapSplitSides, Some(context)),
            // Shifted punctuation is delivered as `|` on macOS, consuming
            // Shift. Accept both representations from platform keyboards.
            KeyBinding::new(primary("cmd-|", "ctrl-|"), SwapSplitSides, Some(context)),
            KeyBinding::new(primary("cmd-shift-|", "ctrl-shift-|"), SwapSplitSides, Some(context)),
            KeyBinding::new(primary("cmd-e", "ctrl-e"), ToggleView, Some(context)),
            KeyBinding::new(primary("cmd-w", "ctrl-w"), CloseFile, Some(context)),
            KeyBinding::new(primary("cmd-\\", "ctrl-\\"), ToggleSplit, Some(context)),
            // Ctrl+Tab on every platform: on macOS, Cmd+Tab belongs to the
            // system's app switcher, and browsers use Ctrl+Tab there too.
            KeyBinding::new(primary("cmd-shift-enter", "ctrl-shift-enter"), ToggleFocusMode, Some(context)),
            // Text size, as the ⋯ menu's slider sets it.
            KeyBinding::new(primary("cmd-=", "ctrl-="), ZoomIn, Some(context)),
            KeyBinding::new(primary("cmd-+", "ctrl-+"), ZoomIn, Some(context)),
            KeyBinding::new(primary("cmd-shift-=", "ctrl-shift-="), ZoomIn, Some(context)),
            KeyBinding::new(primary("cmd--", "ctrl--"), ZoomOut, Some(context)),
            KeyBinding::new(primary("cmd-0", "ctrl-0"), ZoomReset, Some(context)),
            KeyBinding::new("ctrl-tab", NextTab, Some(context)),
            KeyBinding::new("ctrl-shift-tab", PreviousTab, Some(context)),
        ]);
    }
}

/// The split view's divider: the kit's line and pill, plus a button that swaps
/// the editor and reader sides. The button shows while the pointer is on the
/// divider or on the button itself; a press that moves still drags the divider.
fn split_handle(handle: &ResizeHandleContext, window: &mut Window, cx: &mut App) -> AnyElement {
    const SIZE: f32 = 24.;
    let line = resize_handle_appearance()(handle, window, cx);
    let shown = matches!(
        handle.state(),
        ResizeHandleState::Hovered | ResizeHandleState::Pressed
    );
    let theme = cx.theme();
    let hover_color = theme.foreground;
    let button = div()
        .id("split-swap")
        .absolute()
        .top(relative(0.5))
        .mt(px(-SIZE / 2.))
        .left(px(0.5 - SIZE / 2.))
        .size(px(SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .text_color(theme.muted_foreground)
        .cursor_pointer()
        .opacity(if shown { 1. } else { 0. })
        .hover(move |button| button.opacity(1.).text_color(hover_color))
        .child(Icon::new(IconName::ArrowLeftRight).size(px(13.)))
        .tooltip(|window, cx| Tooltip::new("Swap editor and reader").build(window, cx))
        .on_click(|_, _, cx| {
            let swapped = !settings::reader_first(cx);
            if let Err(error) = settings::set_reader_first(swapped, cx) {
                eprintln!("enso: could not save the split order: {error}");
            }
        });
    div()
        .flex_none()
        .relative()
        .w(px(1.))
        .h_full()
        .children(line)
        .child(button)
        .into_any_element()
}

/// Markdown shortcuts, live only in a Markdown document's editor (its
/// `MarkdownEditor` context), not in the sidebar's name fields.
fn bind_markdown_keys(cx: &mut App) {
    let context = Some("MarkdownEditor > Input");
    macro_rules! key {
        ($keys:literal) => {
            if cfg!(target_os = "macos") {
                concat!("cmd-", $keys)
            } else {
                concat!("ctrl-", $keys)
            }
        };
    }
    cx.bind_keys([
        KeyBinding::new("/", OpenInsertMenu, context),
        KeyBinding::new(key!("/"), OpenSelectionInsertMenu, context),
        KeyBinding::new(key!("b"), Bold, context),
        KeyBinding::new(key!("i"), Italic, context),
        KeyBinding::new(key!("shift-x"), Strikethrough, context),
        KeyBinding::new(key!("shift-c"), InlineCode, context),
        KeyBinding::new(key!("k"), InsertLink, context),
        KeyBinding::new(key!("1"), Heading1, context),
        KeyBinding::new(key!("2"), Heading2, context),
        KeyBinding::new(key!("3"), Heading3, context),
        KeyBinding::new(key!("4"), Heading4, context),
        KeyBinding::new(key!("5"), Heading5, context),
        KeyBinding::new(key!("6"), Heading6, context),
        KeyBinding::new(key!("0"), BodyText, context),
        KeyBinding::new(key!("shift-8"), BulletList, context),
        KeyBinding::new(key!("shift-7"), NumberedList, context),
        KeyBinding::new(key!("shift-l"), TaskList, context),
        KeyBinding::new(key!("enter"), ToggleTaskDone, context),
        KeyBinding::new(key!("shift-."), Quote, context),
        KeyBinding::new(key!("alt-c"), CodeBlock, context),
        // These fall through to the editor's own Enter / Tab outside lists.
        KeyBinding::new("enter", ContinueList, context),
        KeyBinding::new("tab", IndentListItem, context),
        KeyBinding::new("shift-tab", OutdentListItem, context),
    ]);
    cx.bind_keys([
        KeyBinding::new("enter", ConfirmWikiLink, Some("WikiCompleting > MarkdownEditor > Input")),
        KeyBinding::new("tab", ConfirmWikiLink, Some("WikiCompleting > MarkdownEditor > Input")),
        KeyBinding::new("down", NextWikiLink, Some("WikiCompleting > MarkdownEditor > Input")),
        KeyBinding::new("up", PreviousWikiLink, Some("WikiCompleting > MarkdownEditor > Input")),
        KeyBinding::new("escape", DismissWikiLinks, Some("WikiCompleting > MarkdownEditor > Input")),
    ]);
}

/// Hook the Markdown shortcuts up to a document editor's pane.
fn markdown_commands(pane: Stateful<Div>, editor: &Entity<EditorState>, locked: bool) -> Stateful<Div> {
    use markdown_edit::{Block, Inline};
    // A command that always applies.
    macro_rules! command {
        ($pane:expr, $action:ty, $run:expr) => {{
            let editor = editor.clone();
            $pane.on_action(move |_: &$action, window, cx| {
                // A locked note takes no formatting.
                if locked {
                    return;
                }
                apply_markdown(&editor, window, cx, |text, selection| {
                    Some($run(text, selection))
                });
            })
        }};
    }
    // One that only applies to list lines, else the key does what it normally does.
    macro_rules! list_key {
        ($pane:expr, $action:ty, $run:expr) => {{
            let editor = editor.clone();
            $pane.on_action(move |_: &$action, window, cx| {
                if locked || !apply_markdown(&editor, window, cx, $run) {
                    cx.propagate();
                }
            })
        }};
    }
    let inline = |kind| move |t: &str, s| markdown_edit::toggle_inline(t, s, kind);
    let block = |kind| move |t: &str, s| markdown_edit::toggle_block(t, s, kind);
    let pane = pane.key_context("MarkdownEditor");
    let pane = command!(pane, Bold, inline(Inline::Bold));
    let pane = command!(pane, Italic, inline(Inline::Italic));
    let pane = command!(pane, Strikethrough, inline(Inline::Strikethrough));
    let pane = command!(pane, InlineCode, inline(Inline::Code));
    let pane = command!(pane, InsertLink, markdown_edit::link);
    let pane = command!(pane, Heading1, block(Block::Heading(1)));
    let pane = command!(pane, Heading2, block(Block::Heading(2)));
    let pane = command!(pane, Heading3, block(Block::Heading(3)));
    let pane = command!(pane, Heading4, block(Block::Heading(4)));
    let pane = command!(pane, Heading5, block(Block::Heading(5)));
    let pane = command!(pane, Heading6, block(Block::Heading(6)));
    let pane = command!(pane, BodyText, block(Block::Heading(0)));
    let pane = command!(pane, BulletList, block(Block::Bullet));
    let pane = command!(pane, NumberedList, block(Block::Numbered));
    let pane = command!(pane, TaskList, block(Block::Task));
    let pane = command!(pane, Quote, block(Block::Quote));
    let pane = command!(pane, ToggleTaskDone, markdown_edit::toggle_task_done);
    let pane = command!(pane, CodeBlock, markdown_edit::toggle_code_block);
    let pane = list_key!(pane, ContinueList, |t: &str, s: std::ops::Range<usize>| {
        s.is_empty()
            .then(|| markdown_edit::continue_on_enter(t, s.start))
            .flatten()
    });
    let pane = list_key!(pane, IndentListItem, |t: &str, s| {
        markdown_edit::indent_list(t, s, false)
    });
    list_key!(pane, OutdentListItem, |t: &str, s| {
        markdown_edit::indent_list(t, s, true)
    })
}

/// Run a Markdown command on `editor`: hand it the lines around the selection
/// (not the whole document), then apply its edit as one undoable change.
/// Returns whether the command applied.
fn apply_markdown(
    editor: &Entity<EditorState>,
    window: &mut Window,
    cx: &mut App,
    command: impl FnOnce(&str, std::ops::Range<usize>) -> Option<markdown_edit::Edit>,
) -> bool {
    editor.update(cx, |state, cx| {
        use gpui_kit::base::input::RopeExt as _;
        // A locked note takes no edits, from keys or commands.
        if !state.is_editable() {
            return false;
        }
        let selection = state.selected_range();
        let rope = state.text();
        // One line of context either side, for fences around a selection.
        let first = rope.offset_to_point(selection.start).row.saturating_sub(1);
        let last = rope.offset_to_point(selection.end).row + 1;
        let start = rope.line_start_offset(first);
        let end = rope.line_end_offset(last).max(selection.end);
        let text = rope.slice(start..end).to_string();
        let Some(edit) = command(&text, selection.start - start..selection.end - start) else {
            return false;
        };
        state.set_selected_range(edit.range.start + start..edit.range.end + start, cx);
        state.replace(edit.insert, window, cx);
        state.set_selected_range(edit.select.start + start..edit.select.end + start, cx);
        true
    })
}

fn open_enso_window(
    cx: &mut App,
    setup: impl FnOnce(&mut Enso, &mut Window, &mut Context<Enso>) + 'static,
) {
    // Cascade each new window off the ones already open.
    let count = open_views(cx).len();
    let open = cx.default_global::<OpenWindows>();
    let offset = px(28. * (count + open.opening) as f32);
    open.opening += 1;
    let mut bounds = Bounds::centered(None, size(px(1180.), px(780.)), cx);
    bounds.origin.x += offset;
    bounds.origin.y += offset;
    let opened = gpui_kit::open_window(
        WindowOptions {
            titlebar: Some(if CUSTOM_TITLEBAR {
                TitlebarOptions {
                    traffic_light_position: Some(point(px(12.), px(TITLEBAR_HEIGHT / 2. - 7.))),
                    ..TitleBar::title_bar_options()
                }
            } else {
                TitlebarOptions {
                    title: Some("enso".into()),
                    ..Default::default()
                }
            }),
            app_owns_titlebar_drag: CUSTOM_TITLEBAR,
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(800.), px(500.))),
            window_background: window_backdrop(),
            // Linux docks and task switchers find Enso's icon and name through
            // the .desktop file of this id (scripts/install-linux.sh).
            app_id: Some("app.enso.markdown".into()),
            ..Default::default()
        },
        cx,
        move |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                setup(&mut app, window, cx);
                app
            })
        },
    );
    cx.spawn(async move |cx| {
        match opened.await {
            // Keep the system backdrop visible under the transparent sidebar.
            Ok((handle, _)) if translucent() => {
                let _ = handle.update(cx, |_, window, cx| {
                    if let Some(Some(root)) = window.root::<gpui_kit::base::Root>() {
                        root.update(cx, |root, cx| {
                            root.style().background = Some(gpui_kit::transparent_black().into());
                            cx.notify();
                        });
                    }
                });
            }
            Ok(_) => {}
            Err(error) => log::error!("Unable to open an enso window: {error}"),
        }
        cx.update(|cx| {
            let open = cx.default_global::<OpenWindows>();
            open.opening -= 1;
            if open.opening == 0 {
                let urls = std::mem::take(&mut open.queued_urls);
                open_urls(urls, cx);
            }
        });
    }).detach();
}

/// Open files and folders handed to Enso by the system (double-clicking a
/// Markdown file in Finder, Open With, dropping on the Dock icon).
fn open_urls(urls: Vec<String>, cx: &mut App) {
    for url in urls {
        // The first window may still be opening when the OS sends a batch.
        // Route the remaining files once their workspace is registered.
        let open = cx.default_global::<OpenWindows>();
        if open.opening > 0 {
            open.queued_urls.push(url);
            continue;
        }
        let Some(path) = url::Url::parse(&url)
            .ok()
            .and_then(|url| url.to_file_path().ok())
        else {
            continue;
        };
        let views = open_views(cx);
        if path.is_dir() {
            match window_for(&path, EntityId::from(0u64), cx) {
                Some(handle) => activate(handle, cx),
                None => match views
                    .iter()
                    .find(|(_, view)| view.read(cx).root.is_none())
                    .cloned()
                {
                    // A window with no workspace yet takes the folder.
                    Some((handle, view)) => {
                        let _ = handle.update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| view.open_folder(path, cx));
                            window.activate_window();
                        });
                    }
                    None => open_workspace_window(Some(path), cx),
                },
            }
            continue;
        }
        // A file goes to the window whose workspace holds it (the deepest one),
        // else the window in front, else a new window.
        let target = views
            .iter()
            .filter(|(_, view)| {
                view.read(cx)
                    .root
                    .as_ref()
                    .is_some_and(|root| path.starts_with(root))
            })
            .max_by_key(|(_, view)| {
                view.read(cx)
                    .root
                    .as_ref()
                    .map_or(0, |root| root.components().count())
            })
            .or_else(|| {
                let active = cx.active_window();
                views.iter().find(|(handle, _)| Some(*handle) == active)
            })
            .or(views.first())
            .cloned();
        match target {
            Some((handle, view)) => {
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| view.open_path(path, window, cx));
                    window.activate_window();
                });
            }
            None => open_enso_window(cx, move |app, window, cx| app.open_path(path, window, cx)),
        }
    }
}

/// Look for a newer enso in the background (at most once a day, if allowed
/// in Settings) and say so in the front window. Never holds up startup;
/// a failed check stays silent.
fn check_for_updates(cx: &mut App) {
    if !settings::check_updates(cx) || !update::due() {
        return;
    }
    let found = cx.background_executor().spawn(async { update::check() });
    cx.spawn(async move |cx| {
        let Some(release) = found.await else { return };
        cx.update(|cx| {
            let active = cx.active_window();
            let views = open_views(cx);
            let Some((_, view)) = views
                .iter()
                .find(|(handle, _)| Some(*handle) == active)
                .or(views.first())
                .cloned()
            else {
                return;
            };
            let url = release.url;
            let toast = ui::toast::info("update", format!("enso {} is available", release.version))
                .action(IconName::Download, "Download", move |_, cx| cx.open_url(&url));
            view.update(cx, |app, cx| app.toast(toast, cx));
        });
    })
    .detach();
}

fn open_workspace_window(root: Option<PathBuf>, cx: &mut App) {
    open_enso_window(cx, move |app, _, cx| {
        if let Some(root) = root {
            app.open_folder(root, cx);
        }
    });
}

fn main() {
    if let Err(error) = logging::init() { eprintln!("Could not initialize enso logging: {error}"); }
    let initial = std::env::args_os().nth(1).map(PathBuf::from);
    let app = gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        // Web images in notes; GPUI's own client refuses every request.
        .with_http_client(std::sync::Arc::new(http::Client::new()));
    // The system can hand over files before the app has a context to open them
    // with; queue them until the run loop below picks them up.
    let (opened_tx, mut opened_rx) = futures::channel::mpsc::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = opened_tx.unbounded_send(urls);
    });
    app.run(move |cx| {
            cx.on_app_quit(|_| { logging::shutdown(); async {} }).detach();
            gpui_kit::init(cx);
            typography::init(cx);
            app_icon::init();
            settings::init(cx);
            workspaces::init(cx);
            session::init(cx);
            lock::init(cx);
            live::init(cx);
            cx.on_action(|_: &OpenSettings, cx| settings::open(cx));
            cx.bind_keys([
                KeyBinding::new(if cfg!(target_os = "macos") { "cmd-," } else { "ctrl-," }, OpenSettings, None),
            ]);
            macro_rules! shortcut {
                ($key:literal, $action:expr) => {
                    KeyBinding::new(
                        if cfg!(target_os = "macos") {
                            concat!("cmd-", $key)
                        } else {
                            concat!("ctrl-", $key)
                        },
                        $action,
                        Some("Enso"),
                    )
                };
            }
            cx.bind_keys([
                shortcut!("o", OpenFile),
                shortcut!("shift-o", OpenFolder),
                shortcut!("n", NewFile),
                shortcut!("s", Save),
                shortcut!("e", ToggleView),
                shortcut!("q", Quit),
            ]);
            // Act on the selected tree row. Bound on the window, not in text
            // fields, so they never take over these keys while typing.
            cx.bind_keys([
                KeyBinding::new(if cfg!(target_os = "macos") { "cmd-backspace" } else { "delete" }, DeleteSelected, Some("Enso")),
            ]);
            cx.bind_keys([
                KeyBinding::new(if cfg!(target_os = "macos") { "cmd-shift-n" } else { "ctrl-shift-n" }, NewFolder, Some("Enso")),
            ]);
            bind_view_keys(cx);
            bind_markdown_keys(cx);
            cx.set_menus(vec![
                Menu {
                    name: "enso".into(),
                    items: vec![
                        MenuItem::action("Settings…", OpenSettings),
                        MenuItem::separator(),
                        MenuItem::action("Quit enso", Quit),
                    ],
                    disabled: false,
                },
                Menu {
                    name: "File".into(),
                    items: vec![
                        MenuItem::action("Command Palette…", OpenCommandPalette),
                        MenuItem::action("Search Everything…", SearchEverything),
                        MenuItem::separator(),
                        MenuItem::action("Export…", ExportNote),
                        MenuItem::action("Copy as Rich Text", CopyRichText),
                        MenuItem::separator(),
                        MenuItem::action("Open File…", OpenFile),
                        MenuItem::action("Open Folder…", OpenFolder),
                        MenuItem::action("New File", NewFile),
                        MenuItem::action("New Folder", NewFolder),
                        MenuItem::action("Close File", CloseFile),
                        MenuItem::action("Reopen Closed Tab", ReopenClosedTab),
                        #[cfg(not(target_os = "macos"))]
                        MenuItem::action("Settings…", OpenSettings),
                        MenuItem::separator(),
                        MenuItem::action("Save", Save),
                    ],
                    disabled: false,
                },
            ]);
            cx.on_action(|_: &Quit, cx| cx.defer(quit_all));
            cx.on_window_closed(|cx, _| {
                let windows = cx.windows();
                let open = cx.default_global::<OpenWindows>();
                open.views.retain(|(handle, _)| windows.contains(handle));
                if open.opening == 0 && open_views(cx).is_empty() {
                    cx.quit();
                }
            })
            .detach();
            if let Some(path) = initial {
                let path = std::fs::canonicalize(&path).unwrap_or(path);
                open_enso_window(cx, move |app, window, cx| app.open_path(path, window, cx));
            } else {
                match workspaces::last(cx) {
                    Some(last) if last.exists() => open_workspace_window(Some(last.path), cx),
                    Some(last) => open_enso_window(cx, move |app, _, cx| {
                        app.message(
                            format!("Your last workspace “{}” is no longer available.", last.name()),
                            true,
                            cx,
                        )
                    }),
                    None => open_enso_window(cx, |_, _, _| {}),
                }
            }
            check_for_updates(cx);
            cx.spawn(async move |cx| {
                use futures::StreamExt as _;
                while let Some(urls) = opened_rx.next().await {
                    cx.update(|cx| open_urls(urls, cx));
                }
            })
            .detach();
            cx.activate(true);
        });
}

thread_local! {
    /// Tests of the classic reader's own controls: notes open in it rather
    /// than the live page (as large notes do).
    static CLASSIC_READER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether notes open in the classic reader (only ever in tests).
fn classic_reader() -> bool {
    cfg!(test) && CLASSIC_READER.with(|c| c.get())
}

/// Tests of the classic reader: notes opened after this use it.
#[cfg(test)]
pub(crate) fn use_classic_reader_for_test() {
    CLASSIC_READER.with(|c| c.set(true));
}

/// Use GPUI's synchronous test window so fixtures can borrow test data.
/// Install the same GPUI Kit root that wraps production windows.
#[cfg(all(test, feature = "ui-tests"))]
fn test_window<V: Render + 'static>(
    options: WindowOptions,
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> (AnyWindowHandle, Entity<V>) {
    let size = options.window_bounds.map_or(DEFAULT_WINDOW_SIZE, |b| b.get_bounds().size);
    let mut view = None;
    let handle = cx.open_window(size, |window, cx| {
        let child = build(window, cx);
        view = Some(child.clone());
        gpui_kit::base::Root::new(child, window, cx)
    });
    (handle.into(), view.expect("test window did not build its view"))
}

#[cfg(all(test, feature = "ui-tests"))]
mod transition_tests {
    use super::{EditorState, Entity, Enso, live, Mode, bind_view_keys, reader};
    use ::core::prelude::v1::test;
    use gpui_kit::Focusable;
    use gpui_kit::{
        AnyWindowHandle, AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size,
    };
    use std::path::PathBuf;

    fn draw(cx: &mut TestAppContext, handle: AnyWindowHandle) {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn opening_windows_handles_concurrent_requests(cx: &mut TestAppContext) {
        let note = std::env::temp_dir().join(format!("enso-opening-{}.md", std::process::id()));
        std::fs::write(&note, "Opening a note").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::settings::init(cx);
            bind_view_keys(cx);
            super::open_enso_window(cx, |_, _, _| {});
            super::open_urls(vec![url::Url::from_file_path(&note).unwrap().into()], cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let views = super::open_views(cx);
            assert_eq!(views.len(), 1);
            assert!(views[0].1.read(cx).documents.iter().any(|doc| doc.path.as_ref() == Some(&note)));
            crate::settings::open(cx);
            crate::settings::open(cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2);
        std::fs::remove_file(note).unwrap();
    }

    #[gpui_kit::test]
    fn sidebar_icon_picker_searches_applies_and_keeps_markdown_unchanged(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-icon-picker-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(root.join("Folder")).unwrap();
        let path = root.join("note.md");
        std::fs::write(&path, "Original Markdown.").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.sidebar_open = true;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); }
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let bounds = visual.debug_bounds("sidebar-file-icon").expect("file icon trigger");
        let folder = visual.debug_bounds("sidebar-folder-icon").unwrap();
        let file_name = visual.debug_bounds("sidebar-file-name").unwrap();
        let folder_name = visual.debug_bounds("sidebar-folder-name").unwrap();
        assert!((bounds.center().x - folder.center().x).abs() < px(1.), "file and folder icons align");
        assert_eq!(file_name.left(), folder_name.left(), "file and folder names align");
        visual.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).icon_picker.is_some()), "clicking the icon opens the picker");
        assert!(cx.update(|cx| view.read(cx).documents.is_empty()), "clicking the icon does not open the note");
        cx.simulate_input(handle, "rocket");
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        cx.update(|cx| {
            let app = view.read(cx);
            assert!(app.icon_picker.is_none());
            assert_eq!(app.file_icons.get(&root, &path), Some(&crate::file_icons::Choice::Icon { name: "rocket".into(), color: None }));
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Original Markdown.");
        assert!(root.join(".assets/file-icons.json").is_file());
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let blue = visual.debug_bounds("file-icon-color-5").unwrap();
        visual.simulate_click(blue.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        assert_eq!(cx.update(|cx| view.read(cx).file_icons.get(&root, &path).cloned()), Some(crate::file_icons::Choice::Icon { name: "rocket".into(), color: Some("#498add".into()) }));
        let picker = cx.update(|cx| view.read(cx).icon_picker.as_ref().unwrap().1.clone());
        let custom = cx.update(|cx| picker.read(cx).color_picker.clone());
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let custom_button = visual.debug_bounds("file-icon-custom-color").unwrap();
        visual.simulate_click(custom_button.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        assert!(cx.update(|cx| custom.read(cx).is_open()));
        // A click beyond both surfaces dismisses only the nested palette.
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_click(gpui_kit::point(px(950.), px(700.)), gpui_kit::Modifiers::default());
        draw(cx, handle);
        assert!(!cx.update(|cx| custom.read(cx).is_open()));
        assert!(cx.update(|cx| view.read(cx).icon_picker.is_some()), "palette interaction keeps the icon chooser open");
        custom.update(cx, |_, cx| cx.emit(gpui_kit::component::color_picker::ColorPickerEvent::Change(Some(gpui_kit::rgba(0x123456cc).into()))));
        draw(cx, handle);
        assert_eq!(cx.update(|cx| view.read(cx).file_icons.get(&root, &path).cloned()), Some(crate::file_icons::Choice::Icon { name: "rocket".into(), color: Some("#123456cc".into()) }));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let emoji = visual.debug_bounds("file-icon-emoji-tab").unwrap();
        visual.simulate_click(emoji.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        cx.simulate_input(handle, "usa");
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert_eq!(cx.update(|cx| view.read(cx).file_icons.get(&root, &path).cloned()), Some(crate::file_icons::Choice::Emoji { value: "🇺🇸".into() }));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        cx.simulate_input(handle, "👩🏽‍💻");
        cx.executor().advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        draw(cx, handle);
        assert_eq!(cx.update(|cx| view.read(cx).file_icons.get(&root, &path).cloned()), Some(crate::file_icons::Choice::Emoji { value: "👩🏽‍💻".into() }));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_click(bounds.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let reset = visual.debug_bounds("file-icon-reset").unwrap();
        visual.simulate_click(reset.center(), gpui_kit::Modifiers::default());
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).file_icons.get(&root, &path).is_none()));
        cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn closing_a_tab_reveals_a_live_page_with_reference_links(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "# Links\n\n- A [reference][gfm]\n- A second item\n\n[gfm]: https://example.com\n\n## Next\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("references.md")), source.into(), None, window, cx);
                app.add_document(Some(PathBuf::from("other.md")), "Other note.".into(), None, window, cx);
                app
            })
        });
        draw(cx, handle);
        // The tab's cross calls close_document; the newly active page must
        // render its list and definitions without slicing an overlapping gap.
        cx.update(|cx| view.update(cx, |app, cx| app.close_document(1, cx)));
        for _ in 0..3 { draw(cx, handle); }
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.documents.len(), 1);
            assert_eq!(app.active, Some(0));
            let doc = &app.documents[0];
            assert_eq!(doc.editor.read(cx).value().as_ref(), source);
            assert!(doc.live.as_ref().unwrap().read(cx).drawn_at_for_test(source.find("reference").unwrap()).is_some());
        });
    }

    #[gpui_kit::test]
    fn reopen_closed_tabs_in_reverse_order(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-reopen-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let paths: Vec<_> = ["a.md", "b.md", "c.md"].iter().map(|name| root.join(name)).collect();
        for path in &paths { std::fs::write(path, "original").unwrap(); }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                for path in &paths { app.add_document(Some(path.clone()), "original".into(), None, window, cx); }
                app
            })
        });
        draw(cx, handle);
        cx.update(|cx| view.update(cx, |app, cx| { app.close_document(1, cx); app.close_document(1, cx); }));
        std::fs::write(&paths[2], "changed on disk").unwrap();
        let key = if cfg!(target_os = "macos") { "cmd-shift-t" } else { "ctrl-shift-t" };
        draw(cx, handle);
        for expected in [2, 1] {
            cx.simulate_keystrokes(handle, key);
            cx.run_until_parked();
            draw(cx, handle);
            cx.update(|cx| {
                let app = view.read(cx);
                let doc = &app.documents[app.active.unwrap()];
                assert_eq!(doc.path.as_ref(), Some(&paths[expected]));
                if expected == 2 { assert_eq!(doc.saved.as_str(), "changed on disk"); }
            });
        }
        // No history is harmless and never creates a duplicate tab.
        cx.simulate_keystrokes(handle, key);
        draw(cx, handle);
        assert_eq!(cx.update(|cx| view.read(cx).documents.len()), 3);
        cx.update(|cx| view.update(cx, |app, cx| app.close_document(2, cx)));
        std::fs::remove_file(&paths[1]).unwrap();
        cx.simulate_keystrokes(handle, key);
        draw(cx, handle);
        assert_eq!(cx.update(|cx| view.read(cx).documents.len()), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn quick_reopens_bring_back_every_closed_tab(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-reopen-quick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths: Vec<_> = ["a.md", "b.md", "c.md", "d.md", "e.md"].iter().map(|name| root.join(name)).collect();
        for path in &paths { std::fs::write(path, "text").unwrap(); }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app
            })
        });
        cx.run_until_parked();
        for path in &paths {
            let path = path.clone();
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |app, cx| app.open_path(path, window, cx))
            }).unwrap();
            cx.run_until_parked();
            draw(cx, handle);
        }
        for _ in 0..4 {
            cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" });
            cx.run_until_parked();
            draw(cx, handle);
        }
        assert_eq!(cx.update(|cx| view.read(cx).documents.len()), 1);
        // Typing in the tab that's left, then a press per closed tab: each
        // reopened tab takes the keyboard, so the next press still lands.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, _| app.mode = Mode::Split);
            let editor = view.read(cx).documents[0].editor.clone();
            editor.focus_handle(cx).focus(window, cx);
        }).unwrap();
        draw(cx, handle);
        let key = if cfg!(target_os = "macos") { "cmd-shift-t" } else { "ctrl-shift-t" };
        for _ in 0..4 {
            cx.simulate_keystrokes(handle, key);
            cx.run_until_parked();
            draw(cx, handle);
        }
        cx.update(|cx| {
            let app = view.read(cx);
            let mut open: Vec<_> = app.documents.iter().filter_map(|d| d.path.clone()).collect();
            open.sort();
            assert_eq!(open, paths);
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn reopen_brings_back_every_closed_tab_in_turn(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-reopen-all-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let paths: Vec<_> = ["a.md", "b.md", "c.md"].iter().map(|name| root.join(name)).collect();
        for path in &paths { std::fs::write(path, "text").unwrap(); }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Enso::new(window, cx))
        });
        for path in &paths {
            let path = path.clone();
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |app, cx| app.open_path(path, window, cx))
            }).unwrap();
            cx.run_until_parked();
            draw(cx, handle);
        }
        // Close all three from the keyboard, the last one open first.
        for _ in 0..3 {
            cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" });
            cx.run_until_parked();
            draw(cx, handle);
        }
        assert_eq!(cx.update(|cx| view.read(cx).documents.len()), 0);
        let key = if cfg!(target_os = "macos") { "cmd-shift-t" } else { "ctrl-shift-t" };
        for expected in [0, 1, 2] {
            cx.simulate_keystrokes(handle, key);
            cx.run_until_parked();
            draw(cx, handle);
            cx.update(|cx| {
                let app = view.read(cx);
                assert_eq!(app.documents.len(), expected + 1, "press {}", expected + 1);
            });
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn a_workspace_reopens_with_its_tabs_view_and_sidebar(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            // In memory only: no file, so the user's own sessions are untouched.
            cx.set_global(super::session::Sessions::default());
        });
        let root = std::env::temp_dir().join(format!("enso-session-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let deep = root.join("notes").join("deep");
        std::fs::create_dir_all(&deep).unwrap();
        let paths: Vec<_> = ["a.md", "b.md", "c.md"].iter().map(|name| root.join(name)).collect();
        for path in &paths { std::fs::write(path, "text").unwrap(); }
        std::fs::write(deep.join("d.md"), "text").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                // Opening a file deep inside expands its folders.
                app.add_document(Some(deep.join("d.md")), "text".into(), None, window, cx);
                app.close_document(0, cx);
                assert!(app.expanded.contains(&deep) && app.expanded.contains(&root.join("notes")));
                for path in &paths { app.add_document(Some(path.clone()), "text".into(), None, window, cx); }
                app.active = Some(1);
                app.mode = Mode::Split;
                app
            })
        });
        cx.run_until_parked();
        draw(cx, handle);
        // c is gone before the workspace is opened again: it's skipped.
        std::fs::remove_file(&paths[2]).unwrap();
        cx.update(|cx| { let _ = handle.update(cx, |_, window, _| window.remove_window()); });
        cx.run_until_parked();
        let (second, reopened) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app
            })
        });
        cx.run_until_parked();
        draw(cx, second);
        cx.update(|cx| {
            let app = reopened.read(cx);
            let tabs: Vec<_> = app.documents.iter().map(|d| d.path.clone().unwrap()).collect();
            assert_eq!(tabs, paths[..2]);
            assert_eq!(app.active, Some(1));
            assert!(app.mode == Mode::Split);
            // The folders expanded last time are expanded again.
            assert!(app.expanded.contains(&deep));
        });
        let _ = view;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn files_changed_on_disk_reload_or_ask(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-disk-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("note.md");
        std::fs::write(&path, "first").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(path.clone()), "first".into(), None, window, cx);
                app
            })
        });
        draw(cx, handle);
        let poll = |cx: &mut TestAppContext| {
            cx.executor().advance_clock(std::time::Duration::from_secs(2));
            cx.run_until_parked();
            draw(cx, handle);
        };
        let state = |cx: &mut TestAppContext| cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.editor.read(cx).value().to_string(), doc.dirty)
        });
        // Untouched in enso: the new text just appears, and isn't saved back.
        poll(cx);
        std::fs::write(&path, "changed elsewhere").unwrap();
        poll(cx);
        assert_eq!(state(cx), ("changed elsewhere".into(), false));
        poll(cx);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "changed elsewhere");
        // Unsaved edits here and a new file: enso asks, and keeps the edits.
        cx.update(|cx| { let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |app, cx| app.documents[0].editor.update(cx, |e, cx| e.set_value("mine", window, cx)));
        }); });
        // A programmatic edit raises no change event; mark it as typing would.
        cx.update(|cx| view.update(cx, |app, _| app.documents[0].dirty = true));
        std::fs::write(&path, "theirs").unwrap();
        poll(cx);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Keep My Version");
        poll(cx);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        assert_eq!(state(cx), ("mine".into(), false));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn tree_sort_menu_applies_to_siblings_and_restores_per_workspace(cx: &mut TestAppContext) {
        use crate::files::{SortBy, TreeSort};
        use gpui_kit::{Modifiers, VisualTestContext};
        use std::{fs, time::{Duration, UNIX_EPOCH}};
        let root = std::env::temp_dir().join(format!("enso-tree-sort-{}", std::process::id()));
        let nested = root.join("Middle");
        fs::create_dir_all(&nested).unwrap();
        let stamp = |path, day| {
            fs::File::options().write(true).open(path).unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + day * 86400)).unwrap();
        };
        for dir in [&root, &nested] {
            for (name, day) in [("alpha.md", 2_u64), ("Zulu.md", 1)] {
                fs::write(dir.join(name), "").unwrap();
                stamp(dir.join(name), day);
            }
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::session::Sessions::default());
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.expanded.insert(nested.clone());
                app.load_folder(nested.clone(), cx);
                app.sidebar_open = true;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); }
        let names = |cx: &mut TestAppContext, dir: &PathBuf| cx.update(|cx| {
            view.read(cx).folders[dir].iter().map(|e| crate::files::tree_label(&e.path, e.directory)).collect::<Vec<_>>()
        });
        let choose = |cx: &mut TestAppContext, keys: &str| {
            let mut visual = VisualTestContext::from_window(handle, cx);
            let pos = visual.debug_bounds("sidebar-sort").unwrap().center();
            visual.simulate_click(pos, Modifiers::none());
            for _ in 0..3 { draw(cx, handle); }
            cx.simulate_keystrokes(handle, keys);
            for _ in 0..2 { draw(cx, handle); }
            cx.update(|cx| view.read(cx).tree_sort)
        };
        assert_eq!(names(cx, &root), ["Middle", "alpha", "Zulu"]);
        assert!(choose(cx, "up up enter").descending);
        assert_eq!(names(cx, &root), ["Middle", "Zulu", "alpha"]);
        assert_eq!(names(cx, &nested), ["Zulu", "alpha"]);
        assert!(!choose(cx, "up enter").folders_first);
        assert_eq!(names(cx, &root), ["Zulu", "Middle", "alpha"]);
        cx.update(|cx| view.update(cx, |app, _| {
            app.selected = Some(root.join("Zulu.md"));
            assert!(app.pick_row(&root.join("alpha.md"), true, false));
            assert_eq!(app.marked, [root.join("Zulu.md"), nested.clone(), root.join("alpha.md")]);
        }));
        assert_eq!(choose(cx, "down down enter").by, SortBy::Created);
        assert_eq!(choose(cx, "down down down enter").by, SortBy::Modified);
        assert_eq!(names(cx, &nested), ["alpha", "Zulu"]);
        let saved = choose(cx, "up up up enter");
        assert_eq!(saved, TreeSort { by: SortBy::Modified, descending: false, folders_first: false });
        assert_eq!(names(cx, &nested), ["Zulu", "alpha"]);
        stamp(nested.join("Zulu.md"), 3);
        cx.executor().advance_clock(Duration::from_millis(1600));
        cx.run_until_parked();
        assert_eq!(names(cx, &nested), ["alpha", "Zulu"]);
        cx.update(|cx| view.update(cx, |app, cx| {
            app.open_folder(nested.clone(), cx);
            assert_eq!(app.tree_sort, TreeSort::default());
            app.open_folder(root.clone(), cx);
            assert_eq!(app.tree_sort, saved);
        }));
        draw(cx, handle);
        assert_eq!(names(cx, &nested), ["alpha", "Zulu"]);
        assert_eq!(choose(cx, "down enter").by, SortBy::Title);
        assert_eq!(names(cx, &root), ["alpha", "Middle", "Zulu"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn the_sidebar_follows_files_added_and_removed_outside_enso(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("open")).unwrap();
        std::fs::create_dir_all(root.join("closed")).unwrap();
        std::fs::write(root.join("first.md"), "").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.expanded.insert(root.join("open"));
                app.load_folder(root.join("open"), cx);
                app
            })
        });
        cx.run_until_parked();
        let names = |cx: &mut TestAppContext, folder: &std::path::Path| -> Option<Vec<String>> {
            cx.update(|cx| {
                view.read(cx).folders.get(folder).map(|entries| {
                    let mut names: Vec<String> =
                        entries.iter().map(|e| e.path.file_name().unwrap().to_string_lossy().into()).collect();
                    names.sort();
                    names
                })
            })
        };
        let tick = |cx: &mut TestAppContext| {
            cx.executor().advance_clock(std::time::Duration::from_millis(1600));
            cx.run_until_parked();
        };
        // Added, renamed and deleted outside enso: the root and the expanded folder follow.
        std::fs::write(root.join("second.md"), "").unwrap();
        std::fs::write(root.join("open/inside.md"), "").unwrap();
        tick(cx);
        assert_eq!(names(cx, &root).unwrap(), ["closed", "first.md", "open", "second.md"]);
        assert_eq!(names(cx, &root.join("open")).unwrap(), ["inside.md"]);
        std::fs::rename(root.join("first.md"), root.join("renamed.md")).unwrap();
        std::fs::remove_file(root.join("open/inside.md")).unwrap();
        tick(cx);
        assert_eq!(names(cx, &root).unwrap(), ["closed", "open", "renamed.md", "second.md"]);
        assert_eq!(names(cx, &root.join("open")).unwrap(), Vec::<String>::new());
        // A collapsed folder isn't read until it's opened.
        std::fs::write(root.join("closed/later.md"), "").unwrap();
        tick(cx);
        assert!(names(cx, &root.join("closed")).is_none());
        // An expanded folder removed from disk leaves the sidebar.
        std::fs::remove_dir_all(root.join("open")).unwrap();
        tick(cx);
        assert_eq!(names(cx, &root).unwrap(), ["closed", "renamed.md", "second.md"]);
        cx.update(|cx| {
            let app = view.read(cx);
            assert!(!app.folders.contains_key(&root.join("open")));
            assert!(!app.expanded.contains(&root.join("open")));
        });
        draw(cx, handle);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn the_sidebar_selects_the_file_switched_to(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-follow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("deep")).unwrap();
        std::fs::write(root.join("one.md"), "one").unwrap();
        std::fs::write(root.join("deep/two.md"), "two").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.add_document(Some(root.join("deep/two.md")), "two".into(), None, window, cx);
                app.add_document(Some(root.join("one.md")), "one".into(), None, window, cx);
                app
            })
        });
        cx.run_until_parked();
        draw(cx, handle);
        // Clicked in the sidebar, then the folder collapsed.
        cx.update(|cx| view.update(cx, |app, _| {
            app.selected = Some(root.join("one.md"));
            app.expanded.remove(&root.join("deep"));
        }));
        // Switching from the palette (an open tab): its row is selected and shown.
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |app, cx| app.open_path(root.join("deep/two.md"), window, cx))
        });
        draw(cx, handle);
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.selected.as_ref(), Some(&root.join("deep/two.md")));
            assert!(app.expanded.contains(&root.join("deep")));
        });
        // A folder clicked while the tab stays the same keeps the selection.
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("deep"))));
        draw(cx, handle);
        cx.update(|cx| assert_eq!(view.read(cx).selected.as_ref(), Some(&root.join("deep"))));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn the_sidebar_copies_and_pastes_files_only_while_it_has_focus(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-copy-paste-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("folder")).unwrap();
        std::fs::write(root.join("note.md"), "note").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.add_document(Some(root.join("note.md")), "note".into(), None, window, cx);
                app.mode = Mode::Edit;
                app
            })
        });
        cx.run_until_parked();
        draw(cx, handle);
        let (copy, paste) = if cfg!(target_os = "macos") { ("cmd-c", "cmd-v") } else { ("ctrl-c", "ctrl-v") };
        let clipboard_files = |cx: &mut TestAppContext| -> Vec<PathBuf> {
            cx.update(|cx| cx.read_from_clipboard()).map_or(Vec::new(), |item| {
                item.entries().iter().filter_map(|e| match e {
                    gpui_kit::ClipboardEntry::ExternalPaths(p) => Some(p.paths().to_vec()),
                    _ => None,
                }).flatten().collect()
            })
        };
        // The note is selected in the sidebar, but the editor has focus: the
        // keys are the editor's, and no file is copied.
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("note.md"))));
        cx.simulate_keystrokes(handle, copy);
        cx.run_until_parked();
        assert!(clipboard_files(cx).is_empty());
        // Clicked in the sidebar (it has focus): the file is copied.
        cx.update_window(handle, |_, w, cx| view.update(cx, |app, cx| app.focus.focus(w, cx))).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, copy);
        cx.run_until_parked();
        assert_eq!(clipboard_files(cx), vec![root.join("note.md")]);
        // Pasted on a folder: copied into it; pasted again, a numbered copy.
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("folder"))));
        for _ in 0..2 {
            cx.simulate_keystrokes(handle, paste);
            cx.run_until_parked();
        }
        assert_eq!(std::fs::read_to_string(root.join("folder/note.md")).unwrap(), "note");
        assert!(root.join("folder/note 2.md").is_file());
        // A folder copies too, beside itself when pasted on itself.
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("folder"))));
        cx.simulate_keystrokes(handle, copy);
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("note.md"))));
        cx.simulate_keystrokes(handle, paste);
        cx.run_until_parked();
        assert!(root.join("folder 2/note 2.md").is_file());
        // Copied and pasted on itself: a copy inside it, made once (not a
        // copy that keeps copying itself).
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("folder"))));
        cx.simulate_keystrokes(handle, copy);
        cx.simulate_keystrokes(handle, paste);
        cx.run_until_parked();
        assert!(root.join("folder/folder/note.md").is_file());
        assert!(!root.join("folder/folder/folder").exists());
        std::fs::remove_dir_all(root.join("folder/folder")).unwrap();
        // Cut fades the row; pasting moves it (its tab follows), once.
        let cut = if cfg!(target_os = "macos") { "cmd-x" } else { "ctrl-x" };
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("note.md"))));
        cx.simulate_keystrokes(handle, cut);
        assert!(cx.update(|cx| view.read(cx).copied_files.as_ref().is_some_and(|c| c.cut)));
        assert!(root.join("note.md").is_file());
        cx.update(|cx| view.update(cx, |app, _| app.selected = Some(root.join("folder 2"))));
        cx.simulate_keystrokes(handle, paste);
        cx.run_until_parked();
        // "folder 2" already has a note.md and a note 2.md: both kept.
        assert!(!root.join("note.md").exists() && root.join("folder 2/note 3.md").is_file());
        assert_eq!(std::fs::read_to_string(root.join("folder 2/note.md")).unwrap(), "note");
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.documents[0].path.as_ref(), Some(&root.join("folder 2/note 3.md")));
            assert!(app.copied_files.is_none());
        });
        cx.simulate_keystrokes(handle, paste);
        cx.run_until_parked();
        assert!(!root.join("folder 2/note 4.md").exists());
        draw(cx, handle);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn several_sidebar_items_select_and_move_together(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-multi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        for name in ["a.md", "b.md", "c.md", "sub/d.md"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.expanded.insert(root.join("sub"));
                app.load_folder(root.join("sub"), cx);
                app
            })
        });
        cx.run_until_parked();
        cx.update_window(handle, |_, w, cx| view.update(cx, |app, cx| app.focus.focus(w, cx))).unwrap();
        draw(cx, handle);
        let selection = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).selection());
        let p = |name: &str| root.join(name);
        // Shift-click from a.md to c.md picks the three; across folders it doesn't.
        cx.update(|cx| view.update(cx, |app, _| {
            app.selected = Some(p("a.md"));
            assert!(app.pick_row(&p("c.md"), true, false));
            assert!(!app.pick_row(&p("sub/d.md"), true, false));
        }));
        assert_eq!(selection(cx), vec![p("a.md"), p("b.md"), p("c.md")]);
        // Shift-click again shrinks the range from the same anchor.
        cx.update(|cx| view.update(cx, |app, _| assert!(app.pick_row(&p("b.md"), true, false))));
        assert_eq!(selection(cx), vec![p("a.md"), p("b.md")]);
        // Cmd/Ctrl-click adds a row from another folder, and takes one out.
        cx.update(|cx| view.update(cx, |app, _| {
            app.pick_row(&p("sub/d.md"), false, true);
            app.pick_row(&p("c.md"), false, true);
            app.pick_row(&p("c.md"), false, true);
        }));
        assert_eq!(selection(cx), vec![p("a.md"), p("b.md"), p("sub/d.md")]);
        // A row in the selection drags all of it; one outside drags alone.
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.selection_with(&p("b.md")).len(), 3);
            assert_eq!(app.selection_with(&p("c.md")), vec![p("c.md")]);
        });
        // Cut and pasted on a folder: all three move.
        let (cut, paste) = if cfg!(target_os = "macos") { ("cmd-x", "cmd-v") } else { ("ctrl-x", "ctrl-v") };
        cx.simulate_keystrokes(handle, cut);
        cx.update(|cx| view.update(cx, |app, _| { app.marked.clear(); app.selected = Some(p("target")); }));
        cx.simulate_keystrokes(handle, paste);
        cx.run_until_parked();
        for name in ["target/a.md", "target/b.md", "target/d.md"] {
            assert!(p(name).is_file(), "{name}");
        }
        assert!(!p("a.md").exists() && !p("sub/d.md").exists() && p("c.md").is_file());
        assert_eq!(selection(cx).len(), 3);
        // A folder and something inside it: the folder alone goes.
        cx.update(|cx| view.update(cx, |app, _| {
            app.marked = vec![p("target"), p("target/a.md")];
        }));
        assert_eq!(selection(cx), vec![p("target")]);
        // Deleting several asks once, for all of them.
        cx.update(|cx| view.update(cx, |app, _| app.marked = vec![p("c.md"), p("target/b.md")]));
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |app, cx| app.delete_entries(app.selection(), window, cx))
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(p("c.md").is_file() && p("target/b.md").is_file());
        draw(cx, handle);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn find_in_the_reader_counts_steps_and_closes(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); super::bind_markdown_keys(cx); });
        let source = "# Fruit\n\nAn **apple** pie, an apple tart.\n\nApples everywhere.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("fruit.md")), source.into(), None, window, cx);
                app.mode = Mode::Read;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let find = if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" };
        cx.simulate_keystrokes(handle, find);
        draw(cx, handle);
        cx.simulate_input(handle, "apple");
        draw(cx, handle);
        let state = |cx: &mut TestAppContext| cx.update(|cx| {
            view.read(cx).page_find.as_ref().map(|f| (f.matches.len(), f.current))
        });
        // The rendered text is searched: "**apple**" counts, and so does "Apples".
        assert_eq!(state(cx), Some((3, 0)));
        cx.simulate_keystrokes(handle, "enter");
        assert_eq!(state(cx), Some((3, 1)));
        cx.simulate_keystrokes(handle, "shift-enter shift-enter");
        assert_eq!(state(cx), Some((3, 2)));
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert_eq!(state(cx), None);
        // In Edit, the keys are the editor's own Find.
        cx.update(|cx| view.update(cx, |app, _| app.mode = Mode::Edit));
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| {
            let editor = view.read(cx).documents[0].editor.clone();
            editor.focus_handle(cx).focus(window, cx);
        }).unwrap();
        cx.simulate_keystrokes(handle, find);
        draw(cx, handle);
        assert_eq!(state(cx), None);
    }

    #[gpui_kit::test]
    fn opening_a_ten_mib_note_uses_the_large_reader(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let unit = format!("# Large Note\n\n{}\n\n- [ ] Task\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {{}}\n```\n\n", "Text with **formatting** and café 😀. ".repeat(15));
        let source = unit.repeat(10 * 1024 * 1024 / unit.len() + 1);
        let root = std::env::temp_dir().join(format!("enso-ten-mib-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("large.md");
        std::fs::write(&path, &source).unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_path(path.clone(), window, cx);
                app
            })
        });
        cx.run_until_parked();
        for _ in 0..3 { draw(cx, handle); }
        cx.update(|cx| {
            let app = view.read(cx);
            let doc = &app.documents[0];
            assert!(doc.large_reader.is_some());
            assert!(doc.live.is_none());
            assert!(!doc.editor_loaded);
            let table = source.find("| a |").unwrap();
            assert!(doc.source_slice(table..table + 9, cx).unwrap().starts_with("| a |"));
            assert!(doc.source_slice(source.len()..source.len() + 1, cx).is_none());
        });
        let reader = cx.update(|cx| view.read(cx).documents[0].large_reader.clone().unwrap());
        cx.update(|cx| reader.update(cx, |reader, cx| reader.reveal_source(source.len() - unit.len(), cx)));
        for _ in 0..3 { draw(cx, handle); }
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Edit, window, cx))).unwrap();
        draw(cx, handle);
        cx.update(|cx| {
            let app = view.read(cx);
            let doc = &app.documents[0];
            assert!(doc.editor_loaded);
            assert_eq!(doc.editor.read(cx).value().len(), source.len());
            assert!(doc.source_slice(0..source.len() + 1, cx).is_none());
        });
        cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn large_split_preview_clicks_reveal_and_highlight_source_blocks(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let beginning = "# Heading\n\nParagraph with **bold café 😀**.\n\n- First item\n- Second item\n\n```rust\nlet value = 42;\n```\n\n";
        let mut source = beginning.to_string();
        let unit = "More paragraphs with Unicode café 😀.\n\n";
        source.push_str(&unit.repeat(reader::LARGE_DOCUMENT_BYTES / unit.len() + 100));
        let code_start = source.len();
        source.push_str("```rust\n");
        source.push_str(&"let continued = 1;\n".repeat(600));
        source.push_str("```\n");
        assert!(source.len() > reader::LARGE_DOCUMENT_BYTES);
        let sections = reader::LargeReader::index(&source);
        let (handle, view) = crate::test_window(WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: Default::default(), size: size(px(1200.), px(900.)) })),
            ..Default::default()
        }, cx, |window, cx| cx.new(|cx| {
            let mut app = Enso::new(window, cx);
            app.add_document(Some(PathBuf::from("large-clicks.md")), source.clone(), Some(sections), window, cx);
            app.sidebar_open = false;
            app
        }));
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Split, window, cx))).unwrap();
        for _ in 0..4 { draw(cx, handle); }
        let (editor, reader) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            assert!(doc.live.is_none());
            (doc.editor.clone(), doc.large_reader.clone().unwrap())
        });
        for marker in ["# Heading", "Paragraph with", "- First item", "```rust"] {
            let start = source.find(marker).unwrap();
            let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
            let block = visual.debug_bounds(format!("large-preview-block-{start}").leak()).expect(marker);
            visual.simulate_click(block.center(), gpui_kit::Modifiers::default());
            draw(cx, handle);
            assert_eq!(cx.update(|cx| editor.read(cx).cursor()), start, "{marker}");
            assert!(cx.update(|cx| view.read(cx).editor_flash.is_some()), "{marker} flashes its Markdown");
        }
        // Jump into a split fence far below the viewport. Its synthetic opening
        // fence must not shift the source offset or be included in the flash.
        cx.update(|cx| reader.update(cx, |reader, cx| reader.reveal_source(code_start + 6000, cx)));
        for _ in 0..4 { draw(cx, handle); }
        let range = cx.update(|cx| reader.read(cx).visible_source_range().unwrap());
        assert!(range.start > code_start);
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let block = visual.debug_bounds(format!("large-preview-block-{}", range.start).leak()).unwrap();
        visual.simulate_click(gpui_kit::point(block.center().x, block.top() + px(15.)), gpui_kit::Modifiers::default());
        draw(cx, handle);
        assert_eq!(cx.update(|cx| editor.read(cx).cursor()), range.start);
        assert!(cx.update(|cx| editor.read(cx).scroll_offset().y < px(0.)));
        assert!(cx.update(|cx| view.read(cx).editor_flash.is_some()));
        assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), source);
        assert_eq!(cx.update(|cx| reader.read(cx).visible_source_range()), Some(range), "clicking does not move the preview");
        cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
    }

    #[gpui_kit::test]
    fn markdown_files_use_the_live_page_below_the_limit(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let root = std::env::temp_dir().join(format!("enso-live-limit-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        // Check both sides of the cutoff through the real file-loading
        // path, which decides whether to index sections.
        let limit = reader::LARGE_DOCUMENT_BYTES;
        for bytes in [256 * 1024, limit - 1, limit] {
            let path = root.join(format!("{bytes}.md"));
            let unit = "A short paragraph.\n\n";
            let mut source = unit.repeat(bytes / unit.len());
            source.push_str(&" ".repeat(bytes - source.len()));
            std::fs::write(&path, &source).unwrap();
            let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut app = Enso::new(window, cx);
                    app.open_path(path.clone(), window, cx);
                    app
                })
            });
            cx.run_until_parked();
            cx.update(|cx| {
                let app = view.read(cx);
                let doc = &app.documents[0];
                let live = bytes < limit;
                assert_eq!(doc.live.is_some(), live, "{bytes} bytes");
                assert_eq!(doc.large_reader.is_some(), !live, "{bytes} bytes");
                assert_eq!(doc.editor_loaded, live, "{bytes} bytes");
                if live {
                    assert_eq!(doc.editor.read(cx).value().as_ref(), source);
                }
            });
            cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn find_in_a_large_note_paints_the_current_match(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let line = "An ordinary line of a very long book.\n\n";
        let filler = line.repeat(reader::LARGE_DOCUMENT_BYTES / (2 * line.len()) + 1);
        let source = format!("{filler}Title: The Adventures of Sherlock Holmes\n\n{filler}");
        assert!(source.len() >= reader::LARGE_DOCUMENT_BYTES);
        let sections = reader::LargeReader::index(&source);
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("big.md")), source.clone(), Some(sections), window, cx);
                app.mode = Mode::Read;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let find = if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" };
        cx.simulate_keystrokes(handle, find);
        draw(cx, handle);
        cx.simulate_input(handle, "sherlock");
        for _ in 0..6 { draw(cx, handle); cx.run_until_parked(); }
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.page_find.as_ref().unwrap().matches.len(), 1);
            let reader = app.documents[0].large_reader.as_ref().unwrap().read(cx);
            assert!(reader.highlight_painted());
        });
    }

    #[gpui_kit::test]
    fn a_search_result_selects_and_highlights_its_match(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-flash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("trip.md");
        let text = "# Trip\n\nPack the blue umbrella.\n";
        std::fs::write(&path, text).unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.mode = Mode::Split;
                app
            })
        });
        cx.run_until_parked();
        let offset = text.find("blue").unwrap();
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |app, cx| app.open_path_at(path.clone(), offset, vec![offset..offset + 4], window, cx))
        });
        for _ in 0..6 { cx.run_until_parked(); draw(cx, handle); }
        cx.update(|cx| {
            let app = view.read(cx);
            let editor = app.documents[0].editor.read(cx);
            assert_eq!(editor.selected_range(), offset..offset + 4);
            assert!(app.flash_task.is_some());
        });
        // A few seconds later the highlight goes, the selection stays.
        cx.executor().advance_clock(std::time::Duration::from_secs(4));
        cx.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn focus_mode_hides_the_chrome_and_fades_other_paragraphs(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); super::bind_markdown_keys(cx); });
        let source = "# Title\n\nThe first paragraph.\n\nThe second one.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("focus.md")), source.into(), None, window, cx);
                app.mode = Mode::Edit;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let editor = cx.update(|cx| view.read(cx).documents[0].editor.clone());
        let at = source.find("first").unwrap();
        cx.update_window(handle, |_, window, cx| {
            editor.focus_handle(cx).focus(window, cx);
            editor.update(cx, |e, cx| e.set_selected_range(at..at, cx));
        }).unwrap();
        let sidebar = cx.update(|cx| view.read(cx).sidebar_open);
        let toggle = if cfg!(target_os = "macos") { "cmd-shift-enter" } else { "ctrl-shift-enter" };
        cx.simulate_keystrokes(handle, toggle);
        for _ in 0..4 { draw(cx, handle); cx.run_until_parked(); }
        cx.update(|cx| {
            let app = view.read(cx);
            assert!(app.focus_mode);
            // The sidebar setting itself is untouched; it only steps aside.
            assert_eq!(app.sidebar_open, sidebar);
            let track = app.focus_track.as_ref().unwrap();
            let paragraph = crate::focus::paragraph_at(source, at);
            assert_eq!(track.decorations.get_ranges(cx), vec![0..paragraph.start, paragraph.end..source.len()]);
        });
        // Escape (with nothing else to close) leaves, and the fading goes.
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        cx.update(|cx| {
            let app = view.read(cx);
            assert!(!app.focus_mode && app.focus_track.is_none());
        });
    }

    #[gpui_kit::test]
    fn focus_mode_is_one_page_and_split_comes_back_after(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); super::bind_markdown_keys(cx); });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("split.md")), "# Split\n\nText.\n".into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let mode = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).mode);
        let primary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        // Edit, then Split.
        let _ = handle.update(cx, |_, window, cx| view.update(cx, |app, cx| {
            app.set_mode(Mode::Edit, window, cx);
            app.set_mode(Mode::Split, window, cx);
        }));
        draw(cx, handle);
        assert!(mode(cx) == Mode::Split);
        // Focus Mode shows the side Split came from, and won't split.
        cx.simulate_keystrokes(handle, &format!("{primary}-shift-enter"));
        draw(cx, handle);
        assert!(mode(cx) == Mode::Edit);
        cx.simulate_keystrokes(handle, &format!("{primary}-\\"));
        draw(cx, handle);
        assert!(mode(cx) == Mode::Edit);
        // Leaving brings Split back.
        cx.simulate_keystrokes(handle, &format!("{primary}-shift-enter"));
        draw(cx, handle);
        assert!(mode(cx) == Mode::Split);
    }

    #[gpui_kit::test]
    fn a_web_address_pasted_over_words_links_them(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); super::bind_markdown_keys(cx); });
        let source = "Read the guide today.";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("links.md")), source.into(), None, window, cx);
                app.mode = Mode::Edit;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let editor = cx.update(|cx| view.read(cx).documents[0].editor.clone());
        let paste = if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" };
        let at = source.find("guide").unwrap();
        cx.update_window(handle, |_, window, cx| {
            editor.focus_handle(cx).focus(window, cx);
            editor.update(cx, |e, cx| e.set_selected_range(at..at + 5, cx));
        }).unwrap();
        cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(" https://example.com/guide \n".into())));
        cx.simulate_keystrokes(handle, paste);
        draw(cx, handle);
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        assert_eq!(text(cx), "Read the [guide](https://example.com/guide) today.");
        // With nothing selected, the address pastes as text.
        let end = text(cx).len();
        cx.update_window(handle, |_, _, cx| editor.update(cx, |e, cx| e.set_selected_range(end..end, cx))).unwrap();
        cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("https://a.io".into())));
        cx.simulate_keystrokes(handle, paste);
        draw(cx, handle);
        assert!(text(cx).ends_with("today.https://a.io"));
        // Ordinary text over a selection replaces it as usual.
        cx.update_window(handle, |_, _, cx| editor.update(cx, |e, cx| e.set_selected_range(0..4, cx))).unwrap();
        cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("Skim".into())));
        cx.simulate_keystrokes(handle, paste);
        draw(cx, handle);
        assert!(text(cx).starts_with("Skim the [guide]"));
    }

    #[gpui_kit::test]
    fn live_preview_edits_the_page_and_keeps_other_blocks_exact(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "# Plan\n\nPack the  umbrella.\n\n<mark color=\"blue\">kept</mark>  exactly\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("live.md")), source.into(), None, window, cx);
                app.mode = Mode::Read;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        // Into the paragraph, after "Pack the ": type a word.
        let at = source.find("umbrella").unwrap() - 1;
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(at));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, "blue");
        draw(cx, handle);
        assert_eq!(text(cx), source.replace("the  umbrella", "the blue umbrella"));
        // The block written elsewhere is untouched, spacing and all.
        assert!(text(cx).contains("<mark color=\"blue\">kept</mark>  exactly"));
        // Enter starts a new line. Typing fills it.
        cx.simulate_keystrokes(handle, "end enter");
        cx.simulate_input(handle, "Then go.");
        draw(cx, handle);
        assert!(text(cx).contains("the blue umbrella.\nThen go.\n\n<mark"), "{}", text(cx));
        // Backspace at its start joins it back.
        let before_join = text(cx);
        cx.simulate_keystrokes(handle, "home backspace");
        draw(cx, handle);
        assert!(text(cx).contains("the blue umbrella.Then go.\n\n<mark"), "{}", text(cx));
        // Undo the join independently of the preceding typing burst.
        let edited = text(cx);
        let (undo, redo) = if cfg!(target_os = "macos") { ("cmd-z", "cmd-shift-z") } else { ("ctrl-z", "ctrl-y") };
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        assert_eq!(text(cx), before_join);
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), before_join.find("Then go."));
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        assert_eq!(text(cx), source);
        cx.simulate_keystrokes(handle, redo);
        draw(cx, handle);
        assert_eq!(text(cx), before_join);
        cx.simulate_keystrokes(handle, redo);
        draw(cx, handle);
        assert_eq!(text(cx), edited);
        // Focus elsewhere (the sidebar, say): the block shows rendered again.
        assert!(cx.update(|cx| live.read(cx).caret_in_active().is_some()));
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.focus.focus(window, cx))).unwrap();
        for _ in 0..2 { cx.run_until_parked(); draw(cx, handle); }
        assert!(cx.update(|cx| live.read(cx).caret_in_active().is_none()));
    }

    #[gpui_kit::test]
    fn live_preview_picks_and_deletes_images(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Before\n\n![one](a.png)\n\n<img src=\"b.png\" width=\"30%\" />\n\nAfter\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("images.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let picked = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).picked_for_test());
        // A click picks the image; Escape lets it go.
        let first = source.find("![").unwrap();
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.click_block_for_test(first, window, cx))).unwrap();
        draw(cx, handle);
        assert_eq!(picked(cx), Some(first));
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert_eq!(picked(cx), None);
        // Enter under a picked image: a new empty line there, to type on.
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.click_block_for_test(first, window, cx))).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "enter");
        cx.simulate_input(handle, "Caption");
        draw(cx, handle);
        assert_eq!(text(cx), "Before\n\n![one](a.png)\nCaption\n\n<img src=\"b.png\" width=\"30%\" />\n\nAfter\n");
        cx.simulate_keystrokes(handle, "cmd-z");
        draw(cx, handle);
        assert_eq!(text(cx), source);
        // Picked again, Backspace removes it and its blank line.
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.click_block_for_test(first, window, cx))).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), "Before\n\n<img src=\"b.png\" width=\"30%\" />\n\nAfter\n");
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some("Before".len()));
        // Backspace removes the blank row, then picks the image, then removes it.
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            let at = editor.read(cx).value().find("After").unwrap();
            live.update(cx, |live, _| live.set_caret_for_test(at));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), "Before\n\n<img src=\"b.png\" width=\"30%\" />\nAfter\n");
        assert!(picked(cx).is_none());
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert!(picked(cx).is_some());
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), "Before\n\nAfter\n");
        // Undo brings it back.
        cx.simulate_keystrokes(handle, "cmd-z");
        draw(cx, handle);
        assert_eq!(text(cx), "Before\n\n<img src=\"b.png\" width=\"30%\" />\nAfter\n");
    }

    #[gpui_kit::test]
    fn live_backspace_stays_below_stacked_images(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let path = std::env::temp_dir().join(format!("enso-backspace-{}.png", std::process::id()));
        image::RgbImage::new(100, 1200).save(&path).unwrap();
        let first = format!("Before\n\n![first]({})", path.display());
        let stack = format!("{first}\n<img src=\"{}\" width=\"50%\" />", path.display());
        let source = format!("{stack}\n\n\n\n");
        let (handle, _view, live, editor) = open_live(cx, &source, source.len());
        let scroll = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).scroll_for_test().y);
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let caret = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).caret_for_test());
        let (undo, redo) = if cfg!(target_os = "macos") { ("cmd-z", "cmd-shift-z") } else { ("ctrl-z", "ctrl-y") };
        for _ in 0..3 { draw(cx, handle); }
        assert!(scroll(cx) < -px(500.), "the text above the images should be offscreen");
        for remaining in (0..4).rev() {
            let before = scroll(cx);
            cx.simulate_keystrokes(handle, "backspace");
            for _ in 0..3 { draw(cx, handle); }
            assert_eq!(text(cx), format!("{stack}{}", "\n".repeat(remaining)));
            assert_eq!(caret(cx), Some(stack.len() + remaining));
            assert!((scroll(cx) - before).abs() < px(50.), "a single row must not scroll past the images");
        }
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        assert_eq!(text(cx), source);
        assert_eq!(caret(cx), Some(source.len()));
        cx.simulate_keystrokes(handle, redo);
        draw(cx, handle);
        assert_eq!(text(cx), stack);
        assert_eq!(caret(cx), Some(stack.len()));
        // The virtual row under the image is still a safe place to type.
        cx.simulate_input(handle, "Caption");
        draw(cx, handle);
        assert_eq!(text(cx), format!("{stack}\nCaption"));
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        assert_eq!(text(cx), stack);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), stack);
        assert_eq!(cx.update(|cx| live.read(cx).picked_for_test()), Some(first.len() + 1));
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), first);
        assert_eq!(caret(cx), Some(first.len()));
        std::fs::remove_file(path).unwrap();
    }

    #[gpui_kit::test]
    fn live_preview_edits_around_footnotes_and_math(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "So $x^2$ here.[^1]\n\n[^1]: Note.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("math.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(3));
        }).unwrap();
        draw(cx, handle);
        // → once steps over the whole math; typing goes after it.
        cx.simulate_keystrokes(handle, "right");
        cx.simulate_input(handle, "!");
        draw(cx, handle);
        assert_eq!(text(cx), "So $x^2$! here.[^1]\n\n[^1]: Note.\n");
        // ⌘K on it edits its TeX.
        cx.simulate_keystrokes(handle, "left left cmd-k");
        draw(cx, handle);
        let input = cx.update(|cx| live.read(cx).math_input_for_test()).expect("the math card");
        cx.update_window(handle, |_, window, cx| input.update(cx, |input, cx| input.set_value("y_1", window, cx))).unwrap();
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert_eq!(text(cx), "So $y_1$! here.[^1]\n\n[^1]: Note.\n");
        // The footnote's text is typed in after its number.
        let at = text(cx).find("Note").unwrap() + 4;
        cx.update_window(handle, |_, _, cx| live.update(cx, |live, _| live.set_caret_for_test(at))).unwrap();
        cx.simulate_input(handle, "s");
        draw(cx, handle);
        assert_eq!(text(cx), "So $y_1$! here.[^1]\n\n[^1]: Notes.\n");
    }

    #[gpui_kit::test]
    fn live_preview_shows_a_block_as_markdown(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Some **bold** text\n\n$$\nE = mc^2\n$$\n\nAfter\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("raw.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let raw = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).raw_for_test());
        let toggle = if cfg!(target_os = "macos") { "cmd-shift-e" } else { "ctrl-shift-e" };
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("bold").unwrap()));
        }).unwrap();
        draw(cx, handle);
        // ⌘⇧E: the paragraph as its Markdown; typing at the start goes
        // before the `**`, as written.
        cx.simulate_keystrokes(handle, toggle);
        draw(cx, handle);
        assert_eq!(raw(cx), Some(0..18));
        cx.simulate_keystrokes(handle, "left left");
        cx.simulate_input(handle, "_");
        draw(cx, handle);
        assert_eq!(text(cx), "Some _**bold** text\n\n$$\nE = mc^2\n$$\n\nAfter\n");
        assert_eq!(raw(cx), Some(0..19));
        // Again: drawn as before.
        cx.simulate_keystrokes(handle, toggle);
        draw(cx, handle);
        assert_eq!(raw(cx), None);
        // The block math, picked by a click, opens as its Markdown too, and
        // Escape draws it again.
        let math = text(cx).find("$$").unwrap();
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.click_block_for_test(math, window, cx))).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, toggle);
        draw(cx, handle);
        assert_eq!(raw(cx).map(|r| r.start), Some(math));
        cx.simulate_keystrokes(handle, "down");
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-right" } else { "end" });
        cx.simulate_input(handle, "!");
        draw(cx, handle);
        assert_eq!(text(cx), "Some _**bold** text\n\n$$\nE = mc^2!\n$$\n\nAfter\n");
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert_eq!(raw(cx), None);
        // The math's Edit button: its Markdown, the caret on the formula.
        let math = text(cx).find("$$").unwrap();
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.edit_block_for_test(math, window, cx))).unwrap();
        draw(cx, handle);
        assert_eq!(raw(cx).map(|r| r.start), Some(math));
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(math + 3));
        cx.simulate_input(handle, "F = ");
        draw(cx, handle);
        assert!(text(cx).contains("$$\nF = E = mc^2!\n$$"), "{}", text(cx));
        // Undo and redo inside it: it stays shown as Markdown.
        cx.simulate_keystrokes(handle, "cmd-z");
        draw(cx, handle);
        assert!(text(cx).contains("$$\nE = mc^2!\n$$"), "{}", text(cx));
        assert_eq!(raw(cx).map(|r| r.start), Some(math));
        cx.simulate_keystrokes(handle, "cmd-shift-z");
        draw(cx, handle);
        assert!(text(cx).contains("$$\nF = E = mc^2!\n$$"), "{}", text(cx));
        assert_eq!(raw(cx).map(|r| r.start), Some(math));
    }

    #[gpui_kit::test]
    fn live_preview_recolors_highlights(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "A <mark color=\"blue\">noted</mark> word\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("marks.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let card = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).mark_card_for_test());
        // Resting on the highlight shows its colours.
        let on = cx.update(|cx| live.read(cx).mark_point_for_test()).unwrap();
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_event(gpui_kit::MouseMoveEvent { position: on, pressed_button: None, modifiers: gpui_kit::Modifiers::none() });
        draw(cx, handle);
        cx.executor().advance_clock(std::time::Duration::from_millis(900));
        cx.run_until_parked();
        draw(cx, handle);
        assert_eq!(card(cx), Some(true));
        // A swatch rewrites the opening tag only.
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.recolor_for_test(Some(6), window, cx))).unwrap();
        draw(cx, handle);
        assert_eq!(text(cx), "A <mark color=\"#bbf7d0\">noted</mark> word\n");
        // ⌘/ in it: Remove Highlight keeps the text.
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            let at = editor.read(cx).value().find("ted").unwrap();
            live.update(cx, |live, _| live.set_caret_for_test(at));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-/" } else { "ctrl-/" });
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.choose_for_test("Remove Highlight", window, cx))).unwrap();
        draw(cx, handle);
        assert_eq!(text(cx), "A noted word\n");
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some("A no".len()));
    }

    #[gpui_kit::test]
    fn live_preview_actions_fit_what_the_caret_is_in(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Some **bold** words and <mark color=\"#bbf7d0\">marked</mark> text.\n\n- [ ] pack bags\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("actions.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let open = if cfg!(target_os = "macos") { "cmd-/" } else { "ctrl-/" };
        let caret_at = |cx: &mut TestAppContext, needle: &str, offset: usize| {
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                let at = editor.read(cx).value().find(needle).unwrap() + offset;
                live.update(cx, |live, _| live.set_caret_for_test(at));
            }).unwrap();
            draw(cx, handle);
        };
        let menu = |cx: &mut TestAppContext| {
            cx.simulate_keystrokes(handle, open);
            draw(cx, handle);
            cx.update(|cx| live.read(cx).actions_for_test()).expect("the actions menu")
        };
        let choose = |cx: &mut TestAppContext, label: &'static str| {
            cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.choose_for_test(label, window, cx))).unwrap();
            draw(cx, handle);
        };
        let buttons = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).buttons_for_test());
        let press = |cx: &mut TestAppContext, label: &'static str| {
            cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.press_for_test(label, window, cx))).unwrap();
            draw(cx, handle);
        };
        // In bold: the Bold button lit, case, and the line's kinds.
        caret_at(cx, "bold", 2);
        let labels = menu(cx);
        assert!(buttons(cx).contains(&("Bold".to_string(), true)) && buttons(cx).contains(&("Italic".to_string(), false)));
        assert!(labels.contains(&"UPPERCASE".to_string()));
        assert!(labels.contains(&"Remove Bold".to_string()) && !labels.contains(&"Bold".to_string()), "{labels:?}");
        assert!(labels.contains(&"Italic".to_string()) && labels.contains(&"Clear Formatting".to_string()));
        assert!(labels.contains(&"Heading 1".to_string()) && !labels.contains(&"Text".to_string()));
        assert!(!labels.contains(&"Remove Highlight".to_string()));
        press(cx, "Bold");
        assert!(text(cx).starts_with("Some bold words"), "{}", text(cx));
        // Underline on the word, then Clear Formatting takes it off again.
        menu(cx);
        press(cx, "Underline");
        assert!(text(cx).starts_with("Some <u>bold</u> words"), "{}", text(cx));
        menu(cx);
        assert!(buttons(cx).contains(&("Underline".to_string(), true)));
        press(cx, "Clear Formatting");
        assert!(text(cx).starts_with("Some bold words"), "{}", text(cx));
        // A selection: its case.
        cx.update_window(handle, |_, _, cx| {
            let at = editor.read(cx).value().find("words").unwrap();
            live.update(cx, |live, _| live.select_for_test(at..at + 5));
        }).unwrap();
        draw(cx, handle);
        menu(cx);
        choose(cx, "UPPERCASE");
        assert!(text(cx).starts_with("Some bold WORDS and"), "{}", text(cx));
        // In a highlight: its other colours, and Remove Highlight.
        caret_at(cx, "marked", 3);
        let labels = menu(cx);
        assert!(labels.contains(&"Sky".to_string()) && !labels.contains(&"Mint".to_string()), "{labels:?}");
        assert!(labels.contains(&"Custom Background Color…".to_string()));
        // Color opens beside the menu, which stays where it is; Escape goes
        // back to the menu.
        let before = gpui_kit::VisualTestContext::from_window(handle, cx).debug_bounds("live-actions").expect("the menu");
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.open_sub_for_test("Color", window, cx))).unwrap();
        draw(cx, handle);
        let after = gpui_kit::VisualTestContext::from_window(handle, cx).debug_bounds("live-actions").expect("the menu");
        assert_eq!(before, after);
        assert_eq!(cx.update(|cx| live.read(cx).sub_for_test()), Some("Color"));
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert_eq!(cx.update(|cx| live.read(cx).sub_for_test()), None);
        assert!(cx.update(|cx| live.read(cx).actions_for_test()).is_some());
        choose(cx, "Sky");
        assert!(text(cx).contains("<mark color=\"#bfdbfe\">marked</mark>"), "{}", text(cx));
        menu(cx);
        choose(cx, "Remove Highlight");
        assert!(text(cx).contains("and marked text."), "{}", text(cx));
        // A checkbox: done, and into a heading.
        caret_at(cx, "pack", 1);
        let labels = menu(cx);
        assert!(labels.contains(&"Mark as Done".to_string()) && !labels.contains(&"Checkbox".to_string()), "{labels:?}");
        choose(cx, "Mark as Done");
        assert!(text(cx).ends_with("- [x] pack bags\n"), "{}", text(cx));
        menu(cx);
        choose(cx, "Heading 2");
        assert!(text(cx).ends_with("\n\n## pack bags\n"), "{}", text(cx));
        // The block: duplicated, then deleted.
        menu(cx);
        choose(cx, "Duplicate");
        assert!(text(cx).ends_with("## pack bags\n\n## pack bags\n"), "{}", text(cx));
        menu(cx);
        choose(cx, "Delete");
        assert!(text(cx).ends_with("text.\n\n## pack bags\n"), "{}", text(cx));
        // Escape closes the menu and keeps the caret.
        menu(cx);
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert!(cx.update(|cx| live.read(cx).actions_for_test()).is_none());
        assert!(cx.update(|cx| live.read(cx).caret_for_test()).is_some(), "{:?}", cx.update(|cx| live.read(cx).caret_for_test()));
    }

    #[gpui_kit::test]
    fn live_preview_edits_nested_blocks(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "> Intro\n>\n> - one\n\n- Item:\n\n  ```sh\n  cargo run\n  ```\n\n- Quoting:\n\n  > said\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("nested.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let caret_at = |cx: &mut TestAppContext, needle: &str, offset: usize| {
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                let at = editor.read(cx).value().find(needle).unwrap() + offset;
                live.update(cx, |live, _| live.set_caret_for_test(at));
            }).unwrap();
            draw(cx, handle);
        };
        // A list in a quote: Enter makes the next item, still quoted.
        caret_at(cx, "one", 3);
        cx.simulate_keystrokes(handle, "enter");
        cx.simulate_input(handle, "two");
        draw(cx, handle);
        assert!(text(cx).starts_with("> Intro\n>\n> - one\n> - two\n"), "{}", text(cx));
        // Code in an item: a new line keeps the item's indent; Backspace at
        // its start joins it back, indent and all.
        caret_at(cx, "cargo run", 9);
        cx.simulate_keystrokes(handle, "enter");
        cx.simulate_input(handle, "x");
        draw(cx, handle);
        assert!(text(cx).contains("  ```sh\n  cargo run\n  x\n  ```"), "{}", text(cx));
        cx.simulate_keystrokes(handle, "left backspace");
        draw(cx, handle);
        assert!(text(cx).contains("  ```sh\n  cargo runx\n  ```"), "{}", text(cx));
        // A quote in an item: Enter, a new paragraph in it; Backspace at a
        // paragraph's start leaves the quote but stays in the item.
        caret_at(cx, "said", 4);
        cx.simulate_keystrokes(handle, "enter");
        cx.simulate_input(handle, "more");
        draw(cx, handle);
        assert!(text(cx).ends_with("  > said\n  >\n  > more\n"), "{}", text(cx));
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-left" } else { "home" });
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert!(text(cx).ends_with("  > said\n  >\n  more\n"), "{}", text(cx));
    }

    #[gpui_kit::test]
    fn live_preview_enter_adds_empty_lines(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "First\n\nSecond\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("lines.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let caret = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).caret_for_test());
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(5));
        }).unwrap();
        draw(cx, handle);
        // At a line's start, Enter moves the whole line down (a heading
        // stays a heading), an empty line left above it.
        cx.update_window(handle, |_, _, cx| live.update(cx, |live, _| live.set_caret_for_test(source.find("Second").unwrap()))).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert_eq!((text(cx).as_str(), caret(cx)), ("First\n\n\nSecond\n", Some(8)));
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), source);
        cx.update_window(handle, |_, _, cx| live.update(cx, |live, _| live.set_caret_for_test(5))).unwrap();
        draw(cx, handle);
        // Each Enter: one more empty line, the caret on it.
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert_eq!((text(cx).as_str(), caret(cx)), ("First\n\n\nSecond\n", Some(6)));
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert_eq!((text(cx).as_str(), caret(cx)), ("First\n\n\n\nSecond\n", Some(7)));
        // The arrows stop on each empty line.
        let keys = |cx: &mut TestAppContext, keys: &str| {
            cx.simulate_keystrokes(handle, keys);
            draw(cx, handle);
            cx.update(|cx| live.read(cx).caret_for_test())
        };
        // Nothing moves as the caret comes onto an empty line and leaves it.
        let second = |cx: &mut TestAppContext| {
            cx.update(|cx| live.read(cx).text_bounds_for_test(editor.read(cx).value().find("Second").unwrap()).top())
        };
        let on_empty = second(cx);
        assert_eq!(keys(cx, "up"), Some(6));
        assert_eq!(second(cx), on_empty);
        assert_eq!(keys(cx, "up"), Some(0));
        assert_eq!(second(cx), on_empty);
        assert_eq!(keys(cx, "down"), Some(6));
        assert_eq!(keys(cx, "down"), Some(7));
        assert_eq!(keys(cx, "down"), Some(8));
        assert_eq!(keys(cx, "down"), Some(9));
        assert_eq!(keys(cx, "left"), Some(8));
        assert_eq!(keys(cx, "left"), Some(7));
        assert_eq!(keys(cx, "left"), Some(6));
        assert_eq!(keys(cx, "left"), Some(5));
        assert_eq!(keys(cx, "right"), Some(6));
        assert_eq!(keys(cx, "right right right"), Some(9));
        assert_eq!(keys(cx, "left"), Some(8));
        assert_eq!(keys(cx, "left"), Some(7));
        // Typed on the second: the first stays an empty line above it.
        cx.simulate_input(handle, "x");
        draw(cx, handle);
        assert_eq!(text(cx), "First\n\nx\n\nSecond\n");
        // Its letter gone, it's an empty line again; Backspace on an empty
        // line takes just that line.
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!((text(cx).as_str(), caret(cx)), ("First\n\n\n\nSecond\n", Some(7)));
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), "First\n\n\nSecond\n");
        assert_eq!(caret(cx), Some(6));
    }

    #[gpui_kit::test]
    fn right_click_opens_live_formatting_and_preserves_selection(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "First words.\n\nSecond paragraph.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("right-click.md")), source.into(), None, window, cx);
                app
            })
        });
        draw(cx, handle);
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        cx.update_window(handle, |_, window, cx| {
            window.focus(&live.read(cx).focus.clone(), cx);
            live.update(cx, |live, _| live.select_for_test(0..5));
        }).unwrap();
        draw(cx, handle);
        // A right-click elsewhere must still format the selected words.
        let bounds = cx.update(|cx| live.read(cx).drawn_at_for_test(source.find("Second").unwrap())).unwrap();
        let position = gpui_kit::point(bounds.left() + px(4.), bounds.top() + px(4.));
        let right_click = |cx: &mut TestAppContext| {
            let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
            visual.simulate_event(gpui_kit::MouseDownEvent {
                position,
                button: gpui_kit::MouseButton::Right,
                modifiers: gpui_kit::Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            });
            draw(cx, handle);
        };
        right_click(cx);
        assert!(cx.update(|cx| live.read(cx).actions_for_test()).is_some());
        let buttons = cx.update(|cx| live.read(cx).buttons_for_test());
        assert!(buttons.iter().any(|(label, _)| label == "Bold"));
        assert!(buttons.iter().any(|(label, _)| label == "Underline"));
        assert!(cx.update_window(handle, |_, window, cx| live.read(cx).selection_drawn_for_test(window)).unwrap());
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.press_for_test("Bold", window, cx))).unwrap();
        draw(cx, handle);
        assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), "**First** words.\n\nSecond paragraph.\n");
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        // With no selection, right-click places the caret in the clicked line.
        cx.update(|cx| live.update(cx, |live, _| live.set_caret_for_test(0)));
        right_click(cx);
        assert!(cx.update(|cx| live.read(cx).actions_for_test()).is_some());
        assert!(cx.update(|cx| live.read(cx).caret_for_test()).unwrap() >= "**First** words.\n\n".len());
    }

    #[gpui_kit::test]
    fn live_preview_formatting_buttons_know_html_marks(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "<b>Bold</b>, <i>italic</i>, <u>under</u>, <s>struck</s> and ~~gone~~.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("html-marks.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let open = if cfg!(target_os = "macos") { "cmd-/" } else { "ctrl-/" };
        let select = |cx: &mut TestAppContext, word: &str| {
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                let at = editor.read(cx).value().find(word).unwrap();
                live.update(cx, |live, _| live.select_for_test(at..at + word.len()));
            }).unwrap();
            draw(cx, handle);
        };
        let lit = |cx: &mut TestAppContext| -> Vec<String> {
            cx.simulate_keystrokes(handle, open);
            draw(cx, handle);
            cx.update(|cx| live.read(cx).buttons_for_test()).into_iter().filter(|(_, on)| *on).map(|(l, _)| l).collect()
        };
        let press = |cx: &mut TestAppContext, label: &'static str| {
            cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.press_for_test(label, window, cx))).unwrap();
            draw(cx, handle);
        };
        // Each mark, written as HTML or Markdown: its button lit, and
        // pressed, off (the selection kept, and shown while the menu is open).
        for (word, label) in [("Bold", "Bold"), ("italic", "Italic"), ("under", "Underline"), ("struck", "Strikethrough"), ("gone", "Strikethrough")] {
            select(cx, word);
            assert_eq!(lit(cx), vec![label.to_string()], "{word}");
            let drawn = cx.update_window(handle, |_, window, cx| live.read(cx).selection_drawn_for_test(window)).unwrap();
            assert!(drawn, "the selection stays drawn while the menu is open");
            press(cx, label);
        }
        assert_eq!(text(cx), "Bold, italic, under, struck and gone.\n");
        // ⌘B with the menu open: its Bold button follows.
        select(cx, "italic");
        assert!(lit(cx).is_empty());
        cx.simulate_keystrokes(handle, "cmd-b");
        draw(cx, handle);
        assert_eq!(text(cx), "Bold, **italic**, under, struck and gone.\n");
        assert!(cx.update(|cx| live.read(cx).buttons_for_test()).contains(&("Bold".to_string(), true)));
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        // And on again, as Markdown.
        select(cx, "struck");
        assert!(lit(cx).is_empty());
        press(cx, "Strikethrough");
        assert_eq!(text(cx), "Bold, **italic**, under, ~~struck~~ and gone.\n");
    }

    #[gpui_kit::test]
    fn live_preview_finds_and_jumps_on_the_page(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "# Plan\n\nFind the **word** here.\n\n## Later\n\nAnd the word again.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("find.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        // Find: both matches on the page, the first the current one.
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.open_page_find(window, cx))).unwrap();
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).page_find.is_some()));
        cx.simulate_input(handle, "word");
        draw(cx, handle);
        cx.run_until_parked();
        let first = source.find("word").unwrap();
        let second = source.rfind("word").unwrap();
        assert_eq!(cx.update(|cx| live.read(cx).found_for_test()), (vec![first..first + 4, second..second + 4], Some(0)));
        cx.update(|cx| view.update(cx, |app, cx| app.page_find_step(1, cx)));
        assert_eq!(cx.update(|cx| live.read(cx).found_for_test()).1, Some(1));
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.close_page_find(window, cx))).unwrap();
        assert!(cx.update(|cx| live.read(cx).found_for_test()).0.is_empty());
        // The outline: the caret on the heading.
        let id = cx.update(|_| editor.entity_id());
        let later = source.find("## Later").unwrap();
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.jump_to_heading(id, later, window, cx))).unwrap();
        draw(cx, handle);
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(later + 3));
    }

    #[gpui_kit::test]
    fn live_preview_colors_text(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Some plain words.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("colors.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let open = if cfg!(target_os = "macos") { "cmd-/" } else { "ctrl-/" };
        let menu = |cx: &mut TestAppContext| {
            cx.simulate_keystrokes(handle, open);
            draw(cx, handle);
            cx.update(|cx| live.read(cx).actions_for_test()).expect("the actions menu")
        };
        let choose = |cx: &mut TestAppContext, label: &'static str| {
            cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.choose_for_test(label, window, cx))).unwrap();
            draw(cx, handle);
        };
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.select_for_test(5..10));
        }).unwrap();
        draw(cx, handle);
        // A colour on the selection, another instead, then the page's own.
        let labels = menu(cx);
        assert!(labels.contains(&"Blue Text".to_string()) && !labels.contains(&"Default Text".to_string()), "{labels:?}");
        choose(cx, "Blue Text");
        assert_eq!(text(cx), "Some <span style=\"color: #337ea9\">plain</span> words.\n");
        let labels = menu(cx);
        assert!(labels.contains(&"Default Text".to_string()) && !labels.contains(&"Blue Text".to_string()), "{labels:?}");
        choose(cx, "Red Text");
        assert_eq!(text(cx), "Some <span style=\"color: #d44c47\">plain</span> words.\n");
        menu(cx);
        choose(cx, "Default Text");
        assert_eq!(text(cx), source);
        // Custom: the card, and a colour from its picker.
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.select_for_test(5..10));
        }).unwrap();
        draw(cx, handle);
        menu(cx);
        choose(cx, "Custom Text Color…");
        cx.update_window(handle, |_, window, cx| {
            live.update(cx, |live, cx| live.pick_text_color_for_test(gpui_kit::rgb(0x123456).into(), window, cx))
        })
        .unwrap();
        draw(cx, handle);
        assert_eq!(text(cx), "Some <span style=\"color: #123456\">plain</span> words.\n");
        // An image in the text: its size from the menu, as <img width>.
        let picture = "Text ![p](a.png) here\n";
        cx.update_window(handle, |_, window, cx| editor.update(cx, |e, cx| e.set_value(picture, window, cx))).unwrap();
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(picture.find(" here").unwrap()));
        }).unwrap();
        draw(cx, handle);
        let labels = menu(cx);
        assert!(labels.contains(&"Medium".to_string()) && !labels.contains(&"Default Size".to_string()), "{labels:?}");
        choose(cx, "Medium");
        assert_eq!(text(cx), "Text <img src=\"a.png\" alt=\"p\" width=\"240\" /> here\n");
        let labels = menu(cx);
        assert!(labels.contains(&"Default Size".to_string()) && !labels.contains(&"Medium".to_string()), "{labels:?}");
        choose(cx, "Full Width");
        assert_eq!(text(cx), "Text <img src=\"a.png\" alt=\"p\" width=\"100%\" /> here\n");
        cx.simulate_keystrokes(handle, "escape");
        // Resting the pointer on it: its handles; the right one dragged
        // 100px left makes it 100px narrower.
        let on = cx.update(|cx| live.read(cx).image_point_for_test()).expect("the image");
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_event(gpui_kit::MouseMoveEvent { position: on, pressed_button: None, modifiers: gpui_kit::Modifiers::none() });
        draw(cx, handle);
        let rect = cx.update(|cx| live.read(cx).hovered_image_for_test()).expect("the image's handles");
        // Its toolbar too: the same one as an image's on its own line.
        assert!(gpui_kit::VisualTestContext::from_window(handle, cx).debug_bounds("image-edit-button").is_some());
        let grip = gpui_kit::point(rect.right() - gpui_kit::px(6.), rect.top() + gpui_kit::px(4.));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_event(gpui_kit::MouseDownEvent { position: grip, button: gpui_kit::MouseButton::Left, modifiers: gpui_kit::Modifiers::none(), click_count: 1, first_mouse: false });
        visual.simulate_event(gpui_kit::MouseMoveEvent { position: gpui_kit::point(grip.x - gpui_kit::px(100.), grip.y), pressed_button: Some(gpui_kit::MouseButton::Left), modifiers: gpui_kit::Modifiers::none() });
        visual.simulate_event(gpui_kit::MouseUpEvent { position: gpui_kit::point(grip.x - gpui_kit::px(100.), grip.y), button: gpui_kit::MouseButton::Left, modifiers: gpui_kit::Modifiers::none(), click_count: 1 });
        draw(cx, handle);
        let narrower = (f32::from(rect.size.width) - 100.).round() as i32;
        let written: i32 = text(cx).split("width=\"").nth(1).and_then(|w| w.split('"').next()).and_then(|w| w.parse().ok()).unwrap_or(-1);
        assert!((written - narrower).abs() <= 1, "{} vs {narrower}", text(cx));
        let on = cx.update(|cx| live.read(cx).image_point_for_test()).unwrap();
        visual.simulate_mouse_move(on, None, Default::default());
        for _ in 0..2 { draw(cx, handle); }
        let reset = visual.debug_bounds("image-full-width-button").unwrap().center();
        visual.simulate_mouse_move(reset, None, Default::default());
        visual.simulate_click(reset, Default::default());
        for _ in 0..2 { draw(cx, handle); }
        assert_eq!(text(cx), "Text <img src=\"a.png\" alt=\"p\" width=\"100%\" /> here\n");
        assert!(visual.debug_bounds("image-full-width-button").is_none());
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            let at = editor.read(cx).value().find(" here").unwrap();
            live.update(cx, |live, _| live.set_caret_for_test(at));
        }).unwrap();
        draw(cx, handle);
        menu(cx);
        choose(cx, "Default Size");
        assert_eq!(text(cx), picture);
    }

    #[gpui_kit::test]
    fn zoom_keys_set_the_reading_size(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::settings::init(cx);
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("zoom.md")), "# Zoom\n".into(), None, window, cx);
                app
            })
        });
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Read, window, cx))).unwrap();
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let size = |cx: &mut TestAppContext| cx.update(|cx| crate::typography::current(cx).size);
        let key = |k: &str| if cfg!(target_os = "macos") { format!("cmd-{k}") } else { format!("ctrl-{k}") };
        let start = size(cx);
        cx.simulate_keystrokes(handle, &key("="));
        assert_eq!(size(cx), start + 1);
        cx.simulate_keystrokes(handle, &key("-"));
        cx.simulate_keystrokes(handle, &key("-"));
        assert_eq!(size(cx), start - 1);
        cx.simulate_keystrokes(handle, &key("0"));
        assert_eq!(size(cx), 16);
    }

    #[gpui_kit::test]
    fn view_is_the_live_page_and_split_pairs_it_with_the_editor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "# Title\n\nSome text.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("modes.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        // View: the live page, typed in.
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Read, window, cx))).unwrap();
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("text").unwrap() + 4));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, "!");
        draw(cx, handle);
        assert_eq!(text(cx), "# Title\n\nSome text!.\n");
        // Cmd/Ctrl+E on the page: Edit (not a format on the text).
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-e" } else { "ctrl-e" });
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).mode == Mode::Edit && !view.read(cx).live_view(cx)));
        assert_eq!(text(cx), "# Title\n\nSome text!.\n");
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Split, window, cx))).unwrap();
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).mode == Mode::Split && view.read(cx).live_view(cx)));
        // Typed in the editor beside it: the page follows, and undo on
        // the page takes it back (one history for the note).
        cx.update_window(handle, |_, window, cx| editor.update(cx, |e, cx| {
            let end = e.value().len();
            e.set_selected_range(end..end, cx);
            e.replace("More.\n".to_string(), window, cx);
        })).unwrap();
        draw(cx, handle);
        assert!(text(cx).ends_with("Some text!.\nMore.\n"));
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
        }).unwrap();
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" });
        draw(cx, handle);
        assert_eq!(text(cx), "# Title\n\nSome text!.\n");
        // A click on the page: the editor's caret goes to the same place.
        let title = cx.update(|cx| live.read(cx).text_bounds_for_test(2));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_click(gpui_kit::point(title.left() + gpui_kit::px(1.), title.center().y), gpui_kit::Modifiers::default());
        draw(cx, handle);
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| editor.read(cx).cursor()), 2);
        // Its Markdown is filled in the editor for a second.
        assert!(cx.update(|cx| view.read(cx).editor_flash.is_some()));
        cx.executor().advance_clock(std::time::Duration::from_millis(1100));
        cx.run_until_parked();
        assert!(cx.update(|cx| view.read(cx).editor_flash.is_none()));
        // The Markdown is beside the page: Cmd/Ctrl+Shift+E doesn't show it
        // in the page too.
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-shift-e" } else { "ctrl-shift-e" });
        draw(cx, handle);
        assert_eq!(cx.update(|cx| live.read(cx).raw_for_test()), None);
    }

    #[gpui_kit::test]
    fn live_preview_types_into_an_empty_code_block_and_undoes_in_place(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Before\n\n```\n```\n\nAfter\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("empty-code.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("```\n\n").unwrap()));
        }).unwrap();
        draw(cx, handle);
        // Typed in: on its own line, the fence kept.
        cx.simulate_input(handle, "lol");
        draw(cx, handle);
        assert_eq!(text(cx), "Before\n\n```\nlol\n```\n\nAfter\n");
        cx.simulate_input(handle, "!");
        draw(cx, handle);
        assert_eq!(text(cx), "Before\n\n```\nlol!\n```\n\nAfter\n");
        // Undo: the note as it was, the editor's caret where the change was
        // (not at the top).
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" });
        draw(cx, handle);
        assert_eq!(text(cx), source);
        assert_eq!(cx.update(|cx| editor.read(cx).cursor()), source.find("```\n\n").unwrap());
    }

    #[gpui_kit::test]
    fn dragging_an_image_handle_is_not_a_click_on_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Before\n\n<img src=\"b.png\" alt=\"b\" width=\"50%\" />\n\nAfter\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("drag.md")), source.into(), None, window, cx);
                app
            })
        });
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Split, window, cx))).unwrap();
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let cursor = cx.update(|cx| editor.read(cx).cursor());
        let scrolled = cx.update(|cx| live.read(cx).scroll_for_test());
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let grip = visual.debug_bounds("image-handle-right").expect("the image's handle").center();
        let to = gpui_kit::point(grip.x - gpui_kit::px(60.), grip.y);
        visual.simulate_event(gpui_kit::MouseDownEvent { position: grip, button: gpui_kit::MouseButton::Left, modifiers: gpui_kit::Modifiers::none(), click_count: 1, first_mouse: false });
        visual.simulate_event(gpui_kit::MouseMoveEvent { position: to, pressed_button: Some(gpui_kit::MouseButton::Left), modifiers: gpui_kit::Modifiers::none() });
        visual.simulate_event(gpui_kit::MouseUpEvent { position: to, button: gpui_kit::MouseButton::Left, modifiers: gpui_kit::Modifiers::none(), click_count: 1 });
        draw(cx, handle);
        cx.run_until_parked();
        // Not picked, and Split's editor stays where it was, unhighlighted.
        assert_eq!(cx.update(|cx| live.read(cx).picked_for_test()), None);
        assert!(cx.update(|cx| view.read(cx).editor_flash.is_none()));
        let _ = cursor;
        // The new width is written; the page doesn't jump to it.
        let text = cx.update(|cx| editor.read(cx).value().to_string());
        assert!(!text.contains("width=\"50%\""), "{text}");
        assert_eq!(cx.update(|cx| live.read(cx).scroll_for_test()), scrolled);
    }

    #[gpui_kit::test]
    fn the_page_keeps_its_place_when_a_block_above_changes_length(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let mut source = String::from("<img src=\"a.png\" alt=\"a\" width=\"50%\" />\n\n");
        for n in 0..80 {
            source.push_str(&format!("Paragraph {n} with some words in it.\n\n"));
        }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("long.md")), source.clone().into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        cx.update(|cx| live.read(cx).set_scroll_for_test(gpui_kit::px(600.)));
        draw(cx, handle);
        let before = cx.update(|cx| live.read(cx).scroll_for_test());
        // The image above resized: its Markdown a few letters longer.
        cx.update_window(handle, |_, window, cx| editor.update(cx, |e, cx| {
            let at = e.value().find("50%").unwrap();
            e.set_selected_range(at..at + 3, cx);
            e.replace("37.25%".to_string(), window, cx);
        })).unwrap();
        draw(cx, handle);
        draw(cx, handle);
        assert_eq!(cx.update(|cx| live.read(cx).scroll_for_test()), before);
    }

    #[gpui_kit::test]
    fn resizing_a_loaded_image_keeps_the_page_in_place(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let dir = std::env::temp_dir().join(format!("enso-resize-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let picture = image::RgbImage::from_pixel(400, 4000, image::Rgb([180, 120, 60]));
        picture.save(dir.join("pic.png")).unwrap();
        let mut source = String::new();
        for n in 0..30 {
            source.push_str(&format!("Before {n} with some words in it.\n\n"));
        }
        source.push_str("<img src=\"pic.png\" alt=\"pic\" width=\"50%\" />\n\n");
        for n in 0..30 {
            source.push_str(&format!("After {n} with some words in it.\n\n"));
        }
        let path = dir.join("note.md");
        std::fs::write(&path, &source).unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(path.clone()), source.clone().into(), None, window, cx);
                app
            })
        });
        // Split, the editor's caret far from the image (at the top).
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Split, window, cx))).unwrap();
        for _ in 0..6 { draw(cx, handle); cx.run_until_parked(); }
        let live = cx.update(|cx| view.read(cx).documents[0].live.clone().unwrap());
        let editor = cx.update(|cx| view.read(cx).documents[0].editor.clone());
        cx.update(|cx| editor.update(cx, |e, cx| e.set_selected_range(0..0, cx)));
        cx.run_until_parked();
        // Only the top portion of this tall image is in the viewport.
        let top = gpui_kit::VisualTestContext::from_window(handle, cx).debug_bounds("image-frame").expect("the image").top();
        cx.update(|cx| live.read(cx).set_scroll_for_test(top - gpui_kit::px(200.)));
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let before = cx.update(|cx| live.read(cx).scroll_for_test());
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        let frame = visual.debug_bounds("image-frame").unwrap();
        let viewport = cx.update(|cx| live.read(cx).view_for_test());
        assert!(frame.center().y > viewport.bottom(), "{frame:?} in {viewport:?}");
        let grip = gpui_kit::point(frame.right() - gpui_kit::px(6.), frame.top() + gpui_kit::px(12.));
        visual.simulate_event(gpui_kit::MouseDownEvent { position: grip, button: gpui_kit::MouseButton::Left, modifiers: gpui_kit::Modifiers::none(), click_count: 1, first_mouse: false });
        for step in 1..=6 {
            let at = gpui_kit::point(grip.x - gpui_kit::px(20. * step as f32), grip.y);
            visual.simulate_event(gpui_kit::MouseMoveEvent { position: at, pressed_button: Some(gpui_kit::MouseButton::Left), modifiers: gpui_kit::Modifiers::none() });
            draw(cx, handle);
            assert_eq!(cx.update(|cx| live.read(cx).scroll_for_test()), before, "while dragging (step {step})");
            visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        }
        let end = gpui_kit::point(grip.x - gpui_kit::px(120.), grip.y);
        visual.simulate_event(gpui_kit::MouseUpEvent { position: end, button: gpui_kit::MouseButton::Left, modifiers: gpui_kit::Modifiers::none(), click_count: 1 });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        assert_eq!(cx.update(|cx| live.read(cx).scroll_for_test()), before, "after letting go");
        assert!(!cx.update(|cx| editor.read(cx).value().contains("width=\"50%\"")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn split_brings_the_clicked_markdown_well_into_the_editor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let mut source = String::new();
        for n in 0..120 {
            source.push_str(&format!("Line {n} of the note.\n\n"));
        }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("centre.md")), source.clone().into(), None, window, cx);
                app
            })
        });
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Split, window, cx))).unwrap();
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        // The page scrolled to line 80, and it clicked.
        let at = source.find("Line 80 ").unwrap();
        cx.update(|cx| live.update(cx, |live, cx| live.reveal_source(at, cx)));
        for _ in 0..2 { draw(cx, handle); cx.run_until_parked(); }
        let line = cx.update(|cx| live.read(cx).text_bounds_for_test(at));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_click(gpui_kit::point(line.left() + gpui_kit::px(2.), line.center().y), gpui_kit::Modifiers::default());
        // One frame: it's there at once, not at an edge first.
        cx.run_until_parked();
        draw(cx, handle);
        // The editor's caret is on it, well inside the editor, not at an edge.
        assert_eq!(cx.update(|cx| editor.read(cx).cursor()), at);
        let (caret, view) = cx.update(|cx| {
            let e = editor.read(cx);
            let (caret, _) = e.cursor_layout().expect("the caret laid out");
            (caret.center().y + e.scroll_offset().y, e.input_bounds())
        });
        let (top, height) = (view.top(), view.size.height);
        assert!(caret > top + height * 0.15 && caret < top + height * 0.85, "caret {caret:?} in {view:?}");
    }

    #[gpui_kit::test]
    #[ignore]
    fn timing_a_large_live_page(cx: &mut TestAppContext) {
        let opening = std::time::Instant::now();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let unit = "# Heading\n\nSome **bold** and *italic* text with a [link](https://x.y) and `code`.\n\n- [ ] a task\n- item two\n\n> a quote\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n\n";
        let kb: usize = std::env::var("ENSO_KB").ok().and_then(|v| v.parse().ok()).unwrap_or(256);
        let source = unit.repeat(kb * 1024 / unit.len());
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("big.md")), source.clone().into(), None, window, cx);
                app
            })
        });
        eprintln!("{kb} KB: test window and document setup {:?}", opening.elapsed());
        let started = std::time::Instant::now();
        draw(cx, handle);
        eprintln!("{kb} KB: first draw {:?}", started.elapsed());
        let started = std::time::Instant::now();
        draw(cx, handle);
        eprintln!("{kb} KB: next draw {:?}", started.elapsed());
        let live = cx.update(|cx| view.read(cx).documents[0].live.clone());
        eprintln!("live page: {}", live.is_some());
        let live = live.unwrap();
        for _ in 0..2 {
            let started = std::time::Instant::now();
            cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.toggle_task_for_test(2, window, cx))).unwrap();
            draw(cx, handle);
            eprintln!("{kb} KB: checkbox edit and draw {:?}", started.elapsed());
        }
        assert_eq!(cx.update(|cx| view.read(cx).documents[0].editor.read(cx).value().to_string()), source);

        // Measure synchronous text entry and layout, excluding OS input and GPU presentation.
        let at = source.find("Some").unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.focus(&live.read(cx).focus.clone(), cx);
            live.update(cx, |live, _| live.set_caret_for_test(at));
        }).unwrap();
        draw(cx, handle);
        let started = std::time::Instant::now();
        for ch in ["T", "y", "p", "e"] {
            cx.simulate_input(handle, ch);
            draw(cx, handle);
        }
        eprintln!("{kb} KB: per keystroke and draw {:?}", started.elapsed() / 4);
        let edited = cx.update(|cx| view.read(cx).documents[0].editor.read(cx).value().to_string());
        assert_eq!(&edited[at..at + 8], "TypeSome");

        let position = cx.update(|cx| live.read(cx).view_for_test().center());
        let started = std::time::Instant::now();
        for _ in 0..10 {
            gpui_kit::VisualTestContext::from_window(handle, cx).simulate_event(gpui_kit::ScrollEvent {
                position,
                delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-120.))),
                ..Default::default()
            });
            draw(cx, handle);
        }
        eprintln!("{kb} KB: per scroll and draw {:?}", started.elapsed() / 10);
        assert!(cx.update(|cx| live.read(cx).scroll_for_test().y) < px(0.));
    }

    #[gpui_kit::test]
    fn long_live_pages_keep_the_visible_block_through_edits_and_layout_changes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let mut source = String::new();
        for n in 0..600 {
            source.push_str(&format!("Paragraph {n:04}. {}\n\n", "Some text to wrap. ".repeat(n % 7 + 1)));
        }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("heights.md")), source.clone(), None, window, cx);
                app
            })
        });
        let settle = |cx: &mut TestAppContext| { for _ in 0..5 { draw(cx, handle); } };
        settle(cx);
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let target = source.find("Paragraph 0448.").unwrap();
        assert!(!cx.update(|cx| view.read(cx).documents[0].preview_loaded), "the live page must not build a duplicate classic preview");
        cx.update(|cx| live.update(cx, |live, cx| live.reveal_source(target, cx)));
        settle(cx);
        let original = cx.update(|cx| live.read(cx).drawn_at_for_test(target)).unwrap();
        let prefix = "# Inserted Above\n\n".repeat(50);
        for value in [format!("{prefix}{source}"), source.clone(), source.replacen("Some text to wrap.", &"Changed above. ".repeat(100), 1)] {
            let target = value.find("Paragraph 0448.").unwrap();
            cx.update_window(handle, |_, window, cx| editor.update(cx, |editor, cx| editor.set_value(value, window, cx))).unwrap();
            settle(cx);
            let bounds = cx.update(|cx| live.read(cx).drawn_at_for_test(target)).expect("the reading position stays drawn");
            assert!((bounds.top() - original.top()).abs() < px(2.), "{bounds:?} shifted from {original:?}");
        }
        // New font metrics and wrapping must replace old measurements, while
        // retaining the same part of the note in view.
        let first = cx.update(|cx| live.read(cx).first_visible_for_test()).unwrap();
        cx.update(|cx| crate::typography::set(crate::typography::ReadingStyle {
            font: crate::typography::ReadingFont::Mono, size: 24,
        }, false, cx).unwrap());
        settle(cx);
        let target = cx.update(|cx| editor.read(cx).value().find("Paragraph 0448.").unwrap());
        let zoomed = cx.update(|cx| live.read(cx).drawn_at_for_test(target)).expect("zoom preserves the reading position");
        assert!(zoomed.size.height > original.size.height);
        cx.simulate_window_resize(handle, size(px(520.), px(700.)));
        settle(cx);
        let bounds = cx.update(|cx| live.read(cx).drawn_at_for_test(first)).expect("resize preserves the reading position");
        let viewport = cx.update(|cx| live.read(cx).view_for_test());
        assert!(bounds.top() < viewport.bottom() && bounds.bottom() > viewport.top(), "{bounds:?} outside {viewport:?}");
        // Split can request navigation immediately after an editor change,
        // before a frame has rebuilt the cache for the changed source.
        let value = cx.update(|cx| format!("# Added Before A Jump\n\n{}", editor.read(cx).value()));
        let target = value.find("Paragraph 0200.").unwrap();
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.set_value(value, window, cx));
            live.update(cx, |live, cx| live.reveal_source(target, cx));
        }).unwrap();
        settle(cx);
        let bounds = cx.update(|cx| live.read(cx).drawn_at_for_test(target)).expect("an immediate jump uses the rebuilt cache");
        assert!(bounds.top() >= viewport.top() && bounds.top() + px(30.) < viewport.bottom(), "the target line in {bounds:?} outside {viewport:?}");
    }

    #[gpui_kit::test]
    fn a_long_page_draws_what_is_near_the_screen(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let mut source = String::new();
        for n in 0..1500 {
            source.push_str(&format!("Paragraph {n} of a long note.\n\n"));
        }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("long-page.md")), source.clone().into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let live = cx.update(|cx| view.read(cx).documents[0].live.clone().unwrap());
        let near = source.find("Paragraph 3 ").unwrap();
        let far = source.find("Paragraph 1400 ").unwrap();
        // The top is drawn; far below isn't.
        assert!(cx.update(|cx| live.read(cx).drawn_at_for_test(near)).is_some());
        assert!(cx.update(|cx| live.read(cx).drawn_at_for_test(far)).is_none());
        // Brought into view (Find, the outline, Split): it's drawn, on screen.
        cx.update(|cx| live.update(cx, |live, cx| live.reveal_source(far, cx)));
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let bounds = cx.update(|cx| live.read(cx).drawn_at_for_test(far)).expect("drawn once brought into view");
        let view_bounds = cx.update(|cx| live.read(cx).view_for_test());
        assert!(bounds.top() >= view_bounds.top() && bounds.bottom() <= view_bounds.bottom(), "{bounds:?} in {view_bounds:?}");
        assert!(cx.update(|cx| live.read(cx).drawn_at_for_test(near)).is_none());
        // Find returns to an unmounted block with one jump too.
        cx.update(|cx| live.update(cx, |live, cx| live.show_found(vec![near..near + 9], Some(0), cx)));
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let bounds = cx.update(|cx| live.read(cx).drawn_at_for_test(near)).expect("Find draws the target");
        assert!(bounds.top() >= view_bounds.top() && bounds.bottom() <= view_bounds.bottom(), "{bounds:?} in {view_bounds:?}");
        assert!(cx.update(|cx| live.read(cx).drawn_at_for_test(far)).is_none());
    }

    #[gpui_kit::test]
    fn live_preview_edits_inline_html_and_entities(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "A <mark>note</mark> &amp; <b>bold</b>\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("html.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        // Typed inside the highlight: the tags stay as written.
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("te</mark>").unwrap()));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, "X");
        draw(cx, handle);
        assert_eq!(text(cx), "A <mark>noXte</mark> &amp; <b>bold</b>\n");
        // From the line's end, Backspace takes letters out of the bold and
        // the tags stay.
        cx.simulate_keystrokes(handle, "cmd-right backspace backspace");
        draw(cx, handle);
        assert_eq!(text(cx), "A <mark>noXte</mark> &amp; <b>bo</b>\n");
        // The entity goes as one letter.
        cx.simulate_keystrokes(handle, "backspace backspace backspace backspace");
        draw(cx, handle);
        assert_eq!(text(cx), "A <mark>noXte</mark> \n");
    }

    #[gpui_kit::test]
    fn live_preview_edits_formatted_text_as_drawn(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "# Title\n\nSome __bold__ words.\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("wysiwyg.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let caret_at = |cx: &mut TestAppContext, at: usize| {
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                live.update(cx, |live, _| live.set_caret_for_test(at));
            }).unwrap();
            draw(cx, handle);
        };
        // Inside the bold (after "bo"): what's typed is bold, and `__` stays `__`.
        caret_at(cx, source.find("ld__").unwrap());
        cx.simulate_input(handle, "X");
        draw(cx, handle);
        assert_eq!(text(cx), "# Title\n\nSome __boXld__ words.\n");
        // Enter there: the bold closes before the break and reopens after it.
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert_eq!(text(cx), "# Title\n\nSome __boX__\n__ld__ words.\n");
        // Backspace at a heading's start makes it a paragraph.
        caret_at(cx, 2);
        cx.simulate_keystrokes(handle, "home backspace");
        draw(cx, handle);
        assert!(text(cx).starts_with("Title\n\nSome"), "{}", text(cx));
        // A new paragraph typed as `## ` becomes a heading.
        let end = text(cx).len();
        caret_at(cx, end);
        cx.simulate_input(handle, "## Next");
        draw(cx, handle);
        assert!(text(cx).ends_with("words.\n## Next") || text(cx).ends_with("words.\n\n## Next"), "{:?}", text(cx));
    }

    #[gpui_kit::test]
    fn live_preview_lists_edit_like_a_document(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Packing:\n\n- [ ] bags\n- [x] tickets\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("list.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        // Type at the end of "bags", then Enter: a new, unticked item.
        let at = source.find("bags").unwrap() + 4;
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(at));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, " and coat");
        cx.simulate_keystrokes(handle, "enter");
        cx.simulate_input(handle, "map");
        draw(cx, handle);
        assert_eq!(text(cx), "Packing:\n\n- [ ] bags and coat\n- [ ] map\n- [x] tickets\n");
        // Tab nests it under the item above; Shift+Tab brings it back.
        cx.simulate_keystrokes(handle, "tab");
        draw(cx, handle);
        assert!(text(cx).contains("coat\n  - [ ] map\n"), "{}", text(cx));
        cx.simulate_keystrokes(handle, "shift-tab");
        draw(cx, handle);
        assert!(text(cx).contains("coat\n- [ ] map\n"), "{}", text(cx));
        // The checkbox ticks the item, the caret stays in the text.
        let _ = handle.update(cx, |_, window, cx| live.update(cx, |live, cx| live.toggle_task_for_test(2, window, cx)));
        draw(cx, handle);
        assert!(text(cx).contains("- [x] map\n"), "{}", text(cx));
        // Backspace at its start joins it to the item above.
        cx.simulate_keystrokes(handle, "home backspace");
        draw(cx, handle);
        assert!(text(cx).contains("- [ ] bags and coatmap\n- [x] tickets"), "{}", text(cx));
        // Enter on a new, empty item ends the list: a paragraph follows.
        cx.simulate_keystrokes(handle, "end enter enter");
        cx.simulate_input(handle, "Done.");
        draw(cx, handle);
        assert!(text(cx).contains("coatmap\n\nDone.\n- [x] tickets") || text(cx).contains("coatmap\n\nDone."), "{}", text(cx));
    }

    #[gpui_kit::test]
    fn live_preview_word_and_line_keys_and_trailing_spaces(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Pack the **blue** umbrella\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("keys.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let caret = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).caret_in_active());
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test("Pack the **blue** umbrella".len()));
        }).unwrap();
        draw(cx, handle);
        let (word, line, word_left) = if cfg!(target_os = "macos") {
            ("alt-backspace", "cmd-backspace", "alt-left")
        } else {
            ("ctrl-backspace", "ctrl-backspace", "ctrl-left")
        };
        // A space at the end shows: the caret moves past it.
        cx.simulate_input(handle, " ");
        draw(cx, handle);
        assert_eq!(caret(cx), Some("Pack the blue umbrella ".len()));
        // Word back: "umbrella " goes; again: the bold word goes with its `**`.
        cx.simulate_keystrokes(handle, word);
        draw(cx, handle);
        assert_eq!(text(cx), "Pack the **blue** \n");
        cx.simulate_keystrokes(handle, word);
        draw(cx, handle);
        assert_eq!(text(cx), "Pack the \n");
        // Word left lands at the word's start.
        cx.simulate_keystrokes(handle, word_left);
        assert_eq!(caret(cx), Some("Pack ".len()));
        if cfg!(target_os = "macos") {
            // ⌘⌫ deletes back to the line's start.
            cx.simulate_keystrokes(handle, "alt-right alt-right");
            draw(cx, handle);
            cx.simulate_keystrokes(handle, line);
            draw(cx, handle);
            assert_eq!(text(cx).trim_end(), "");
        }
    }

    #[gpui_kit::test]
    fn live_preview_slash_opens_the_insert_menu_in_place(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            super::bind_markdown_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Shopping\n\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("slash.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        // An empty line after the paragraph.
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.len()));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, "/");
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).palette.is_some()));
        cx.simulate_input(handle, "checkbox");
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "enter");
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        assert!(cx.update(|cx| view.read(cx).palette.is_none()));
        assert!(text(cx).contains("- [ ] "), "{:?}", text(cx));
        // Typing goes on in the new checkbox.
        cx.simulate_input(handle, "milk");
        draw(cx, handle);
        assert!(text(cx).contains("- [ ] milk"), "{:?}", text(cx));
    }

    #[gpui_kit::test]
    fn live_preview_selects_types_over_copies_and_pastes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "First line here\n\nSecond **bold** line\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("select.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let mac = cfg!(target_os = "macos");
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test("First line here".len()));
        }).unwrap();
        draw(cx, handle);
        // Shift+← four times selects "here"; typing replaces it.
        cx.simulate_keystrokes(handle, "shift-left shift-left shift-left shift-left");
        assert!(cx.update(|cx| live.read(cx).has_selection()));
        cx.simulate_input(handle, "now");
        draw(cx, handle);
        assert_eq!(text(cx), "First line now\n\nSecond **bold** line\n");
        // Select through the empty row and into the second line.
        cx.simulate_keystrokes(handle, "shift-down shift-down");
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert!(text(cx).starts_with("First line now") && !text(cx).contains("\n\nSecond"), "{:?}", text(cx));
        // ⌘A selects the line first; again, the whole page. Then copy: the
        // Markdown goes to the clipboard.
        cx.simulate_keystrokes(handle, if mac { "cmd-a cmd-c" } else { "ctrl-a ctrl-c" });
        let line = cx.update(|cx| cx.read_from_clipboard().and_then(|i| i.text())).unwrap_or_default();
        assert_eq!(line, text(cx).lines().next().unwrap_or_default());
        cx.simulate_keystrokes(handle, if mac { "cmd-a cmd-c" } else { "ctrl-a ctrl-c" });
        let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|i| i.text())).unwrap_or_default();
        assert_eq!(copied, text(cx).trim_end());
        // Cut it all, then paste it back.
        cx.simulate_keystrokes(handle, if mac { "cmd-x" } else { "ctrl-x" });
        draw(cx, handle);
        assert_eq!(text(cx).trim(), "");
        cx.simulate_keystrokes(handle, if mac { "cmd-v" } else { "ctrl-v" });
        draw(cx, handle);
        assert_eq!(text(cx).trim_end(), copied);
    }

    #[gpui_kit::test]
    fn live_preview_edits_quotes_and_code_in_place(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "> Quote one\n\n```rust\nlet a = 1;\n```";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("blocks.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let caret_at = |cx: &mut TestAppContext, at: usize| {
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                live.update(cx, |live, _| live.set_caret_for_test(at));
            }).unwrap();
            draw(cx, handle);
        };
        // In the quote: Enter starts a new paragraph inside it.
        caret_at(cx, "> Quote one".len());
        cx.simulate_keystrokes(handle, "enter");
        cx.simulate_input(handle, "two");
        draw(cx, handle);
        assert!(text(cx).starts_with("> Quote one\n>\n> two\n"), "{:?}", text(cx));
        // In the code: typed as is; Enter is a new line, Tab indents.
        let at = text(cx).find("1;").unwrap() + 2;
        caret_at(cx, at);
        cx.simulate_keystrokes(handle, "enter tab");
        cx.simulate_input(handle, "let b = **2**;");
        draw(cx, handle);
        assert!(text(cx).ends_with("```rust\nlet a = 1;\n    let b = **2**;\n```"), "{:?}", text(cx));
        // Down past the last line (the code): a paragraph after it.
        cx.simulate_keystrokes(handle, "down");
        cx.simulate_input(handle, "After");
        draw(cx, handle);
        assert!(text(cx).ends_with("```\nAfter"), "{:?}", text(cx));
    }

    #[gpui_kit::test]
    fn live_preview_copies_text_and_markdown(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "- [ ] Review **empty states** and *error messages*\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("copy.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let clipboard = |cx: &mut TestAppContext| cx.update(|cx| cx.read_from_clipboard().and_then(|i| i.text())).unwrap_or_default();
        let primary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("Review").unwrap()));
        }).unwrap();
        draw(cx, handle);
        // The item's line: ⌘C copies what's read, ⌘⇧C the Markdown, whole.
        cx.simulate_keystrokes(handle, &format!("{primary}-a {primary}-c"));
        assert_eq!(clipboard(cx), "Review empty states and error messages");
        cx.simulate_keystrokes(handle, &format!("{primary}-shift-c"));
        assert_eq!(clipboard(cx), "Review **empty states** and *error messages*");
        // A ⌘C copy pasted back into the note keeps its formatting.
        // At the italic's end, it goes after the italic's `*`, not inside it.
        cx.simulate_keystrokes(handle, &format!("{primary}-c right {primary}-v"));
        draw(cx, handle);
        assert!(text(cx).ends_with("*error messages*Review **empty states** and *error messages*\n"), "{:?}", text(cx));
    }

    #[gpui_kit::test]
    fn live_preview_removes_empty_blocks(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        // (source, where the caret is, key, the note after, where the caret ends)
        let cases = [
            ("- [ ] a\n- [ ] \n", "- [ ] a\n- [ ] ".len(), "backspace", "- [ ] a\n\n", "- [ ] a\n".len()),
            ("- [x]\n- [ ] b", "- [x]".len(), "backspace", "\n- [ ] b", 0),
            ("- a\n- [X] \n- b", "- a\n- [X] ".len(), "backspace", "- a\n\n- b", "- a\n".len()),
            ("- [ ]", 5, "backspace", "", 0),
            ("- [x] a\n  - [ ] ", "- [x] a\n  - [ ] ".len(), "backspace", "- [x] a\n", "- [x] a\n".len()),
            ("> - [ ] ", "> - [ ] ".len(), "backspace", "> ", 2),
            ("Text\n\n# \n", "Text\n\n# ".len(), "backspace", "Text\n\n", "Text".len()),
            ("Para\n\n```\n\n```\n", "Para\n\n```\n".len(), "backspace", "Para\n\n", "Para".len()),
            ("Before\n![a](a.png)\n\nCaption", "Before\n![a](a.png)\n".len(), "backspace",
                "Before\n![a](a.png)\nCaption", "Before\n![a](a.png)\n".len()),
            ("- a\n- \n- b\n", "- a\n- ".len(), "delete", "- a\n- b\n", "- a\n- ".len()),
        ];
        for (source, at, key, expected, caret) in cases {
            let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut app = Enso::new(window, cx);
                    app.add_document(Some(PathBuf::from("empty.md")), source.into(), None, window, cx);
                    app
                })
            });
            for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
            let (live, editor) = cx.update(|cx| {
                let doc = &view.read(cx).documents[0];
                (doc.live.clone().unwrap(), doc.editor.clone())
            });
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                live.update(cx, |live, _| live.set_caret_for_test(at));
            }).unwrap();
            draw(cx, handle);
            cx.simulate_keystrokes(handle, key);
            draw(cx, handle);
            let text = cx.update(|cx| editor.read(cx).value().to_string());
            assert_eq!(text, expected, "{source:?}");
            assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(caret), "{source:?}");
            // More presses never crash.
            for _ in 0..4 { cx.simulate_keystrokes(handle, key); draw(cx, handle); }
        }
    }

    #[gpui_kit::test]
    fn live_preview_caret_stays_on_a_blank_line_inside_a_block(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        // Open `source` with the caret at `at`, drawn, and give back the
        // window, the live page and its editor.
        macro_rules! open {
            ($source:expr, $at:expr) => {{
                let source: &str = $source;
                let at: usize = $at;
                let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut app = Enso::new(window, cx);
                        app.add_document(Some(PathBuf::from("blank.md")), source.into(), None, window, cx);
                        app
                    })
                });
                for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
                let (live, editor) = cx.update(|cx| {
                    let doc = &view.read(cx).documents[0];
                    (doc.live.clone().unwrap(), doc.editor.clone())
                });
                cx.update_window(handle, |_, window, cx| {
                    let focus = live.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    live.update(cx, |live, _| live.set_caret_for_test(at));
                }).unwrap();
                draw(cx, handle);
                (handle, live, editor)
            }};
        }
        // The caret's drawn height is between the lines at `above` and
        // `below` in `text`, not at the top or bottom of the page.
        macro_rules! assert_between {
            ($live:expr, $text:expr, $above:expr, $below:expr) => {{
                let text: &str = $text;
                let (top, above, below) = cx.update(|cx| {
                    (
                        $live.read(cx).caret_bounds_for_test().unwrap().origin.y,
                        $live.read(cx).drawn_at_for_test(text.find($above).unwrap()).unwrap().origin.y,
                        $live.read(cx).drawn_at_for_test(text.find($below).unwrap()).unwrap().origin.y,
                    )
                });
                assert!(above < top && top < below, "caret at {top:?}, lines at {above:?} and {below:?}");
            }};
        }

        // Backspace over a one-letter paragraph between two lists: the
        // lists become one loose list, and the caret (on the blank line
        // the letter left) stays on that line.
        let source = "- [x] Dia one\n- [x] Crest two\n\n|\n- [x] Yab three\n- [x] Phi four\n";
        let (handle, live, editor) = open!(source, source.find("|\n").unwrap() + 1);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        let expected = "- [x] Dia one\n- [x] Crest two\n\n\n- [x] Yab three\n- [x] Phi four\n";
        assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), expected);
        let blank = source.find('|').unwrap();
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(blank));
        assert_eq!(cx.update(|cx| live.read(cx).spot_for_test()), format!("Some(Gap({blank}))"));
        assert_between!(live, expected, "Crest", "Yab");

        // The blank line of a loose list, caret on it before any key.
        let source = "- [x] Dia one\n- [x] Crest two\n\n- [x] Yab three\n";
        let at = source.find("Crest two\n").unwrap() + "Crest two\n".len();
        let (_handle, live, _editor) = open!(source, at);
        assert_eq!(cx.update(|cx| live.read(cx).spot_for_test()), format!("Some(Gap({at}))"));
        assert_between!(live, source, "Crest", "Yab");

        // A blank quote line (`>` alone) inside a quote.
        let source = "> one\n>\n> two\n";
        let at = source.find("\n>\n").unwrap() + 1;
        let (_handle, live, _editor) = open!(source, at);
        assert_between!(live, source, "one", "two");
    }

    #[gpui_kit::test]
    fn live_blank_rows_support_drag_copy_delete_and_undo(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, VisualTestContext, point};
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "- [x] Phi pending\n- [x] Yab pending\n- [x] Dia done\n\nasas\n\n\n";
        let start = source.find("asas").unwrap();
        let end = source.len();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("selection.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let range = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).caret_range());
        let row = |cx: &mut TestAppContext, at| {
            cx.update(|cx| live.read(cx).drawn_at_for_test(at)).unwrap_or_else(|| panic!("missing row {at}"))
        };
        let drag = |cx: &mut TestAppContext, from, to| {
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            draw(cx, handle);
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            draw(cx, handle);
        };
        let para = row(cx, start);
        let left = point(para.left() + px(1.), para.center().y);
        let right = point(para.left() + px(80.), para.center().y);
        let last = row(cx, end).center();
        let first = row(cx, end - 2).center();
        assert!(first.y < row(cx, end - 1).center().y && row(cx, end - 1).center().y < last.y);

        // Press the already active blank line again and drag up into text.
        VisualTestContext::from_window(handle, cx).simulate_click(last, Modifiers::none());
        draw(cx, handle);
        assert_eq!(range(cx), Some(end..end));
        drag(cx, last, left);
        assert_eq!(range(cx), Some(start..end));
        assert_eq!(cx.update(|cx| live.read(cx).selected_text()), "asas\n\n\n");
        let primary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        cx.simulate_keystrokes(handle, &format!("{primary}-c"));
        assert_eq!(cx.update(|cx| cx.read_from_clipboard().unwrap().text().unwrap()), "asas\n\n\n");
        drag(cx, left, last);
        assert_eq!(range(cx), Some(start..end));
        drag(cx, first, last);
        assert_eq!(range(cx), Some(end - 2..end));
        assert_eq!(cx.update(|cx| live.read(cx).selected_text()), "\n\n");
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), &source[..end - 2]);
        assert_eq!(range(cx), Some(end - 2..end - 2));
        cx.simulate_keystrokes(handle, &format!("{primary}-z"));
        draw(cx, handle);
        assert_eq!(text(cx), source);
        VisualTestContext::from_window(handle, cx).simulate_click(last, Modifiers::none());
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "shift-up");
        draw(cx, handle);
        assert_eq!(range(cx), Some(end - 1..end));

        // Clearing the paragraph under a task list leaves the caret on
        // that same row, even when selecting backwards.
        drag(cx, right, left);
        assert_eq!(range(cx), Some(start..start + 4));
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        let at = start;
        assert_eq!(range(cx), Some(at..at));
        assert_eq!(text(cx), source.replace("asas", ""));
        let caret = cx.update(|cx| live.read(cx).caret_bounds_for_test()).unwrap();
        assert!((caret.center().y - left.y).abs() < px(2.), "caret {caret:?}, original row {para:?}");
        assert!((caret.left() - para.left()).abs() < px(2.));
        cx.simulate_input(handle, "new");
        draw(cx, handle);
        assert_eq!(text(cx), source.replace("asas", "new"));

        // Delete from the last empty row through the whole paragraph.
        // No extra blank line should survive the selected breaks.
        let new_end = text(cx).len();
        let bottom = row(cx, new_end).center();
        drag(cx, bottom, left);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), &source[..at]);
        assert_eq!(range(cx), Some(at..at));
        cx.simulate_input(handle, "asas");
        draw(cx, handle);
        assert_eq!(text(cx), source.trim_end());
        drag(cx, left, right);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), &source[..at]);
        let caret = cx.update(|cx| live.read(cx).caret_bounds_for_test()).unwrap();
        assert!((caret.center().y - left.y).abs() < px(2.));
    }

    #[gpui_kit::test]
    fn live_preview_enter_adds_blank_lines_at_the_end(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let base = "- [x] Dia one\n- [x] Crest two\n- [ ] lol\n- [x] Yab pending\n- [x] Phi pending";
        let cases: Vec<(String, String, usize)> = vec![
            ("trailing-nl-after".into(), format!("{base}\n"), base.len() + 1),
            ("trailing-nl-at".into(), format!("{base}\n"), base.len()),
            ("no-trailing-nl".into(), base.to_string(), base.len()),
            ("two-trailing-nl".into(), format!("{base}\n\n"), base.len() + 1),
            ("para-trailing-nl".into(), "Intro\n\nPhi pending\n".into(), "Intro\n\nPhi pending\n".len()),
            ("para-no-nl".into(), "Intro\n\nPhi pending".into(), "Intro\n\nPhi pending".len()),
        ];
        for (name, source, at) in &cases {
            let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut app = Enso::new(window, cx);
                    app.add_document(Some(PathBuf::from("hunt.md")), source.clone().into(), None, window, cx);
                    app
                })
            });
            for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
            let (live, editor) = cx.update(|cx| {
                let doc = &view.read(cx).documents[0];
                (doc.live.clone().unwrap(), doc.editor.clone())
            });
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                live.update(cx, |live, _| live.set_caret_for_test(*at));
            }).unwrap();
            draw(cx, handle);
            // Every Enter at the end goes to a new line below the last:
            // the drawn caret strictly descends, however the file ends.
            let mut top = cx.update(|cx| live.read(cx).caret_bounds_for_test()).unwrap().origin.y;
            for _ in 1..=3 {
                cx.simulate_keystrokes(handle, "enter");
                draw(cx, handle);
                let now = cx.update(|cx| live.read(cx).caret_bounds_for_test()).unwrap().origin.y;
                assert!(now > top, "{name}: caret stayed at {top:?}");
                top = now;
            }
            assert!(cx.update(|cx| editor.read(cx).value().to_string()).ends_with("\n\n"), "{name}");
            let _ = view;
        }
    }

    #[gpui_kit::test]
    fn live_preview_pastes_images_and_files_like_the_editor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
        let root = std::env::temp_dir().join(format!("enso-paste-test-{}-{stamp}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("enso-paste-outside-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let png = root.join("diagram.png");
        let pdf = root.join("notes.pdf");
        let txt = outside.join("from elsewhere.txt");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&pdf, b"%PDF-").unwrap();
        std::fs::write(&txt, b"hi").unwrap();
        let source = "Before  after\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(root.join("note.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        assert_eq!(cx.update(|cx| view.read(cx).mode), Mode::Read);
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let paste = if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" };
        let copy_files = |cx: &mut TestAppContext, paths: Vec<PathBuf>| {
            cx.update(|cx| {
                cx.write_to_clipboard(gpui_kit::ClipboardItem {
                    entries: vec![gpui_kit::ClipboardEntry::ExternalPaths(gpui_kit::ExternalPaths(paths.into()))],
                })
            });
        };
        let at_end = |cx: &mut TestAppContext| {
            let end = text(cx).len();
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                live.update(cx, |live, _| live.set_caret_for_test(end));
            }).unwrap();
            draw(cx, handle);
        };
        // A copied image file: saved beside the note and linked, at the
        // page's caret — not pasted as its path.
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("after").unwrap()));
        }).unwrap();
        draw(cx, handle);
        copy_files(cx, vec![png.clone()]);
        cx.simulate_keystrokes(handle, paste);
        cx.run_until_parked();
        draw(cx, handle);
        let pasted = text(cx);
        assert!(pasted.contains("<img src=\".assets/images/diagram.png\""), "{pasted:?}");
        assert!(root.join(".assets/images/diagram.png").is_file());
        assert!(!pasted.contains(&png.to_string_lossy().to_string()), "{pasted:?}");
        // Another file, in the note's folder: a link by its name.
        at_end(cx);
        copy_files(cx, vec![pdf.clone()]);
        cx.simulate_keystrokes(handle, paste);
        draw(cx, handle);
        assert!(text(cx).ends_with("[notes.pdf](notes.pdf)"), "{:?}", text(cx));
        // Another file, from elsewhere: its name alone, no path.
        at_end(cx);
        copy_files(cx, vec![txt.clone()]);
        cx.simulate_keystrokes(handle, paste);
        draw(cx, handle);
        let pasted = text(cx);
        assert!(pasted.ends_with("from elsewhere.txt"), "{pasted:?}");
        assert!(!pasted.contains(&outside.to_string_lossy().to_string()), "{pasted:?}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[gpui_kit::test]
    fn live_preview_image_paste_on_an_empty_line_is_spaced(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
        let root = std::env::temp_dir().join(format!("enso-paste-probe-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let png = root.join("diagram.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        let paste = if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" };
        // (name, source, caret, before the tag, after it, spot after)
        let items = "- [x] Dia one\n- [x] Crest two\n- [x] Phi pending\n";
        let cases: Vec<(String, String, usize, String, &str, &str)> = vec![
            ("eof-one-nl".into(), items.to_string(), items.len(), "pending\n\n".into(), "", "Some(Gap("),
            ("eof-many-nl".into(), format!("{items}{}", "\n".repeat(10)), format!("{items}{}", "\n".repeat(10)).len(), format!("pending{}", "\n".repeat(11)), "", "Some(Gap("),
            ("eof-blank".into(), format!("{items}\n\n\n"), format!("{items}\n\n\n").len(), "pending\n\n\n\n".into(), "", "Some(Gap("),
            ("mid-blank".into(), "- [x] Dia one\n\n- [x] Phi pending\n".into(), "- [x] Dia one\n".len(), "one\n\n".into(), "\n\n- [x] Phi pending", "Some(Gap("),
            ("mid-text".into(), "Before  after\n".into(), "Before ".len(), "Before ".into(), " after", "Some(Leaf("),
            ("para-blank".into(), "Para one\n\nPara two\n".into(), "Para one\n".len(), "one\n\n".into(), "\n\nPara two", "Some(Gap("),
        ];
        for (name, source, at, before, after, spot) in &cases {
            let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut app = Enso::new(window, cx);
                    app.add_document(Some(root.join("note.md")), source.clone().into(), None, window, cx);
                    app
                })
            });
            for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
            let (live, editor) = cx.update(|cx| {
                let doc = &view.read(cx).documents[0];
                (doc.live.clone().unwrap(), doc.editor.clone())
            });
            cx.update_window(handle, |_, window, cx| {
                let focus = live.read(cx).focus.clone();
                window.focus(&focus, cx);
                live.update(cx, |live, _| live.set_caret_for_test(*at));
            }).unwrap();
            draw(cx, handle);
            cx.update(|cx| {
                cx.write_to_clipboard(gpui_kit::ClipboardItem {
                    entries: vec![gpui_kit::ClipboardEntry::ExternalPaths(gpui_kit::ExternalPaths(vec![png.clone()].into()))],
                })
            });
            cx.simulate_keystrokes(handle, paste);
            cx.run_until_parked();
            draw(cx, handle);
            let text = cx.update(|cx| editor.read(cx).value().to_string());
            let img_at = text.find("<img").unwrap_or_else(|| panic!("{name}: no image in {text:?}"));
            assert!(text[..img_at].ends_with(before), "{name}: before the image in {text:?}");
            let after_at = text.find("/>").unwrap() + 2;
            assert!(text[after_at..].starts_with(after), "{name}: after the image in {text:?}");
            if after.is_empty() {
                assert_eq!(after_at, text.len(), "{name}: {text:?}");
            }
            assert!(cx.update(|cx| live.read(cx).spot_for_test()).starts_with(spot), "{name}: spot after paste in {text:?}");
            let _ = view;
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[gpui_kit::test]
    fn live_edits_preserve_surrounding_markdown(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let primary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        let url = "[go](https://a/b%2Fc?q=x%26y)";
        let wiki = "[[100%成功]]";
        for (source, selection, action, expected) in [
            ("asas\n\n", 0..4, "backspace", "\n\n"),
            ("**one**\n\n**two**", 3..12, "backspace", "**owo**"),
            ("A👩‍💻B", 12..12, "backspace", "AB"),
            ("A👩‍💻B", 1..1, "delete", "AB"),
            ("One\n\nTwo", 3..3, "delete", "One\nTwo"),
            ("One\nTwo", 3..3, "delete", "OneTwo"),
            ("A\n\n\n\nB", 3..3, "delete", "A\n\n\nB"),
            ("hello world!", 6..11, "shift-enter", "hello   \n!"),
            ("```\nabcdef\n```", 6..6, "shift-enter", "```\nab\ncdef\n```"),
            ("| A | B |\n|---|---|\n| abc | xyz |", 23..23, "shift-enter", "| A | B |\n|---|---|\n| a<br>bc | xyz |"),
            ("| A | B |\n|---|---|\n| abc | xyz |", 23..23, "all", ""),
            ("# Heading\n\nBody\n\n", 3..3, "all", ""),
            ("\n\n\n", 1..1, "all", ""),
            ("```\n```", 4..4, "paste", "```\nXY\n```"),
            ("First\n", 6..6, "paste", "First\nXY"),
            ("- one\n- two", 11..11, "exit", "- one\n- two\n\nXY"),
            ("Keep **bold**\n\nnext suffix", 5..19, "backspace", "Keep  suffix"),
            ("**abcd**\n\n*efgh*", 4..13, "backspace", "**ab***gh*"),
            ("```\nabcdef\n```\n\nKEEP", 4..10, "tab", "```\n    \n```\n\nKEEP"),
            (r"one \* two", 6..6, "backspace", "one  two"),
            ("| a | b |\n|---|---|\n| x\\|y | z |", 25..25, "backspace", "| a | b |\n|---|---|\n| xy | z |"),
            ("alpha bravo", 6..9, "home", "alpha bravo"),
            ("alpha bravo", 6..9, "end", "alpha bravo"),
            (url, 2..2, "link", url),
            (wiki, 3..3, "link", wiki),
            (
                "Name | Count\n--- | ---\nApples | 3\nPears | 4", 1..1, "add-row",
                "| Name | Count |\n| --- | --- |\n| Apples | 3 |\n| Pears | 4 |\n|  |  |",
            ),
        ] {
            let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut app = Enso::new(window, cx);
                    app.add_document(Some(PathBuf::from("edits.md")), source.into(), None, window, cx);
                    app
                })
            });
            for _ in 0..3 { draw(cx, handle); }
            let (live, editor) = cx.update(|cx| {
                let doc = &view.read(cx).documents[0];
                (doc.live.clone().unwrap(), doc.editor.clone())
            });
            cx.update_window(handle, |_, window, cx| {
                window.focus(&live.read(cx).focus.clone(), cx);
                live.update(cx, |live, _| live.select_for_test(selection));
            }).unwrap();
            draw(cx, handle);
            match action {
                "all" => cx.simulate_keystrokes(handle, &format!("{primary}-a {primary}-a backspace")),
                "paste" => {
                    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("XY".into())));
                    cx.simulate_keystrokes(handle, &format!("{primary}-v"));
                }
                "exit" => {
                    cx.simulate_keystrokes(handle, "enter enter");
                    cx.simulate_input(handle, "XY");
                }
                "add-row" => cx.update_window(handle, |_, window, cx| {
                    live.update(cx, |live, cx| live.table_op_for_test("add-row", window, cx));
                }).unwrap(),
                "link" => {
                    cx.simulate_keystrokes(handle, &format!("{primary}-k"));
                    draw(cx, handle);
                    assert!(cx.update(|cx| live.read(cx).link_card_for_test(cx)).is_some());
                    cx.simulate_keystrokes(handle, "enter");
                }
                key => cx.simulate_keystrokes(handle, key),
            }
            draw(cx, handle);
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), expected, "{action} in {source:?}");
            if matches!(action, "home" | "end") {
                let at = if action == "home" { 0 } else { source.len() };
                assert_eq!(cx.update(|cx| live.read(cx).caret_range()), Some(at..at));
            }
            cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        }
    }

    fn open_live(
        cx: &mut TestAppContext, source: &str, at: usize,
    ) -> (AnyWindowHandle, Entity<Enso>, Entity<live::LiveView>, Entity<EditorState>) {
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("live.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(at));
        }).unwrap();
        draw(cx, handle);
        (handle, view, live, editor)
    }

    #[gpui_kit::test]
    fn live_backspace_clears_only_the_empty_checkbox_on_its_row(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let previous = "# Table Pro\n- [ ] Well hello";
        let (handle, _view, live, editor) = open_live(cx, previous, previous.len());
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let caret = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).caret_for_test().unwrap());
        let bounds = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).caret_bounds_for_test().unwrap());
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        let task = format!("{previous}\n- [ ] ");
        let blank = format!("{previous}\n");
        assert_eq!(text(cx), task);
        let checkbox = bounds(cx);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), blank);
        assert_eq!(caret(cx), blank.len());
        let empty = bounds(cx);
        assert!(empty.left() < checkbox.left());
        assert!((empty.center().y - checkbox.center().y).abs() < px(2.), "{checkbox:?} -> {empty:?}");

        let (undo, redo) = if cfg!(target_os = "macos") { ("cmd-z", "cmd-shift-z") } else { ("ctrl-z", "ctrl-y") };
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        assert_eq!(text(cx), task);
        assert_eq!(caret(cx), task.len());
        cx.simulate_keystrokes(handle, redo);
        draw(cx, handle);
        assert_eq!(text(cx), blank);
        assert_eq!(caret(cx), blank.len());
        cx.simulate_input(handle, "Next");
        draw(cx, handle);
        assert_eq!(text(cx), format!("{blank}Next"));
        let row = cx.update(|cx| live.read(cx).text_bounds_for_test(blank.len()));
        assert_eq!(row.left(), empty.left());
        assert!((bounds(cx).center().y - empty.center().y).abs() < px(2.));
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "backspace");
        draw(cx, handle);
        assert_eq!(text(cx), previous);
        assert_eq!(caret(cx), previous.len());
    }

    #[gpui_kit::test]
    fn live_block_markers_keep_their_format_when_typing(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let table = "\n| A | B |\n| --- | --- |\n| x | y |\n";
        for marker in ["#", "##", "### ", "####", "#####", "######", "-", "+", "*", "1.", "2)", "- [ ]", "- [x]", ">"] {
            let (handle, view, live, editor) = open_live(cx, table, 0);
            if marker == "#" {
                cx.update_window(handle, |_, window, cx| {
                    view.update(cx, |app, cx| app.set_mode(Mode::Split, window, cx));
                }).unwrap();
                draw(cx, handle);
                cx.run_until_parked();
                cx.update_window(handle, |_, window, cx| {
                    window.focus(&live.read(cx).focus.clone(), cx);
                    live.update(cx, |page, _| page.set_caret_for_test(0));
                }).unwrap();
                draw(cx, handle);
            }
            let source = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
            let bounds = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).caret_bounds_for_test().unwrap_or_else(|| panic!("{marker}")));
            for c in marker.chars() {
                cx.simulate_input(handle, &c.to_string());
                draw(cx, handle);
            }
            assert_eq!(source(cx), format!("{marker}{table}"));
            assert_eq!(cx.update(|cx| live.read(cx).caret_in_active()), Some(0), "{marker}");
            let before = bounds(cx);
            cx.update(|cx| live.update(cx, |page, cx| page.commit_tx(cx)));
            for c in "Table".chars() {
                cx.simulate_input(handle, &c.to_string());
                draw(cx, handle);
            }
            let line = format!("{} Table", marker.trim_end());
            assert_eq!(source(cx), format!("{line}{table}"), "{marker}");
            assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(line.len()), "{marker}");
            assert_eq!(cx.update(|cx| live.read(cx).caret_in_active()), Some(5), "{marker}");
            let after = bounds(cx);
            assert_eq!((before.top(), before.size.height), (after.top(), after.size.height), "{marker}");
            let cell = |c: char| cx.update(|cx| live.read(cx).text_bounds_for_test(line.len() + table.find(c).unwrap()));
            assert!(cell('A').left() < cell('B').left(), "table after {marker}");
            let (undo, redo) = if cfg!(target_os = "macos") { ("cmd-z", "cmd-shift-z") } else { ("ctrl-z", "ctrl-y") };
            cx.simulate_keystrokes(handle, undo);
            draw(cx, handle);
            assert_eq!(source(cx), format!("{marker}{table}"));
            cx.simulate_keystrokes(handle, redo);
            draw(cx, handle);
            assert_eq!(source(cx), format!("{line}{table}"));
            cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        }
    }

    #[gpui_kit::test]
    fn live_block_markers_stay_literal_in_code_cells_and_running_text(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        for (before, after) in [("~~~\n", "\n~~~"), ("| ", " |\n| --- |"), ("Tag ", ""), ("\\", "")] {
            let (handle, _view, _live, editor) = open_live(cx, &format!("{before}{after}"), before.len());
            cx.simulate_input(handle, "#");
            cx.simulate_input(handle, "Table");
            draw(cx, handle);
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), format!("{before}#Table{after}"));
            cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        }
    }

    #[gpui_kit::test]
    fn live_drag_across_list_gap_keeps_rows_in_place(cx: &mut TestAppContext) {
        use gpui_kit::{MouseButton, VisualTestContext, point};
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        for breaks in ["\n\n\n", "\n\n\n\n"] {
            let tasks = "- [x] Yab pending\n- [x] Dia done";
            let source = format!("{tasks}{breaks}asas asas\n\n");
            let end = source.len();
            let text = source.find("asas").unwrap();
            let task = source.find("Dia").unwrap();
            let gap = tasks.len() + 1;
            let (handle, _view, live, editor) = open_live(cx, &source, end);
            let rows = |cx: &mut TestAppContext| cx.update(|cx| {
                [task, gap, text, end - 1, end].map(|at| live.read(cx).drawn_at_for_test(at).unwrap())
            });
            let original = rows(cx);
            let pos = |i: usize| point(original[i].left() + px(1.), original[i].center().y);
            for (start, path) in [(4, [2, 1, 0, 1, 2]), (1, [2, 4, 2, 1, 0])] {
                VisualTestContext::from_window(handle, cx).simulate_mouse_down(pos(start), MouseButton::Left, Default::default());
                draw(cx, handle);
                assert_eq!(rows(cx), original);
                for i in path {
                    VisualTestContext::from_window(handle, cx).simulate_mouse_move(pos(i), MouseButton::Left, Default::default());
                    draw(cx, handle);
                    assert_eq!(rows(cx), original, "drag from row {start} through row {i}");
                    let offsets = [task, gap, text, end - 1, end];
                    let (a, b) = (offsets[start], offsets[i]);
                    assert_eq!(cx.update(|cx| live.read(cx).caret_range()), Some(a.min(b)..a.max(b)));
                }
                VisualTestContext::from_window(handle, cx).simulate_mouse_up(pos(path[4]), MouseButton::Left, Default::default());
                draw(cx, handle);
                assert_eq!(rows(cx), original);
            }
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), source);
        }
    }

    #[gpui_kit::test]
    fn live_heading_spacing_comes_only_from_source_rows(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "# Report\n\n### First\nName: Example\nX: https://example.com\n### Second\nBody\n\n\n## Third\n- Apple\n- Pear\n\n- Plum\n#### Last\nEnd";
        let (handle, view, live, editor) = open_live(cx, source, 2);
        for mode in [Mode::Read, Mode::Split] {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |app, cx| app.set_mode(mode, window, cx));
            }).unwrap();
            for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
            cx.update(|cx| {
                let page = live.read(cx);
                let row = |at| page.drawn_at_for_test(at).unwrap_or_else(|| panic!("{mode:?} no row at {at}"));
                let at = |label: &str| source.find(label).unwrap();
                let blank = row(at("### First") - 1);
                let body = row(at("Body"));
                assert!((blank.size.height - body.size.height).abs() < px(1.));
                // The two-line paragraph shares one text layout. Adjacent
                // layouts meet, even when they have different font sizes.
                let rows = [
                    row(at("Report")), blank, row(at("First")), row(at("Name")),
                    row(at("Second")), body, row(at("## Third") - 2),
                    row(at("## Third") - 1), row(at("Third")), row(at("Apple")),
                    row(at("Pear")), row(at("- Plum") - 1), row(at("Plum")),
                    row(at("Last")), row(at("End")),
                ];
                assert!((rows[3].size.height - body.size.height * 2.).abs() < px(1.));
                assert!(rows[0].size.height > body.size.height);
                let gaps = rows.windows(2).map(|pair| pair[1].top() - pair[0].bottom()).collect::<Vec<_>>();
                assert!(gaps.iter().all(|gap| gap.abs() < px(1.)), "{mode:?} extra gaps {gaps:?}");
                assert_eq!(editor.read(cx).value().as_ref(), source);
            });
        }
    }

    #[gpui_kit::test]
    fn live_source_lines_keep_their_rows_in_view_and_split(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "### Identity\nName: Govi\nX: https://example.com\n\n\nAlias";
        let start = source.find("Name").unwrap();
        let second = source.find("X:").unwrap();
        let alias = source.find("Alias").unwrap();
        let (handle, view, live, editor) = open_live(cx, source, start);
        for mode in [Mode::Read, Mode::Split] {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |app, cx| app.set_mode(mode, window, cx));
            }).unwrap();
            draw(cx, handle);
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.focus(&live.read(cx).focus.clone(), cx);
                live.update(cx, |page, _| page.set_caret_for_test(start));
            }).unwrap();
            for _ in 0..3 { draw(cx, handle); }
            let caret = |cx: &mut TestAppContext| {
                draw(cx, handle);
                cx.update(|cx| {
                    let page = live.read(cx);
                    page.caret_bounds_for_test().unwrap_or_else(|| panic!("{mode:?} {:?}", page.spot_for_test()))
                })
            };
            let first = caret(cx);
            let mut y = vec![first.top()];
            for offset in [second, alias - 2, alias - 1, alias] {
                cx.simulate_keystrokes(handle, "down");
                let bounds = caret(cx);
                assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(offset));
                assert!((bounds.left() - first.left()).abs() < px(1.));
                y.push(bounds.top());
            }
            let height = y[1] - y[0];
            assert!(height >= first.size.height, "{y:?}");
            assert!(y.windows(2).all(|pair| (pair[1] - pair[0] - height).abs() < px(2.)), "{y:?}");
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), source);
        }
    }

    #[gpui_kit::test]
    fn live_first_character_stays_at_the_blank_caret(cx: &mut TestAppContext) {
        use crate::typography;
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        for (before, after, size) in [
            ("- [x] done\n\nPrevious paragraph\n\n", "", 16),
            ("First\n", "", 12),
            ("First\n\n\n", "", 24),
            ("First\n", "\n\n", 18),
            ("# Title\n", "", 16),
            ("", "", 16),
            ("\n\n", "", 16),
            ("First\n", "\n\nNext", 16),
            ("\n", "\nNext", 16),
            ("", "\n\nNext", 16),
        ] {
            cx.update(|cx| typography::set(typography::ReadingStyle { size, ..Default::default() }, false, cx).unwrap());
            let source = format!("{before}{after}");
            let (handle, _view, live, editor) = open_live(cx, &source, before.len());
            let caret = |cx: &mut TestAppContext| {
                draw(cx, handle);
                cx.update(|cx| live.read(cx).caret_bounds_for_test()).unwrap()
            };
            let empty = caret(cx);
            for _ in 0..2 {
                cx.simulate_input(handle, "a");
                let typed = caret(cx);
                let start = cx.update(|cx| live.read(cx).caret_for_test().unwrap() - 1);
                let row = cx.update(|cx| live.read(cx).text_bounds_for_test(start));
                assert_eq!(row.left(), empty.left(), "{source:?}");
                assert_eq!(typed.center().y, empty.center().y, "{source:?} {empty:?} -> {typed:?}");
                assert_eq!(typed.size.height, empty.size.height, "{source:?}");
                cx.simulate_keystrokes(handle, "backspace");
                assert_eq!(caret(cx), empty, "{source:?}");
                assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), source);
            }
            cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        }
    }

    #[gpui_kit::test]
    fn live_clear_paragraph_above_two_empty_rows(cx: &mut TestAppContext) {
        use gpui_kit::{VisualTestContext, point};
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "- [ ] Phi pending\n- [ ] Yab pending\n- [x] ~~Dia done~~\n\nasas\n\n";
        let start = source.find("asas").unwrap();
        let mut keys = vec!["backspace backspace backspace backspace", "shift-home backspace", "home delete delete delete delete"];
        if cfg!(target_os = "macos") {
            keys.extend(["cmd-backspace", "alt-backspace", "home alt-delete", "shift-home cmd-x"]);
        } else {
            keys.extend(["ctrl-backspace", "home ctrl-delete", "shift-home ctrl-x"]);
        }
        for key in keys {
            let (handle, _view, live, editor) = open_live(cx, source, start);
            let row = |cx: &mut TestAppContext, at| cx.update(|cx| live.read(cx).drawn_at_for_test(at)).unwrap();
            let original = row(cx, start);
            let end = point(original.left() + px(80.), original.center().y);
            for position in [row(cx, source.len() - 1).center(), row(cx, source.len()).center(), end] {
                VisualTestContext::from_window(handle, cx).simulate_click(position, Default::default());
                draw(cx, handle);
            }
            cx.simulate_keystrokes(handle, key);
            draw(cx, handle);
            let caret = cx.update(|cx| live.read(cx).caret_bounds_for_test()).unwrap();
            assert!((caret.center().y - original.center().y).abs() < px(2.), "{key}: {caret:?} vs {original:?}");
            assert!((caret.left() - original.left()).abs() < px(2.), "{key}");
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), source.replace("asas", ""), "{key}");
            cx.simulate_input(handle, "next");
            draw(cx, handle);
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), source.replace("asas", "next"), "{key}");
            cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        }
    }

    #[gpui_kit::test]
    fn live_input_and_mode_changes_keep_the_selection(cx: &mut TestAppContext) {
        use gpui_kit::EntityInputHandler;
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        for mode in [Mode::Edit, Mode::Split] {
            let (handle, view, live, editor) = open_live(cx, "First\n\nSecond", 7);
            cx.update_window(handle, |_, w, cx| view.update(cx, |app, cx| app.set_mode(mode, w, cx))).unwrap();
            draw(cx, handle);
            cx.simulate_input(handle, "X");
            draw(cx, handle);
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), "First\n\nXSecond");
            cx.update_window(handle, |_, w, cx| {
                editor.update(cx, |ed, cx| ed.set_selected_range_with_direction(7..8, true, cx));
                view.update(cx, |app, cx| app.set_mode(Mode::Read, w, cx));
            }).unwrap();
            draw(cx, handle);
            cx.update_window(handle, |_, w, cx| live.update(cx, |l, cx| {
                assert_eq!(l.caret_range(), Some(7..8));
                assert!(l.selected_text_range(false, w, cx).unwrap().reversed);
                for text in ["n", "ni"] {
                    l.replace_and_mark_text_in_range(None, text, None, w, cx);
                    assert_eq!(l.marked_text_range(w, cx), Some(0..text.len()));
                }
                l.replace_text_in_range(None, "你", w, cx);
                assert!(l.marked_text_range(w, cx).is_none());
            })).unwrap();
            assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), "First\n\n你Second");
        }
    }

    #[gpui_kit::test]
    fn live_arrows_retain_column_and_scroll_to_caret(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "abcdefghijk\n\nx\n\nabcdefghijk\n\n".repeat(40);
        let (handle, _view, live, _) = open_live(cx, &source, 8);
        cx.simulate_keystrokes(handle, "down down down down");
        draw(cx, handle);
        assert_eq!(cx.update(|cx| live.read(cx).caret_range()), Some(24..24));
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-down" } else { "ctrl-end" });
        for _ in 0..4 {
            draw(cx, handle);
            draw(cx, handle);
            let (view, caret) = cx.update(|cx| (live.read(cx).view_for_test(), live.read(cx).caret_bounds_for_test().unwrap()));
            assert!(view.top() <= caret.top() && caret.bottom() <= view.bottom(), "{caret:?} outside {view:?}");
            cx.simulate_keystrokes(handle, "enter");
        }
    }

    #[cfg(target_os = "macos")]
    #[gpui_kit::test]
    fn live_undo_line_clear_restores_the_typed_row(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let blank = "- [x] Yab pending\n- [x] Dia done\n\n";
        let typed = "this is a fast burst of typing on a blank row";
        let filled = format!("{blank}{typed}");
        for (pause, undo) in [(false, "cmd-z"), (true, "cmd-z"), (false, "ctrl-z")] {
            let (handle, _view, live, editor) = open_live(cx, blank, blank.len());
            let state = |cx: &mut TestAppContext| {
                draw(cx, handle);
                cx.update(|cx| {
                    let page = live.read(cx);
                    (editor.read(cx).value().to_string(), page.caret_range(), page.caret_bounds_for_test())
                })
            };
            let empty = state(cx);
            for ch in typed.chars() {
                cx.simulate_input(handle, &ch.to_string());
            }
            let before = state(cx);
            assert_eq!(before.0, filled);
            assert_eq!(before.1, Some(filled.len()..filled.len()));
            assert_eq!(before.2.unwrap().top(), empty.2.unwrap().top());
            if pause {
                cx.update(|cx| live.update(cx, |live, cx| live.commit_tx(cx)));
            }
            cx.simulate_keystrokes(handle, "cmd-backspace");
            assert_eq!(state(cx), empty);
            cx.simulate_keystrokes(handle, undo);
            assert_eq!(state(cx), before, "pause={pause}, undo={undo}");
            cx.simulate_keystrokes(handle, undo);
            assert_eq!(state(cx), empty);
            cx.simulate_keystrokes(handle, "cmd-shift-z");
            assert_eq!(state(cx), before);
            cx.simulate_keystrokes(handle, "cmd-shift-z");
            assert_eq!(state(cx), empty);
            cx.simulate_keystrokes(handle, undo);
            cx.simulate_input(handle, "!");
            assert_eq!(state(cx).0, format!("{filled}!"));
        }
    }

    #[gpui_kit::test]
    fn live_undo_separates_deletion_and_preserves_selection_direction(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let undo = if cfg!(target_os = "macos") { "cmd-z" } else { "ctrl-z" };
        let source = "- [x] done\n\nword\n\n";
        let start = source.find("word").unwrap();
        let end = start + "word".len();
        let (handle, view, live, editor) = open_live(cx, source, end);
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        cx.simulate_input(handle, "ing");
        cx.simulate_keystrokes(handle, "backspace backspace");
        assert_eq!(text(cx), source.replace("word", "wordi"));
        cx.simulate_input(handle, "!");
        cx.simulate_keystrokes(handle, undo);
        assert_eq!(text(cx), source.replace("word", "wordi"));
        cx.simulate_keystrokes(handle, undo);
        assert_eq!(text(cx), source.replace("word", "wording"));
        assert_eq!(cx.update(|cx| live.read(cx).caret_range()), Some(end + 3..end + 3));
        cx.simulate_keystrokes(handle, undo);
        assert_eq!(text(cx), source);
        draw(cx, handle);

        // A real backward selection survives undo, including its direction.
        // The separator before the word never becomes part of the selection.
        cx.simulate_keystrokes(handle, "shift-home backspace");
        assert_eq!(text(cx), source.replace("word", ""));
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        assert_eq!(text(cx), source);
        assert_eq!(cx.update(|cx| live.read(cx).caret_range()), Some(start..end));
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(start));

        // Delete in View, then undo in Edit using the same history.
        cx.simulate_keystrokes(handle, "delete");
        assert_eq!(text(cx), source.replace("word", ""));
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| app.set_mode(Mode::Edit, window, cx));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, undo);
        draw(cx, handle);
        assert_eq!(text(cx), source);
        assert_eq!(cx.update(|cx| editor.read(cx).selected_range()), start..end);
        assert_eq!(cx.update(|cx| editor.read(cx).cursor()), start);
    }

    #[gpui_kit::test]
    fn live_undo_is_the_editors_and_groups_by_burst(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let primary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        let undo = format!("{primary}-z");
        let redo = format!("{primary}-shift-z");
        macro_rules! text {
            ($editor:expr) => {
                cx.update(|cx| $editor.read(cx).value().to_string())
            };
        }

        // A burst in one spot is one step; typing in another spot right
        // after is another. Redo replays both.
        let source = "Alpha one\n\nBeta two\n";
        let (handle, _view, live, editor) = open_live(cx, source, source.find("Alpha one").unwrap() + 9);
        cx.simulate_input(handle, "aa");
        draw(cx, handle);
        let edited = text!(editor);
        cx.update_window(handle, |_, _window, cx| {
            live.update(cx, |live, _| live.set_caret_for_test(edited.find("Beta two").unwrap() + 8));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, "bb");
        draw(cx, handle);
        assert_eq!(text!(editor), "Alpha oneaa\n\nBeta twobb\n");
        cx.simulate_keystrokes(handle, &undo);
        draw(cx, handle);
        assert_eq!(text!(editor), "Alpha oneaa\n\nBeta two\n");
        cx.simulate_keystrokes(handle, &undo);
        draw(cx, handle);
        assert_eq!(text!(editor), source);
        cx.simulate_keystrokes(handle, &redo);
        cx.simulate_keystrokes(handle, &redo);
        draw(cx, handle);
        assert_eq!(text!(editor), "Alpha oneaa\n\nBeta twobb\n");

        // One logical edit made of several replacements (bold on) is
        // one undo step, with no half-marked text in between.
        let source = "Make this bold now\n";
        let (handle, _view, live, editor) = open_live(cx, source, source.find("this").unwrap());
        cx.update_window(handle, |_, _, cx| {
            live.update(cx, |live, _| live.select_for_test(source.find("this").unwrap()..source.find("now").unwrap() - 1));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, &format!("{primary}-b"));
        draw(cx, handle);
        assert_eq!(text!(editor), "Make **this bold** now\n");
        cx.simulate_keystrokes(handle, &undo);
        draw(cx, handle);
        assert_eq!(text!(editor), source);
        cx.simulate_keystrokes(handle, &redo);
        draw(cx, handle);
        assert_eq!(text!(editor), "Make **this bold** now\n");

        // Typing after switching panes starts a new undo step.
        let (handle, view, _live, editor) = open_live(cx, "abc", 3);
        cx.simulate_input(handle, "1");
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| app.set_mode(Mode::Edit, window, cx));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, "2");
        draw(cx, handle);
        assert_eq!(text!(editor), "abc12");
        cx.simulate_keystrokes(handle, &undo);
        draw(cx, handle);
        assert_eq!(text!(editor), "abc1");

        // Typed in View, undone in Edit, redone back in View: one history.
        let source = "Some text.\n";
        let (handle, view, live, editor) = open_live(cx, source, source.find("text").unwrap() + 4);
        cx.simulate_input(handle, "!");
        draw(cx, handle);
        assert_eq!(text!(editor), "Some text!.\n");
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Edit, window, cx))).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, &undo);
        draw(cx, handle);
        assert_eq!(text!(editor), source);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| app.set_mode(Mode::Read, window, cx));
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, &redo);
        draw(cx, handle);
        assert_eq!(text!(editor), "Some text!.\n");
    }

    #[gpui_kit::test]
    fn live_preview_selection_actions_across_blocks(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let primary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        macro_rules! open {
            ($source:expr) => {{
                let source: &str = $source;
                let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut app = Enso::new(window, cx);
                        app.add_document(Some(PathBuf::from("blocks.md")), source.into(), None, window, cx);
                        app
                    })
                });
                for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
                let (live, editor) = cx.update(|cx| {
                    let doc = &view.read(cx).documents[0];
                    (doc.live.clone().unwrap(), doc.editor.clone())
                });
                cx.update_window(handle, |_, window, cx| {
                    let focus = live.read(cx).focus.clone();
                    window.focus(&focus, cx);
                }).unwrap();
                draw(cx, handle);
                (handle, view, live, editor)
            }};
        }
        macro_rules! text {
            ($editor:expr) => {
                cx.update(|cx| $editor.read(cx).value().to_string())
            };
        }

        // Formatting across blocks: on in both paragraphs, off again,
        // and cleared again from the menu — selection kept throughout.
        let source = "Alpha one\n\nBeta two\n";
        let (handle, _view, live, editor) = open!(source);
        cx.update_window(handle, |_, _, cx| {
            live.update(cx, |live, _| live.select_for_test(source.find("one").unwrap()..source.find("two").unwrap() + 3));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, &format!("{primary}-b"));
        draw(cx, handle);
        assert_eq!(text!(editor), "Alpha **one**\n\n**Beta two**\n");
        cx.simulate_keystrokes(handle, &format!("{primary}-b"));
        draw(cx, handle);
        assert_eq!(text!(editor), source);
        cx.simulate_keystrokes(handle, &format!("{primary}-b"));
        draw(cx, handle);
        assert_eq!(text!(editor), "Alpha **one**\n\n**Beta two**\n");
        cx.simulate_keystrokes(handle, &format!("{primary}-/"));
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.press_for_test("Clear Formatting", window, cx))).unwrap();
        draw(cx, handle);
        assert_eq!(text!(editor), source);

        // The palette's target is the page's selection, not the hidden
        // editor's stale one.
        let source = "Read the guide today.\n";
        let (handle, _view, live, editor) = open!(source);
        let guide = source.find("guide").unwrap()..source.find("guide").unwrap() + 5;
        cx.update_window(handle, |_, _, cx| {
            live.update(cx, |live, _| live.select_for_test(guide.clone()));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, &format!("{primary}-shift-p"));
        draw(cx, handle);
        assert_eq!(cx.update(|cx| editor.read(cx).selected_range()), guide);
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);

        // A web address pasted over selected words links them.
        cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("https://example.com/guide".into())));
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.select_for_test(guide.clone()));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, &format!("{primary}-v"));
        draw(cx, handle);
        assert_eq!(text!(editor), "Read the [guide](https://example.com/guide) today.\n");

        // A locked page: a click still places the caret (and can
        // select), typing still changes nothing.
        let source = "Locked words here for clicking.\n";
        let (handle, view, live, editor) = open!(source);
        cx.update_window(handle, |_, _, cx| view.update(cx, |app, cx| app.set_locked(0, true, cx))).unwrap();
        draw(cx, handle);
        let title = cx.update(|cx| live.read(cx).text_bounds_for_test(2));
        let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
        visual.simulate_click(gpui_kit::point(title.left() + gpui_kit::px(1.), title.center().y), gpui_kit::Modifiers::default());
        draw(cx, handle);
        assert!(cx.update(|cx| live.read(cx).caret_for_test()).is_some());
        cx.simulate_input(handle, "x");
        draw(cx, handle);
        assert_eq!(text!(editor), source);
    }

    #[gpui_kit::test]
    fn live_preview_adds_a_block_below_with_alt_enter(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Para one\n\nPara two\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("move.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("Para one").unwrap()));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, "alt-enter");
        draw(cx, handle);
        assert!(cx.update(|cx| live.read(cx).caret_for_test()).is_some_and(|c| c > source.find("Para one").unwrap()));
        cx.simulate_input(handle, "New");
        draw(cx, handle);
        assert!(cx.update(|cx| editor.read(cx).value().to_string()).contains("New"));
    }

    #[gpui_kit::test]
    fn live_preview_formatting_keys_and_links(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Make this bold now\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("keys.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let p = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        let key = |cx: &mut TestAppContext, keys: &str| {
            cx.simulate_keystrokes(handle, &keys.replace("P-", &format!("{p}-")));
            draw(cx, handle);
        };
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test("Make this bold".len()));
        }).unwrap();
        draw(cx, handle);
        // ⌘B on "this bold" (selected by Shift and word moves), then off again.
        let (word, select) = if cfg!(target_os = "macos") { ("alt", "alt-shift") } else { ("ctrl", "ctrl-shift") };
        key(cx, &format!("{select}-left {select}-left P-b"));
        assert_eq!(text(cx), "Make **this bold** now\n");
        key(cx, "P-b");
        assert_eq!(text(cx), "Make this bold now\n");
        // ⌘I with no selection: the word at the caret.
        key(cx, &format!("{word}-right P-i"));
        assert_eq!(text(cx), "Make this bold *now*\n");
        key(cx, "P-z");
        // Headings, lists, checkboxes.
        key(cx, "P-2");
        assert!(text(cx).starts_with("## "), "{:?}", text(cx));
        key(cx, "P-0 P-shift-8");
        assert!(text(cx).starts_with("- "), "{:?}", text(cx));
        key(cx, "P-shift-8");
        assert!(!text(cx).starts_with("- "), "{:?}", text(cx));
        key(cx, "P-shift-l P-enter");
        assert!(text(cx).starts_with("- [x] "), "{:?}", text(cx));
        // ⌘K on a selection, then Escape: the selection is back as it was.
        key(cx, "end");
        key(cx, &format!("{select}-left"));
        let before = cx.update(|cx| live.read(cx).caret_for_test());
        key(cx, "P-k escape");
        for _ in 0..2 { cx.run_until_parked(); draw(cx, handle); }
        assert!(cx.update(|cx| live.read(cx).has_selection()));
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), before);
        // ⌘K on a selection: a new link, its address typed in the card.
        key(cx, "P-k");
        assert!(cx.update(|cx| live.read(cx).link_card_for_test(cx)).is_some());
        cx.simulate_input(handle, "https://enso.app");
        key(cx, "enter");
        assert!(text(cx).trim_end().ends_with("[now](https://enso.app)"), "{:?}", text(cx));
        // ⌘K on that link: its card, with its text and address.
        key(cx, "left P-k");
        assert_eq!(cx.update(|cx| live.read(cx).link_card_for_test(cx)), Some(("now".into(), "https://enso.app".into())));
        key(cx, "escape");
        assert!(cx.update(|cx| live.read(cx).link_card_for_test(cx)).is_none());
    }

    #[gpui_kit::test]
    fn live_preview_edits_table_cells_in_place(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "| Area | Status |\n| :--- | ---: |\n| Copy |  |";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("table.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let (live, editor) = cx.update(|cx| {
            let doc = &view.read(cx).documents[0];
            (doc.live.clone().unwrap(), doc.editor.clone())
        });
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        // A press anywhere in a cell lands in it: well past "Copy" (left
        // aligned) at its end, and in the padding before "Status" (right
        // aligned) at its start.
        let copy = cx.update(|cx| live.read(cx).text_bounds_for_test(source.find("Copy").unwrap()));
        let status = cx.update(|cx| live.read(cx).text_bounds_for_test(source.find("Status").unwrap()));
        let click = |cx: &mut TestAppContext, at: gpui_kit::Point<gpui_kit::Pixels>| {
            let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
            visual.simulate_click(at, gpui_kit::Modifiers::default());
            draw(cx, handle);
        };
        click(cx, gpui_kit::point(copy.left() + px(240.), copy.center().y));
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(source.find("Copy").unwrap() + 4));
        click(cx, gpui_kit::point(status.left() - px(6.), status.top() - px(4.)));
        assert_eq!(cx.update(|cx| live.read(cx).caret_for_test()), Some(source.find("Status").unwrap()));
        // Into "Copy": type, then Tab to the empty Status cell and type there.
        cx.update_window(handle, |_, window, cx| {
            let focus = live.read(cx).focus.clone();
            window.focus(&focus, cx);
            live.update(cx, |live, _| live.set_caret_for_test(source.find("Copy").unwrap() + 4));
        }).unwrap();
        draw(cx, handle);
        cx.simulate_input(handle, " text");
        cx.simulate_keystrokes(handle, "tab");
        cx.simulate_input(handle, "Ready | soon");
        draw(cx, handle);
        assert_eq!(text(cx), "| Area | Status |\n| :--- | ---: |\n| Copy text | Ready \\| soon |");
        // Enter on the last row: a new row, in the same column.
        cx.simulate_keystrokes(handle, "enter");
        cx.simulate_input(handle, "Later");
        draw(cx, handle);
        assert!(text(cx).ends_with("| Ready \\| soon |\n|  | Later |"), "{:?}", text(cx));
        // Shift+Tab back to the first cell of that row.
        cx.simulate_keystrokes(handle, "shift-tab");
        cx.simulate_input(handle, "Pack");
        draw(cx, handle);
        assert!(text(cx).ends_with("\n| Pack | Later |"), "{:?}", text(cx));
        // Arrows stay in the cell, as in Notion; Backspace at a cell's start
        // keeps the table.
        cx.simulate_keystrokes(handle, "up down right right home backspace");
        cx.simulate_input(handle, "<");
        draw(cx, handle);
        assert!(text(cx).ends_with("| Copy text | Ready \\| soon |\n| <Pack | Later |"), "{:?}", text(cx));
        // ⌘K in a cell opens the table's card.
        cx.simulate_keystrokes(handle, "cmd-k");
        draw(cx, handle);
        assert!(cx.update(|cx| live.read(cx).table_card_for_test()));
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert!(!cx.update(|cx| live.read(cx).table_card_for_test()));
        // Its rows and columns: the table is written back cell by cell.
        let op = |cx: &mut TestAppContext, op: &'static str| {
            cx.update_window(handle, |_, window, cx| live.update(cx, |live, cx| live.table_op_for_test(op, window, cx))).unwrap();
            draw(cx, handle);
        };
        op(cx, "row-above");
        cx.simulate_input(handle, "New");
        draw(cx, handle);
        assert_eq!(
            text(cx),
            "| Area | Status |\n| :--- | ---: |\n| Copy text | Ready \\| soon |\n| New |  |\n| <Pack | Later |"
        );
        op(cx, "delete-row");
        op(cx, "column-right");
        cx.simulate_input(handle, "Mid");
        draw(cx, handle);
        assert_eq!(
            text(cx),
            "| Area |  | Status |\n| :--- | --- | ---: |\n| Copy text |  | Ready \\| soon |\n| <Pack | Mid | Later |"
        );
        op(cx, "align-center");
        assert!(text(cx).contains("| :--- | :---: | ---: |"), "{:?}", text(cx));
        op(cx, "delete-column");
        assert_eq!(text(cx), "| Area | Status |\n| :--- | ---: |\n| Copy text | Ready \\| soon |\n| <Pack | Later |");
        // The + bars: a row under the table, a column beside it.
        op(cx, "add-row");
        cx.simulate_input(handle, "Last");
        draw(cx, handle);
        assert!(text(cx).ends_with("| <Pack | Later |\n| Last |  |"), "{:?}", text(cx));
        op(cx, "add-column");
        cx.simulate_input(handle, "Owner");
        draw(cx, handle);
        assert!(text(cx).starts_with("| Area | Status | Owner |\n| :--- | ---: | --- |"), "{:?}", text(cx));
    }

    #[gpui_kit::test]
    fn live_preview_link_card_shows_on_hover(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let source = "Plain words then [the docs](https://enso.app) here\n";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("hover.md")), source.into(), None, window, cx);
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); cx.run_until_parked(); }
        let live = cx.update(|cx| view.read(cx).documents[0].live.clone().unwrap());
        let card = |cx: &mut TestAppContext| cx.update(|cx| live.read(cx).link_card_for_test(cx));
        let (on, off) = cx.update(|cx| live.read(cx).link_points_for_test()).unwrap();
        let move_to = |cx: &mut TestAppContext, position| {
            let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
            visual.simulate_event(gpui_kit::MouseMoveEvent { position, pressed_button: None, modifiers: gpui_kit::Modifiers::none() });
        };
        move_to(cx, on);
        draw(cx, handle);
        // Not at once: after resting a moment.
        assert!(card(cx).is_none());
        cx.executor().advance_clock(std::time::Duration::from_millis(900));
        cx.run_until_parked();
        draw(cx, handle);
        assert_eq!(card(cx), Some(("the docs".into(), "https://enso.app".into())));
        // Off the link it waits a moment, so the pointer can reach it; on
        // the card, it stays.
        move_to(cx, off);
        draw(cx, handle);
        assert!(card(cx).is_some());
        let over = cx.update(|cx| live.read(cx).link_card_point_for_test()).unwrap();
        move_to(cx, over);
        draw(cx, handle);
        cx.executor().advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        draw(cx, handle);
        assert!(card(cx).is_some());
        // Off the card too: it goes.
        move_to(cx, off);
        draw(cx, handle);
        cx.executor().advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        draw(cx, handle);
        assert!(card(cx).is_none());
    }

    #[gpui_kit::test]
    fn deleting_asks_first_and_cancel_keeps_the_file(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-confirm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("keep.md"), "").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app
            })
        });
        cx.run_until_parked();
        // Confirming is on unless turned off in Settings.
        cx.update(|cx| assert!(crate::settings::confirm_delete(cx)));
        let _ = handle.update(cx, |_, window, cx| {
            view.update(cx, |app, cx| app.delete_entry(root.join("keep.md"), window, cx))
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(root.join("keep.md").is_file());
        draw(cx, handle);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn sidebar_moves_and_copies_keep_tabs_pointing_at_the_files(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let root = std::env::temp_dir().join(format!("enso-dnd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("folder")).unwrap();
        let outside = std::env::temp_dir().join(format!("enso-dnd-outside-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("note.md"), "note").unwrap();
        std::fs::write(outside.join("from finder.md"), "copied").unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.add_document(Some(root.join("note.md")), "note".into(), None, window, cx);
                app
            })
        });
        cx.run_until_parked();
        draw(cx, handle);
        // Dragging the open note into the folder moves the file; its tab follows.
        cx.update(|cx| view.update(cx, |app, cx| app.move_entry(root.join("note.md"), root.join("folder"), cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.documents[0].path.as_ref(), Some(&root.join("folder/note.md")));
            assert!(app.expanded.contains(&root.join("folder")));
        });
        assert!(root.join("folder/note.md").is_file() && !root.join("note.md").exists());
        cx.executor().advance_clock(std::time::Duration::from_millis(200));
        draw(cx, handle);
        // A Finder item dropped on the folder is copied in, twice with a number.
        for _ in 0..2 {
            cx.update(|cx| view.update(cx, |app, cx| {
                app.copy_into_folder(vec![outside.join("from finder.md")], root.join("folder"), cx)
            }));
            cx.run_until_parked();
        }
        assert!(root.join("folder/from finder.md").is_file());
        assert!(root.join("folder/from finder 2.md").is_file());
        assert!(outside.join("from finder.md").is_file());
        // Copies only land inside the workspace.
        cx.update(|cx| view.update(cx, |app, cx| app.copy_into_folder(vec![root.join("folder/note.md")], outside.clone(), cx)));
        cx.run_until_parked();
        assert!(!outside.join("note.md").exists());
        draw(cx, handle);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[gpui_kit::test]
    fn export_dialog_writes_the_chosen_format(cx: &mut TestAppContext) {
        use gpui_kit::BorrowAppContext;
        cx.update(|cx| {
            gpui_kit::init(cx); bind_view_keys(cx); super::settings::init(cx);
            cx.update_global::<super::settings::Preferences, _>(|p, _| p.reading.font = super::typography::ReadingFont::Poppins);
        });
        let root = std::env::temp_dir().join(format!("enso-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("pics")).unwrap();
        image::RgbImage::new(4, 4).save(root.join("pics/p.png")).unwrap();
        let note = root.join("Trip Notes.md");
        let text = "# Trip\n\n![photo](pics/p.png)\n";
        std::fs::write(&note, text).unwrap();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(note.clone()), text.into(), None, window, cx);
                app
            })
        });
        draw(cx, handle);
        let run = |cx: &mut TestAppContext, format, images, name: &str| {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |app, cx| {
                    app.open_export(window, cx);
                    let dialog = app.export_dialog.as_mut().unwrap();
                    dialog.choice.format = format;
                    dialog.choice.images = images;
                    cx.notify();
                })
            }).unwrap();
            draw(cx, handle);
            let target = root.join(name);
            cx.simulate_keystrokes(handle, "enter");
            cx.run_until_parked();
            cx.simulate_new_path_selection(|folder| {
                // Offered beside the note, under its name.
                assert_eq!(folder, root.as_path());
                Some(target)
            });
            cx.run_until_parked();
            draw(cx, handle);
        };
        run(cx, crate::export::Format::Html, false, "a.html");
        let html = std::fs::read_to_string(root.join("a/index.html")).unwrap();
        assert!(html.contains("<h1>Trip</h1>") && !html.contains("<img"));
        assert!(root.join("a/public/fonts/Poppins-Regular.ttf").is_file());
        assert!(std::fs::read_to_string(root.join("a/public/style.css")).unwrap().contains("font-family: \"Poppins\""));
        assert!(!root.join("a_files").exists());
        run(cx, crate::export::Format::Html, true, "b.html");
        assert!(root.join("b/public/images/p.png").is_file());
        run(cx, crate::export::Format::Pdf, true, "c.pdf");
        assert!(std::fs::read(root.join("c.pdf")).unwrap().starts_with(b"%PDF"));
        assert!(String::from_utf8_lossy(&std::fs::read(root.join("c.pdf")).unwrap()).contains("Poppins"));
        // The dialog offers the last choice again.
        assert!(cx.update(|cx| view.read(cx).export_choice.format) == crate::export::Format::Pdf);
        // Each export ends in one toast (its "Exporting…" one replaced).
        let toasts = cx.update(|cx| view.read(cx).toasts.iter().filter(|t| !t.leaving).count());
        assert_eq!(toasts, 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn toasts_replace_in_place_hide_themselves_and_stay_few(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Enso::new(window, cx))
        });
        let showing = |cx: &mut TestAppContext| cx.update(|cx| {
            view.read(cx).toasts.iter().filter(|t| !t.leaving).map(|t| t.toast.title.to_string()).collect::<Vec<_>>()
        });
        cx.update(|cx| view.update(cx, |app, cx| {
            app.toast(super::ui::toast::working("job", "Working…"), cx);
            app.toast(super::ui::toast::done("job", "Done", "detail"), cx);
        }));
        draw(cx, handle);
        // The spinner became the result: one toast, not two.
        assert_eq!(showing(cx), ["Done"]);
        cx.update(|cx| view.update(cx, |app, cx| {
            for n in 0..5 {
                app.toast(super::ui::toast::done(format!("n{n}"), format!("T{n}"), ""), cx);
            }
        }));
        draw(cx, handle);
        assert_eq!(showing(cx), ["T1", "T2", "T3", "T4"]);
        // A few seconds later they leave, and are gone once faded.
        cx.executor().advance_clock(std::time::Duration::from_secs(5));
        draw(cx, handle);
        assert!(showing(cx).is_empty());
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        draw(cx, handle);
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).toasts.is_empty()));
        // A working toast stays until it's finished; dismissing takes it away.
        cx.update(|cx| view.update(cx, |app, cx| app.toast(super::ui::toast::working("w", "Busy…"), cx)));
        cx.executor().advance_clock(std::time::Duration::from_secs(10));
        draw(cx, handle);
        assert_eq!(showing(cx), ["Busy…"]);
        cx.update(|cx| view.update(cx, |app, cx| app.dismiss_toast(&"w".into(), cx)));
        assert!(showing(cx).is_empty());
    }

    #[gpui_kit::test]
    fn pinned_tabs_stay_first_and_ignore_close_until_unpinned(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let paths: Vec<_> = ["a.md", "b.md", "c.md", "d.md"].iter().map(PathBuf::from).collect();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                for path in &paths { app.add_document(Some(path.clone()), String::new(), None, window, cx); }
                // d is active; pinning another tab must keep d active.
                app.toggle_tab_pin(2, cx);
                app.toggle_tab_pin(2, cx);
                assert_eq!(app.documents.iter().map(|d| d.title()).collect::<Vec<_>>(), ["c.md", "b.md", "a.md", "d.md"]);
                assert_eq!(app.documents[app.active.unwrap()].title(), "d.md");
                // Both drag directions stay on their side of the pin boundary.
                app.move_tab(3, 0, cx);
                app.move_tab(0, 3, cx);
                assert_eq!(app.documents.iter().map(|d| d.title()).collect::<Vec<_>>(), ["b.md", "c.md", "d.md", "a.md"]);
                assert_eq!(app.documents[app.active.unwrap()].title(), "d.md");
                // The close-button path must not even queue a save-and-close.
                app.documents[0].dirty = true;
                app.close_document(0, cx);
                assert!(!app.documents[0].close_after_save);
                assert_eq!(app.documents.len(), 4);
                app.documents[0].dirty = false;
                app.active = Some(0);
                app
            })
        });
        draw(cx, handle);
        let close = if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" };
        cx.simulate_keystrokes(handle, close);
        draw(cx, handle);
        cx.update(|cx| view.update(cx, |app, cx| {
            assert_eq!(app.documents.len(), 4);
            assert!(app.closed_tabs.is_empty());
            // Unpinning places b after the remaining pin and keeps it active.
            app.toggle_pin(cx);
            assert_eq!(app.documents.iter().map(|d| d.title()).collect::<Vec<_>>(), ["c.md", "b.md", "d.md", "a.md"]);
            assert_eq!(app.active, Some(1));
        }));
        draw(cx, handle);
        cx.simulate_keystrokes(handle, close);
        draw(cx, handle);
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.documents.iter().map(|d| d.title()).collect::<Vec<_>>(), ["c.md", "d.md", "a.md"]);
            assert!(app.documents[0].pinned);
            assert_eq!(app.closed_tabs.len(), 1);
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| {
                app.close_document(2, cx);
                app.close_document(1, cx);
                app.set_mode(Mode::Edit, window, cx);
            });
        }).unwrap();
        draw(cx, handle);
        for _ in 0..3 {
            cx.simulate_keystrokes(handle, close);
            draw(cx, handle);
        }
        cx.update(|cx| view.update(cx, |app, cx| {
            assert_eq!(app.documents.len(), 1, "the last pin survives close from the editor too");
            app.toggle_pin(cx);
        }));
        draw(cx, handle);
        cx.simulate_keystrokes(handle, close);
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).documents.is_empty()));
    }

    #[gpui_kit::test]
    fn pinned_tabs_restore_in_order_after_switching_workspaces(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx); bind_view_keys(cx);
            cx.set_global(super::session::Sessions::default());
        });
        let root = std::env::temp_dir().join(format!("enso-pinned-session-{}", std::process::id()));
        let one = root.join("one");
        let two = root.join("two");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let paths: Vec<_> = ["a.md", "b.md", "c.md", "d.md"].iter().map(|name| one.join(name)).collect();
        for path in &paths { std::fs::write(path, "text").unwrap(); }
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(one.clone(), cx);
                for path in &paths { app.add_document(Some(path.clone()), "text".into(), None, window, cx); }
                app.toggle_tab_pin(2, cx);
                app.toggle_tab_pin(2, cx);
                app.active = Some(2); // a, after c and b.
                app
            })
        });
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| app.switch_workspace(two.clone(), false, window, cx));
        }).unwrap();
        cx.run_until_parked();
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).documents.is_empty()), "workspace switching must close pins too");
        std::fs::remove_file(&paths[3]).unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| app.switch_workspace(one.clone(), false, window, cx));
        }).unwrap();
        cx.run_until_parked();
        draw(cx, handle);
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.documents.iter().map(|d| d.title()).collect::<Vec<_>>(), ["c.md", "b.md", "a.md"]);
            assert_eq!(app.documents.iter().map(|d| d.pinned).collect::<Vec<_>>(), [true, true, false]);
            assert_eq!(app.active, Some(2));
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn moving_a_tab_keeps_the_same_document_active(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let paths: Vec<_> = ["a.md", "b.md", "c.md"].iter().map(PathBuf::from).collect();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                for path in &paths { app.add_document(Some(path.clone()), String::new(), None, window, cx); }
                app.active = Some(0);
                app
            })
        });
        draw(cx, handle);
        let order = |cx: &mut TestAppContext| cx.update(|cx| {
            let app = view.read(cx);
            let names: Vec<_> = app.documents.iter().map(|d| d.path.clone().unwrap()).collect();
            (names, app.active)
        });
        // a moves to the end; it stays the active tab at its new place.
        cx.update(|cx| view.update(cx, |app, cx| app.move_tab(0, 2, cx)));
        assert_eq!(order(cx), (vec![paths[1].clone(), paths[2].clone(), paths[0].clone()], Some(2)));
        // c moves to the front, past the active a's neighbour; a stays active.
        cx.update(|cx| view.update(cx, |app, cx| app.move_tab(1, 0, cx)));
        assert_eq!(order(cx), (vec![paths[2].clone(), paths[1].clone(), paths[0].clone()], Some(2)));
        // Out of range is ignored.
        cx.update(|cx| view.update(cx, |app, cx| app.move_tab(0, 9, cx)));
        assert_eq!(order(cx).0.len(), 3);
        draw(cx, handle);
    }

    #[gpui_kit::test]
    fn shortcut_swaps_split_sides_from_editor_and_reader_and_remembers_it(cx: &mut TestAppContext) {
        use gpui_kit::BorrowAppContext;
        let path = std::env::temp_dir().join(format!("enso-split-shortcut-{}", std::process::id()));
        cx.update(|cx| {
            gpui_kit::init(cx); bind_view_keys(cx); super::settings::init(cx);
            cx.update_global::<super::settings::Preferences, _>(|p, _| {
                p.reader_first = false;
                p.split_order_path = Some(path.clone());
            });
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(None, "# Heading\n\nBody".into(), None, window, cx);
                app
            })
        });
        draw(cx, handle);
        let shortcut = if cfg!(target_os = "macos") { "cmd-shift-\\" } else { "ctrl-shift-\\" };
        cx.simulate_keystrokes(handle, shortcut);
        assert!(!cx.update(|cx| super::settings::reader_first(cx)), "Read mode does not swap");
        cx.update_window(handle, |_, w, cx| view.update(cx, |app, cx| app.set_mode(Mode::Split, w, cx))).unwrap();
        draw(cx, handle);
        cx.simulate_keystrokes(handle, shortcut);
        draw(cx, handle);
        assert!(cx.update(|cx| super::settings::reader_first(cx)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "reader-first");
        cx.update_window(handle, |_, w, cx| view.update(cx, |app, cx| app.focus.focus(w, cx))).unwrap();
        // macOS reports Shift+backslash as the shifted character `|`, with
        // Shift consumed, rather than as an unshifted key plus a modifier.
        let shifted_character = if cfg!(target_os = "macos") { "cmd-|" } else { "ctrl-|" };
        cx.simulate_keystrokes(handle, shifted_character);
        draw(cx, handle);
        assert!(!cx.update(|cx| super::settings::reader_first(cx)));
        assert!(cx.update(|cx| view.read(cx).mode == Mode::Split));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "editor-first");
        let retained_shift = if cfg!(target_os = "macos") { "cmd-shift-|" } else { "ctrl-shift-|" };
        cx.simulate_keystrokes(handle, retained_shift);
        draw(cx, handle);
        assert!(cx.update(|cx| super::settings::reader_first(cx)));
        assert!(cx.update(|cx| view.read(cx).mode == Mode::Split));
        // Without Shift, the same physical key still only toggles Split.
        let toggle = if cfg!(target_os = "macos") { "cmd-\\" } else { "ctrl-\\" };
        cx.simulate_keystrokes(handle, toggle);
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).mode == Mode::Read));
        cx.simulate_keystrokes(handle, toggle);
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).mode == Mode::Split));
        assert!(cx.update(|cx| super::settings::reader_first(cx)));
        std::fs::remove_file(path).unwrap();
    }

    #[gpui_kit::test]
    fn fullscreen_svg_images_stay_inside_the_viewport(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let path = std::env::temp_dir().join(format!("enso-fullscreen-{}.svg", std::process::id()));
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100%" height="100%" viewBox="0 0 2000 1000"><rect width="2000" height="1000" fill="#f97316"/></svg>"##;
        std::fs::write(&path, svg).unwrap();
        assert!(image::image_dimensions(&path).is_err(), "SVG uses the unknown-dimensions path");
        let (handle, view) = crate::test_window(WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: Default::default(), size: size(px(1000.), px(700.)) })),
            ..Default::default()
        }, cx, |window, cx| cx.new(|cx| {
            let mut app = Enso::new(window, cx);
            app.open_lightbox(super::media::Lightbox::Image(path.clone()), window, cx);
            app
        }));
        for viewport in [size(px(1000.), px(700.)), size(px(520.), px(700.)), size(px(1400.), px(800.))] {
            cx.simulate_window_resize(handle, viewport);
            for _ in 0..4 { draw(cx, handle); }
            let mut visual = gpui_kit::VisualTestContext::from_window(handle, cx);
            let frame = visual.debug_bounds("lightbox-image-frame").unwrap();
            let picture = visual.debug_bounds("lightbox-picture").unwrap();
            assert!(frame.size.width <= viewport.width * 0.9 + px(1.));
            assert!(frame.size.height <= viewport.height * 0.86 + px(1.));
            assert!(picture.left() >= px(0.) && picture.right() <= viewport.width);
            assert!(picture.top() >= px(0.) && picture.bottom() <= viewport.height);
        }
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).lightbox.is_none()));
        assert_eq!(std::fs::read(&path).unwrap(), svg);
        cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[gpui_kit::test]
    fn diagrams_copy_save_and_open_full_size(cx: &mut TestAppContext) {
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let dir = std::env::temp_dir().join(format!("enso-media-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = "flowchart LR\n  A --> B";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Enso::new(window, cx))
        });
        draw(cx, handle);
        // Copy: a PNG on the clipboard.
        cx.update(|cx| view.update(cx, |app, cx| app.copy_diagram(source, cx)));
        let copied = cx.update(|cx| cx.read_from_clipboard()).expect("clipboard");
        match copied.entries().first() {
            Some(gpui_kit::ClipboardEntry::Image(image)) => {
                assert_eq!(image.format(), gpui_kit::ImageFormat::Png);
                assert!(image.bytes().starts_with(b"\x89PNG"));
            }
            other => panic!("expected an image, got {other:?}"),
        }
        // Save as PNG and as SVG, wherever the dialog says.
        for (format, name, magic) in [
            (super::media::DiagramFormat::Png, "d.png", &b"\x89PNG"[..]),
            (super::media::DiagramFormat::Svg, "d.svg", &b"<svg"[..]),
        ] {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |app, cx| app.save_diagram(source, format, Some(dir.clone()), window, cx))
            }).unwrap();
            cx.run_until_parked();
            let target = dir.join(name);
            cx.simulate_new_path_selection(|_| Some(target));
            cx.run_until_parked();
            assert!(std::fs::read(dir.join(name)).unwrap().starts_with(magic), "{name}");
        }
        // Full size opens, and Escape closes it.
        let drawn = crate::diagram::render(source, false).unwrap();
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| {
            app.open_lightbox(super::media::Lightbox::Diagram { svg: drawn.svg.clone(), width: drawn.width, height: drawn.height }, window, cx)
        })).unwrap();
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).lightbox.is_some()));
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).lightbox.is_none()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[gpui_kit::test]
    fn ctrl_shift_backslash_swaps_the_split_sides(cx: &mut TestAppContext) {
        // Cmd on macOS, Ctrl elsewhere; the shifted key also arrives as `|`
        // from some keyboards. On macOS, Ctrl keys are left to text fields.
        cx.update(|cx| {
            bind_view_keys(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let swaps = |typed: &'static str| {
                let keystroke = gpui_kit::Keystroke::parse(typed).map_err(|e| e.to_string()).unwrap();
                keymap
                    .bindings_for_action(&super::SwapSplitSides)
                    .any(|binding| binding.match_keystrokes(&[keystroke.clone()]) == Some(false))
            };
            let typed = if cfg!(target_os = "macos") {
                ["cmd-shift-\\", "cmd-|"]
            } else {
                ["ctrl-shift-\\", "ctrl-|"]
            };
            for typed in typed {
                assert!(swaps(typed), "{typed} doesn't swap the split sides");
            }
            if cfg!(target_os = "macos") {
                assert!(!swaps("ctrl-shift-\\") && !swaps("ctrl-|"));
            }
        });
    }

    #[gpui_kit::test]
    fn macos_leaves_control_letters_to_text_fields(cx: &mut TestAppContext) {
        if !cfg!(target_os = "macos") {
            return;
        }
        cx.update(|cx| {
            bind_view_keys(cx);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            // Only tab cycling uses Control on macOS.
            for binding in keymap.bindings() {
                let keys = binding.keystrokes();
                if let [key] = keys
                    && key.modifiers().control
                {
                    assert!(key.key() == "tab", "Ctrl+{} is bound on macOS", key.key());
                }
            }
        });
    }

    #[gpui_kit::test]
    fn ctrl_tab_cycles_through_the_tabs(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            super::bind_markdown_keys(cx);
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                for name in ["a.md", "b.md", "c.md"] {
                    app.add_document(Some(PathBuf::from(name)), "text".into(), None, window, cx);
                }
                app.active = Some(0);
                app
            })
        });
        draw(cx, handle);
        let active = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).active);
        cx.simulate_keystrokes(handle, "ctrl-tab");
        draw(cx, handle);
        assert_eq!(active(cx), Some(1));
        // Back past the first tab wraps around to the last.
        cx.simulate_keystrokes(handle, "ctrl-shift-tab ctrl-shift-tab");
        draw(cx, handle);
        assert_eq!(active(cx), Some(2));
        // In the editor too, without typing anything.
        cx.update(|cx| view.update(cx, |app, cx| { app.mode = Mode::Edit; cx.notify(); }));
        draw(cx, handle);
        let editor = cx.update(|cx| view.read(cx).documents[2].editor.clone());
        cx.update_window(handle, |_, window, cx| editor.focus_handle(cx).focus(window, cx)).unwrap();
        cx.simulate_keystrokes(handle, "ctrl-tab");
        draw(cx, handle);
        assert_eq!(active(cx), Some(0));
        assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), "text");
    }

    #[gpui_kit::test]
    fn cmd_b_toggles_the_sidebar_except_in_the_markdown_editor(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            super::bind_markdown_keys(cx);
        });
        let text = "hello";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("note.md")), text.into(), None, window, cx);
                app
            })
        });
        draw(cx, handle);
        let key = if cfg!(target_os = "macos") { "cmd-b" } else { "ctrl-b" };
        let open = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).sidebar_open);
        // Reading: the keys collapse the sidebar, and bring it back.
        assert!(open(cx));
        cx.simulate_keystrokes(handle, key);
        draw(cx, handle);
        assert!(!open(cx));
        cx.simulate_keystrokes(handle, key);
        draw(cx, handle);
        assert!(open(cx));
        // Typing in the Markdown editor: they're Bold, and the sidebar stays.
        cx.update(|cx| view.update(cx, |app, cx| { app.mode = Mode::Edit; cx.notify(); }));
        draw(cx, handle);
        let editor = cx.update(|cx| view.read(cx).documents[0].editor.clone());
        cx.update_window(handle, |_, window, cx| {
            editor.focus_handle(cx).focus(window, cx);
            editor.update(cx, |e, cx| e.set_selected_range(0..text.len(), cx));
        }).unwrap();
        cx.simulate_keystrokes(handle, key);
        draw(cx, handle);
        assert!(open(cx));
        assert_eq!(cx.update(|cx| editor.read(cx).value().to_string()), "**hello**");
    }

    #[gpui_kit::test]
    fn a_locked_page_takes_no_edits(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            super::bind_markdown_keys(cx);
        });
        let text = "- [ ] task\n\nhello";
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("locked.md")), text.into(), None, window, cx);
                app.mode = Mode::Edit;
                app
            })
        });
        draw(cx, handle);
        let editor = cx.update(|cx| view.read(cx).documents[0].editor.clone());
        cx.update_window(handle, |_, window, cx| {
            editor.focus_handle(cx).focus(window, cx);
            editor.update(cx, |e, cx| e.set_selected_range(text.len()..text.len(), cx));
        }).unwrap();
        cx.update(|cx| view.update(cx, |app, cx| app.toggle_lock(cx)));
        draw(cx, handle);
        let value = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        // Typing, a formatting shortcut, the reader's checkbox, the slash menu.
        cx.simulate_input(handle, " more");
        let bold = if cfg!(target_os = "macos") { "cmd-b" } else { "ctrl-b" };
        cx.simulate_keystrokes(handle, bold);
        let id = editor.entity_id();
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.toggle_read_task(id, 2, window, cx))).unwrap();
        cx.simulate_keystrokes(handle, "enter /");
        draw(cx, handle);
        assert_eq!(value(cx), text);
        assert!(cx.update(|cx| view.read(cx).palette.is_none()));
        // Unlocked, the same typing lands.
        cx.update(|cx| view.update(cx, |app, cx| app.toggle_lock(cx)));
        draw(cx, handle);
        cx.simulate_input(handle, "!");
        assert_eq!(value(cx), format!("{text}!"));
    }

    #[gpui_kit::test]
    fn clicking_the_reader_moves_the_editor_there(cx: &mut TestAppContext) {
        // The classic reader's own controls (large notes use it).
        crate::use_classic_reader_for_test();
        use gpui_kit::{Modifiers, VisualTestContext, point};
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let mut source = String::new();
        for n in 0..12 {
            source.push_str(&format!("## Section {n}\n\nSome words for section {n}.\n\n"));
        }
        source.push_str("- one\n- two\n- three\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn x() {}\n```\n");
        let text = source.clone();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("click.md")), text, None, window, cx);
                app
            })
        });
        cx.update_window(handle, |_, window, cx| view.update(cx, |app, cx| app.set_mode(Mode::Split, window, cx))).unwrap();
        for _ in 0..3 {
            draw(cx, handle);
        }
        // The reader lists one item per top-level block, as the source has.
        let blocks = super::top_level_blocks(&source);
        let (count, bounds) = cx.update(|cx| {
            let app = view.read(cx);
            let preview = app.documents[0].preview.read(cx);
            (preview.list_state().item_count(), preview.list_state().bounds_for_item(5))
        });
        assert_eq!(count, blocks.len());
        let bounds = bounds.expect("block 5 is on screen");
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_click(point(bounds.left() + px(4.), bounds.center().y), Modifiers::default());
        draw(cx, handle);
        let cursor = cx.update(|cx| view.read(cx).documents[0].editor.read(cx).cursor());
        assert_eq!(cursor, blocks[5].start, "caret at {:?}", &source[cursor..cursor + 20]);
    }

    #[gpui_kit::test]
    fn the_reader_lists_one_item_per_block_for_the_features_sample(cx: &mut TestAppContext) {
        // The classic reader's own controls (large notes use it).
        crate::use_classic_reader_for_test();
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let source = include_str!("../Get Started.md").to_string()
            + "\n\n> quote\n>\n> > nested\n\n<table><tr><td>x</td></tr></table>\n\n<img src=\"a.png\" width=\"50%\" />\n\nA footnote.[^1]\n\n[^1]: Note.\n[gfm]: https://example.com\n\n$$\nE = mc^2\n$$\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\n- [x] done\n\n---\n";
        let text = source.clone();
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.add_document(Some(PathBuf::from("sample.md")), text, None, window, cx);
                app
            })
        });
        for _ in 0..3 {
            draw(cx, handle);
        }
        let count = cx.update(|cx| view.read(cx).documents[0].preview.read(cx).list_state().item_count());
        assert_eq!(count, super::top_level_blocks(&source).len());
    }

    #[gpui_kit::test]
    fn dragging_tabs_both_ways_including_gaps_and_end_of_strip(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, VisualTestContext, point};
        cx.update(|cx| { gpui_kit::init(cx); bind_view_keys(cx); });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                for name in ["a.md", "b.md", "c.md"] {
                    app.add_document(Some(PathBuf::from(name)), String::new(), None, window, cx);
                }
                app.active = Some(0);
                app
            })
        });
        draw(cx, handle);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let order = |cx: &mut TestAppContext| cx.update(|cx| {
            let app = view.read(cx);
            (app.documents.iter().map(|doc| doc.title()).collect::<Vec<_>>(), app.active)
        });
        let mut drag = |from: usize, to: usize, after: bool, cx: &mut TestAppContext| {
            draw(cx, handle);
            let selectors = ["file-tab-0", "file-tab-1", "file-tab-2"];
            let start = visual.debug_bounds(selectors[from]).unwrap().center();
            let target = visual.debug_bounds(selectors[to]).unwrap();
            // Test insertion gaps. The strip starts at the first pill's edge.
            let finish = point(
                if after { target.right() + px(2.) }
                else if to == 0 { target.left() + px(2.) }
                else { target.left() - px(1.) },
                target.center().y,
            );
            visual.simulate_mouse_move(start, None, Modifiers::default());
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(start + point(px(5.), px(0.)), Some(MouseButton::Left), Modifiers::default());
            draw(cx, handle);
            visual.simulate_mouse_move(finish, Some(MouseButton::Left), Modifiers::default());
            draw(cx, handle);
            visual.simulate_mouse_up(finish, MouseButton::Left, Modifiers::default());
            draw(cx, handle);
        };
        drag(0, 2, true, cx);
        assert_eq!(order(cx), (vec!["b.md".to_string(), "c.md".to_string(), "a.md".to_string()], Some(2)));
        drag(2, 0, false, cx);
        assert_eq!(order(cx), (vec!["a.md".to_string(), "b.md".to_string(), "c.md".to_string()], Some(0)));
        drag(0, 1, true, cx);
        assert_eq!(order(cx), (vec!["b.md".to_string(), "a.md".to_string(), "c.md".to_string()], Some(1)));
        drag(1, 0, false, cx);
        assert_eq!(order(cx), (vec!["a.md".to_string(), "b.md".to_string(), "c.md".to_string()], Some(0)));
        // Dropping beside the source is a no-op; dropping outside cancels.
        drag(0, 0, true, cx);
        assert_eq!(order(cx), (vec!["a.md".to_string(), "b.md".to_string(), "c.md".to_string()], Some(0)));
        let start = visual.debug_bounds("file-tab-0").unwrap().center();
        let outside = point(start.x, start.y + px(80.));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(start + point(px(5.), px(0.)), Some(MouseButton::Left), Modifiers::default());
        draw(cx, handle);
        visual.simulate_mouse_move(outside, Some(MouseButton::Left), Modifiers::default());
        draw(cx, handle);
        visual.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
        draw(cx, handle);
        assert_eq!(order(cx), (vec!["a.md".to_string(), "b.md".to_string(), "c.md".to_string()], Some(0)));
    }

    #[gpui_kit::test]
    fn close_file_with_no_tabs_closes_the_window(cx: &mut TestAppContext) {
        use gpui_kit::VisualTestContext;
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
        });
        let (handle, _view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut view = Enso::new(window, cx);
                view.add_document(Some(PathBuf::from("a.md")), "a".into(), None, window, cx);
                view
            })
        });
        draw(cx, handle);
        let mut visual = VisualTestContext::from_window(handle, cx);
        assert!(visual.debug_bounds("document-menu-trigger").is_some());
        assert_eq!(visual.debug_bounds("document-header-spacer").is_some(), super::CUSTOM_TITLEBAR);
        // The first press closes the tab, the window stays.
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" });
        draw(cx, handle);
        assert!(cx.update(|cx| cx.windows().contains(&handle)));
        assert!(visual.debug_bounds("document-menu-trigger").is_none());
        assert!(visual.debug_bounds("document-header-spacer").is_none());
        // With no tabs left, the next one closes the window.
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" });
        cx.run_until_parked();
        assert!(!cx.update(|cx| cx.windows().contains(&handle)));
    }

    #[gpui_kit::test]
    fn only_recently_viewed_documents_keep_a_preview(cx: &mut TestAppContext) {
        crate::use_classic_reader_for_test();
        cx.update(|cx| gpui_kit::init(cx));
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut view = Enso::new(window, cx);
                for n in 0..5 {
                    view.add_document(
                        Some(PathBuf::from(format!("n{n}.md"))),
                        format!("# Note {n}"),
                        None,
                        window,
                        cx,
                    );
                }
                view
            })
        });
        let view_tab = |cx: &mut TestAppContext, i: usize| {
            cx.update(|cx| view.update(cx, |view, cx| {
                view.active = Some(i);
                cx.notify();
            }));
            draw(cx, handle);
        };
        let loaded = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                view.read(cx)
                    .documents
                    .iter()
                    .map(|d| d.preview_loaded)
                    .collect::<Vec<_>>()
            })
        };
        draw(cx, handle);
        // Opening five files parsed only the one shown.
        assert_eq!(loaded(cx), [false, false, false, false, true]);
        for i in [0, 1, 2] {
            view_tab(cx, i);
        }
        // Three kept; the oldest (4) dropped its preview.
        assert_eq!(loaded(cx), [true, true, true, false, false]);
        // Coming back to it parses it again.
        view_tab(cx, 4);
        assert_eq!(loaded(cx), [false, true, true, false, true]);
        cx.update(|cx| {
            let text = view.read(cx).documents[4].preview.read(cx).rendered_text();
            assert!(text.as_str().contains("Note 4"), "{:?}", text.as_str());
        });
    }

    #[gpui_kit::test]
    fn tree_menus_create_inside_the_clicked_folder(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, VisualTestContext};
        let root = std::env::temp_dir().join(format!("enso-tree-menu-{}", std::process::id()));
        let folder = root.join("Notes");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(root.join("sample.md"), "Original").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            crate::live::init(cx);
            crate::settings::init(cx);
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.sidebar_open = true;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); }
        let open = |cx: &mut TestAppContext, selector: &'static str, button| {
            let mut visual = VisualTestContext::from_window(handle, cx);
            let pos = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_mouse_move(pos, None, Modifiers::none());
            visual.simulate_mouse_down(pos, button, Modifiers::none());
            visual.simulate_mouse_up(pos, button, Modifiers::none());
            for _ in 0..3 { draw(cx, handle); }
        };
        let draft = |cx: &mut TestAppContext| cx.update_window(handle, |_, window, cx| {
            let app = view.read(cx);
            assert!(app.expanded.contains(&folder));
            assert_eq!(app.naming.as_ref().unwrap().dir, folder);
            assert!(app.filename.focus_handle(cx).is_focused(window));
            app.filename.read(cx).value().to_string()
        }).unwrap();
        open(cx, "sidebar-file-menu", MouseButton::Left);
        assert!(cx.update(|cx| view.read(cx).documents.is_empty()));
        cx.simulate_keystrokes(handle, "down down enter");
        draw(cx, handle);
        assert_eq!(cx.update(|cx| view.read(cx).renaming.clone()), Some(root.join("sample.md")));
        assert_eq!(cx.update(|cx| view.read(cx).rename_input.read(cx).value().to_string()), "sample");
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        open(cx, "sidebar-folder-menu", MouseButton::Left);
        assert!(!cx.update(|cx| view.read(cx).expanded.contains(&folder)));
        cx.simulate_keystrokes(handle, "down down enter");
        draw(cx, handle);
        assert_eq!(draft(cx), "New Folder");
        cx.simulate_keystrokes(handle, "escape");
        draw(cx, handle);
        assert!(cx.update(|cx| view.read(cx).naming.is_none()));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        open(cx, "sidebar-folder-name", MouseButton::Right);
        cx.simulate_keystrokes(handle, "down enter");
        draw(cx, handle);
        assert_eq!(draft(cx), "New Document");
        cx.simulate_keystrokes(handle, "backspace enter");
        draw(cx, handle);
        assert_eq!(draft(cx), "");
        cx.simulate_input(handle, "bad/name");
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert_eq!(draft(cx), "bad/name");
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" });
        cx.simulate_input(handle, "Ideas");
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert!(folder.join("Ideas.md").is_file());
        assert_eq!(cx.update(|cx| view.read(cx).documents.len()), 1);
        open(cx, "sidebar-folder-menu", MouseButton::Left);
        cx.simulate_keystrokes(handle, "down down enter");
        draw(cx, handle);
        assert_eq!(draft(cx), "New Folder");
        cx.simulate_keystrokes(handle, "enter");
        draw(cx, handle);
        assert!(folder.join("New Folder").is_dir());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui_kit::test]
    fn tree_clicks_toggle_folders_and_double_click_renames_only_files(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, VisualTestContext};

        let root = std::env::temp_dir().join(format!("enso-tree-clicks-{}", std::process::id()));
        let folder = root.join("Folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(root.join("note.md"), "hi").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut app = Enso::new(window, cx);
                app.open_folder(root.clone(), cx);
                app.sidebar_open = true;
                app
            })
        });
        for _ in 0..3 { draw(cx, handle); }
        let click = |cx: &mut TestAppContext, selector: &'static str, click_count| {
            let mut visual = VisualTestContext::from_window(handle, cx);
            let position = visual.debug_bounds(selector).unwrap().center();
            let button = MouseButton::Left;
            let modifiers = Modifiers::none();
            visual.simulate_event(MouseDownEvent { position, button, modifiers, click_count, first_mouse: false });
            visual.simulate_event(MouseUpEvent { position, button, modifiers, click_count });
            draw(cx, handle);
        };
        for (count, expanded) in [(1, true), (2, false), (3, true), (1, false), (2, true), (3, false)] {
            click(cx, "sidebar-folder-name", count);
            cx.update(|cx| {
                let app = view.read(cx);
                assert_eq!(app.expanded.contains(&folder), expanded);
                assert!(app.renaming.is_none());
            });
        }
        cx.simulate_keystrokes(handle, "enter");
        assert!(cx.update(|cx| view.read(cx).renaming.is_none()));
        click(cx, "sidebar-file-name", 1);
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.documents.len(), 1);
            assert!(app.renaming.is_none());
        });
        click(cx, "sidebar-file-name", 2);
        draw(cx, handle);
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.renaming.as_ref(), Some(&root.join("note.md")));
            assert_eq!(app.documents.len(), 1);
        });
        cx.simulate_input(handle, "updated");
        cx.simulate_keystrokes(handle, "enter");
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(root.join("updated.md")).unwrap(), "hi");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[gpui_kit::test]
    fn tree_shortcuts_rename_and_clean_up_deleted_entries(cx: &mut TestAppContext) {
        let root = std::env::temp_dir().join(format!("enso-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let note = root.join("note.md");
        std::fs::write(&note, "hi").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut view = Enso::new(window, cx);
                view.open_folder(root.clone(), cx);
                view.selected = Some(note.clone());
                view
            })
        });
        draw(cx, handle);
        // Rename opens the name field on the selected row, which stays open
        // to type in, and Enter renames the file on disk.
        cx.simulate_keystrokes(handle, "f2");
        cx.update(|cx| assert_eq!(view.read(cx).renaming.as_ref(), Some(&note)));
        draw(cx, handle);
        cx.update(|cx| assert_eq!(view.read(cx).renaming.as_ref(), Some(&note)));
        cx.simulate_input(handle, "renamed");
        cx.simulate_keystrokes(handle, "enter");
        cx.run_until_parked();
        assert!(root.join("renamed.md").exists(), "rename did not happen");
        std::fs::rename(root.join("renamed.md"), &note).unwrap();
        cx.update(|cx| view.update(cx, |view, _| view.selected = Some(note.clone())));

        // Forgetting a deleted entry closes its tab and clears the selection.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.renaming = None;
                view.add_document(Some(note.clone()), "hi".into(), None, window, cx);
                view.forget_entry(&note, cx);
                assert!(view.documents.is_empty());
                assert!(view.selected.is_none());
            })
        })
        .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[gpui_kit::test]
    fn markdown_shortcuts_edit_and_fall_through(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
            super::bind_markdown_keys(cx);
        });
        let (handle, view) = crate::test_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut view = Enso::new(window, cx);
                view.add_document(
                    Some(PathBuf::from("note.md")),
                    "- one".into(),
                    None,
                    window,
                    cx,
                );
                view.mode = Mode::Edit;
                view
            })
        });
        draw(cx, handle);
        let editor = cx.update(|cx| view.read(cx).documents[0].editor.clone());
        let set = |cx: &mut TestAppContext, range: std::ops::Range<usize>| {
            cx.update_window(handle, |_, window, cx| {
                editor.focus_handle(cx).focus(window, cx);
                editor.update(cx, |e, cx| e.set_selected_range(range, cx));
            })
            .unwrap();
        };
        let text = |cx: &mut TestAppContext| cx.update(|cx| editor.read(cx).value().to_string());
        let primary = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };

        // Enter continues the list, Tab nests the new item, a second Enter on
        // the empty item steps it back out.
        set(cx, 5..5);
        cx.simulate_keystrokes(handle, "enter");
        assert_eq!(text(cx), "- one\n- ");
        cx.simulate_keystrokes(handle, "tab");
        assert_eq!(text(cx), "- one\n  - ");
        cx.simulate_keystrokes(handle, "enter");
        assert_eq!(text(cx), "- one\n- ");
        cx.simulate_keystrokes(handle, "enter");
        assert_eq!(text(cx), "- one\n");
        // Outside a list Enter and Tab keep their usual meaning.
        cx.simulate_input(handle, "word");
        cx.simulate_keystrokes(handle, "enter");
        assert_eq!(text(cx), "- one\nword\n");
        // Formatting shortcuts.
        set(cx, 6..10);
        cx.simulate_keystrokes(handle, &format!("{primary}-b"));
        assert_eq!(text(cx), "- one\n**word**\n");
        cx.simulate_keystrokes(handle, &format!("{primary}-2"));
        assert_eq!(text(cx), "- one\n## **word**\n");
        cx.simulate_keystrokes(handle, &format!("{primary}-z"));
        assert_eq!(text(cx), "- one\n**word**\n");
    }

    #[gpui_kit::test]
    fn repeated_shortcuts_replace_editor_with_reader(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
        });
        let source = if let Ok(path) = std::env::var("ENSO_BENCH_FILE") {
            crate::files::read_text(std::path::Path::new(&path)).unwrap()
        } else {
            "# A heading\n\nSome **Markdown** text.\n\n".repeat(32_000)
        };
        let expected = source.clone();
        let sections = reader::LargeReader::index(&source);
        let (handle, view) = crate::test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: size(px(1000.), px(700.)),
                })),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    let mut view = Enso::new(window, cx);
                    view.add_document(
                        Some(PathBuf::from("large.md")),
                        source,
                        Some(sections),
                        window,
                        cx,
                    );
                    view
                })
            },
        );
        draw(cx, handle);
        for iteration in 0..4 {
            let started = std::time::Instant::now();
            cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-e" } else { "ctrl-e" });
            draw(cx, handle);
            if iteration == 0 {
                eprintln!("First Edit transition: {:?}", started.elapsed());
            }
            cx.update_window(handle, |_, window, cx| {
                let state = view.read(cx);
                assert!(state.mode == Mode::Edit);
                assert!(
                    state.documents[0]
                        .editor
                        .focus_handle(cx)
                        .is_focused(window)
                );
                assert_eq!(
                    state.documents[0].editor.read(cx).value(),
                    expected.as_str()
                );
            })
            .unwrap();
            // Match the reported case: leave Edit while scrolled deep into
            // a large file, rather than only testing the first screenful.
            cx.update_window(handle, |_, window, cx| {
                let editor = view.read(cx).documents[0].editor.clone();
                editor.update(cx, |editor, cx| {
                    editor.set_cursor_position(
                        gpui_kit::component::input::Position::new(124_000, 0),
                        window,
                        cx,
                    )
                });
            })
            .unwrap();
            draw(cx, handle);
            cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-e" } else { "ctrl-e" });
            draw(cx, handle);
            cx.update_window(handle, |_, window, cx| {
                let state = view.read(cx);
                assert!(state.mode == Mode::Read);
                let doc = &state.documents[0];
                let cursor = doc.editor.read(cx).cursor();
                let range = doc
                    .large_reader
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .visible_source_range()
                    .unwrap();
                assert!(
                    range.start <= cursor && cursor <= range.end,
                    "cursor {cursor} outside visible source {range:?}"
                );
                assert!(
                    !state.documents[0]
                        .editor
                        .focus_handle(cx)
                        .is_focused(window)
                );
                assert!(!state.documents[0].dirty);
            })
            .unwrap();
        }
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-\\" } else { "ctrl-\\" });
        draw(cx, handle);
        cx.update(|cx| {
            let state = view.read(cx);
            assert!(state.mode == Mode::Split);
            let doc = &state.documents[0];
            let cursor = doc.editor.read(cx).cursor();
            let range = doc
                .large_reader
                .as_ref()
                .unwrap()
                .read(cx)
                .visible_source_range()
                .unwrap();
            assert!(range.start <= cursor && cursor <= range.end);
        });
        // Move the preview elsewhere, then click in the source editor. The
        // preview must follow the click without toggling modes again.
        let before_cursor = cx
            .update_window(handle, |_, _, cx| {
                let state = view.read(cx);
                let doc = &state.documents[0];
                let cursor = doc.editor.read(cx).cursor();
                let reader = doc.large_reader.as_ref().unwrap().clone();
                reader.update(cx, |reader, cx| {
                    reader.reveal_source(expected.len() - 1, cx)
                });
                cursor
            })
            .unwrap();
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| {
            use gpui_kit::InputEvent as _;
            let bounds = view.read(cx).documents[0].editor.read(cx).input_bounds();
            let position = gpui_kit::point(bounds.left() + px(100.), bounds.top() + px(100.));
            window.dispatch_event(
                gpui_kit::MouseDownEvent {
                    button: gpui_kit::MouseButton::Left,
                    position,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                gpui_kit::MouseUpEvent {
                    button: gpui_kit::MouseButton::Left,
                    position,
                    modifiers: Default::default(),
                    click_count: 1,
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        draw(cx, handle);
        cx.update(|cx| {
            let state = view.read(cx);
            let doc = &state.documents[0];
            let cursor = doc.editor.read(cx).cursor();
            assert_ne!(cursor, before_cursor);
            let range = doc
                .large_reader
                .as_ref()
                .unwrap()
                .read(cx)
                .visible_source_range()
                .unwrap();
            assert!(
                range.start <= cursor && cursor <= range.end,
                "click at {cursor} outside preview {range:?}"
            );
        });
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-\\" } else { "ctrl-\\" });
        draw(cx, handle);
        cx.update(|cx| assert!(view.read(cx).mode == Mode::Read));
    }
    #[gpui_kit::test]
    fn closing_tabs_flushes_saves_and_keeps_async_writes_on_the_right_file(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_view_keys(cx);
        });
        let directory = std::env::temp_dir().join(format!("enso-close-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let paths: Vec<_> = ["a.md", "b.md", "c.md"]
            .into_iter()
            .map(|name| directory.join(name))
            .collect();
        for path in &paths {
            std::fs::write(path, "original").unwrap();
        }
        let (handle, view) = crate::test_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: size(px(1000.), px(700.)),
                })),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    let mut view = Enso::new(window, cx);
                    for path in &paths {
                        view.add_document(
                            Some(path.clone()),
                            "original".into(),
                            None,
                            window,
                            cx,
                        );
                    }
                    view
                })
            },
        );
        draw(cx, handle);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                for index in [1, 2] {
                    view.documents[index].editor.update(cx, |state, cx| {
                        state.set_value(format!("edited-{index}"), window, cx)
                    });
                    view.documents[index].dirty = true;
                    view.documents[index].revision += 1;
                }
                view.schedule_save(1, cx);
                view.start_save(2, cx);
                // Removing an earlier tab shifts both save targets' vector indices.
                view.close_document(0, cx);
                view.close_current_file(cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        draw(cx, handle);
        assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "original");
        assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "edited-1");
        assert_eq!(std::fs::read_to_string(&paths[2]).unwrap(), "edited-2");
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(view.documents.len(), 1);
            assert_eq!(view.documents[0].path.as_ref(), Some(&paths[1]));
            assert_eq!(view.active, Some(0));
        });
        // External conflicts keep the file open, including a Ctrl+W close.
        std::fs::write(&paths[1], "external").unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.documents[0]
                    .editor
                    .update(cx, |state, cx| state.set_value("my edit", window, cx));
                view.documents[0].dirty = true;
                view.documents[0].revision += 1;
            })
        })
        .unwrap();
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" });
        draw(cx, handle);
        cx.update(|cx| {
            assert_eq!(view.read(cx).documents.len(), 1);
            assert!(view.read(cx).error);
        });
        assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "external");
        // After resolving the conflict, the final shortcut closes the tab,
        // leaving the application window and an empty document list alive.
        std::fs::write(&paths[1], "edited-1").unwrap();
        cx.simulate_keystrokes(handle, if cfg!(target_os = "macos") { "cmd-w" } else { "ctrl-w" });
        draw(cx, handle);
        assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), "my edit");
        cx.update(|cx| {
            assert!(view.read(cx).documents.is_empty());
            assert!(view.read(cx).active.is_none());
        });
        std::fs::remove_dir_all(directory).unwrap();
    }
}
