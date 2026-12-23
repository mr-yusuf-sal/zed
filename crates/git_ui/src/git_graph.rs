pub use crate::commit_context_menu::{CopyCommitSha, CopyCommitTag, OpenCommitView};
use crate::{
    CommitMessageConfirm, CommitMessageModal, InteractiveRebaseModal,
    commit_context_menu::{
        CUSTOM_GIT_COMMANDS_DOCS_SLUG, CommitContextMenuData, CommitContextMenuSource,
        CommitMenuEntries, commit_context_menu, git_context_menu_tasks, git_task_context,
    },
    commit_tooltip::CommitAvatar,
    commit_view::{CommitView, CommitViewOptions, FileHistoryView},
    create_branch_at_commit,
    git_panel::GitPanel,
    git_status_icon,
    git_timestamp::format_git_timestamp,
    project_diff::ProjectDiff,
    rename_branch_modal,
    working_tree_changes::WorkingTreeChanges,
};
use anyhow::{Context as _, anyhow};
use askpass::AskPassDelegate;
use collections::{BTreeMap, BTreeSet, HashMap, HashSet, IndexSet};
use db::kvp::KeyValueStore;
use editor::Editor;
use file_icons::FileIcons;
use futures::{FutureExt as _, StreamExt as _, future::Shared};
use git::{
    BuildCommitPermalinkParams, GitHostingProviderRegistry, GitRemote, Oid, ParsedGitRemote,
    parse_git_remote_url,
    repository::{
        CommitData, CommitOptions, InitialGraphCommitData, LogOrder, LogSource, RepoPath,
        ResetMode, SearchCommitArgs, UpstreamTracking, Worktree as GitWorktree,
    },
    stash::StashEntry,
    status::{FileStatus, StatusCode, TrackedStatus},
};
use gpui::{
    Action, Anchor, AnyElement, App, Bounds, ClickEvent, ClipboardItem, CursorStyle,
    DefiniteLength, DismissEvent, DispatchPhase, Div, DragMoveEvent, ElementId, Empty, Entity,
    EventEmitter, FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent, MouseUpEvent,
    PathBuilder, Pixels, Point, PromptLevel, ScrollEvent, ScrollHandle, ScrollStrategy,
    SharedString, Stateful, Subscription, Task, TextStyleRefinement, UniformListScrollHandle,
    WeakEntity, Window, actions, anchored, canvas, deferred, point, prelude::*, px, uniform_list,
};
use language::line_diff;
use markdown::{Markdown, MarkdownElement};
use menu::{Cancel, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use picker::{Picker, PickerDelegate};
use project::project_settings::ProjectSettings;
use project::{
    Fs, ProjectPath, TaskSourceKind, Worktree,
    git_store::{
        CommitDataState, CommitDiff, CommitFile, GitGraphEvent, GitStore, GitStoreEvent,
        GraphDataResponse, Repository, RepositoryEvent, RepositoryId, StatusEntry,
    },
};
use settings::{GitDateStyle, RegisterSetting, Settings};
use smallvec::{SmallVec, smallvec};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use task::{HideStrategy, ResolvedTask, RevealStrategy, TaskContext, TaskTemplate};
use zed_actions::{
    buffer_search,
    search::{SelectNextMatch, SelectPreviousMatch, ToggleCaseSensitive},
};

use git_ui_core::{askpass_modal::AskPassModal, notifications::show_error_toast};
use theme::AccentColors;
use time::{OffsetDateTime, UtcOffset, format_description::BorrowedFormatItem};
use ui::{
    Chip, ColumnWidthConfig, CommonAnimationExt as _, ContextMenu, ContextMenuEntry, DiffStat,
    Disclosure, Divider, DocumentationSide, HeaderResizeInfo, HighlightedLabel, IndentGuideColors,
    ListItem, ListItemSpacing, PopoverMenu, RedistributableColumnsState, ScrollableHandle, Table,
    TableInteractionState, TableRenderContext, TableResizeBehavior, Tooltip, WithScrollbar,
    bind_redistributable_columns, prelude::*, redistribute_hidden_fractions,
    redistribute_hidden_widths, render_redistributable_columns_resize_handles, render_table_header,
    right_click_menu, table_row::TableRow,
};
use util::{ResultExt, debug_panic, paths::PathStyle};
use workspace::{
    ItemNavHistory, ModalView, Workspace,
    item::{Item, ItemEvent, TabTooltipContent},
    notifications::DetachAndPromptErr,
};

const SQUASH_COMMIT_FAILED: &str = "The branch was reset, but committing the squashed changes failed. The changes are staged, and `git reset --soft ORIG_HEAD` puts the branch back.";
const LOCAL_TAG_DELETE_DETAIL: &str =
    "The tag is deleted in this repository only. A copy pushed to a remote stays there.";
const REMOTE_DELETE_DETAIL: &str =
    "This deletes it on the remote for everyone who fetches from it.";
const FORCE_DELETE_BRANCH_DETAIL: &str = "Commits only reachable from this branch will no longer be on any branch. They can still be found through the reflog for a while.";
const ABORT_OPERATION_DETAIL: &str = "The repository goes back to where it was before it started, and conflict resolutions made so far are lost.";
const HARD_RESET_WARNING: &str =
    "Uncommitted changes will be lost, and commits after this one will no longer be on the branch.";
const GIT_SCRIPT_ALIAS: &str = "zed-graph-script";
/// The key every git command that moves HEAD or rewrites history runs
/// under, see `git_action_key`: only one of them runs at a time.
const HISTORY_GIT_ACTION: &str = "history";
/// Git commands that move HEAD, rewrite history or change the working tree.
const HISTORY_GIT_COMMANDS: &[&str] = &[
    "merge",
    "rebase",
    "cherry-pick",
    "revert",
    "reset",
    "commit",
    "bisect",
    "switch",
    "checkout",
    "stash",
    GIT_SCRIPT_ALIAS,
];
const HISTORY_ACTION_RUNNING: &str = "Another git command that changes history is running";
const GIT_ACTION_RUNNING: &str = "Running…";
/// Prefix of the environment variables that carry a graph script's
/// arguments. Like the todo list's variable, it can't start with `ZED_`.
const GIT_SCRIPT_ARG_PREFIX: &str = "GIT_GRAPH_ARG_";
/// Writes the todo list the graph built into the file `git rebase -i` asks
/// the sequence editor to edit, instead of opening an editor. The variable
/// can't start with `ZED_`: task resolution expands `$ZED_…` in env values
/// and refuses to run a task naming one it doesn't know.
const REBASE_SEQUENCE_EDITOR: &str = "f() { printf '%s\\n' \"$GRAPH_REBASE_TODO\" > \"$1\"; }; f";
const RESTORE_FILE_SCRIPT: &str = r#"if git cat-file -e "$2:$1" 2>/dev/null; then
  git restore --source="$2" --worktree -- "$1"
else
  rm -f -- "$1"
fi"#;
const UNDO_FILE_CHANGES_SCRIPT: &str = r#"git show --format= --binary --no-renames --diff-merges=first-parent "$2" -- "$1" | git apply -R --binary"#;
const REMOVE_FILE_FROM_HEAD_SCRIPT: &str = r#"if git rev-parse -q --verify HEAD^ >/dev/null; then
  git reset -q HEAD^ -- "$1"
else
  git rm -q --cached --ignore-unmatch -- "$1"
fi && git commit -q --amend --no-edit --allow-empty"#;
const REWRITE_DETAIL: &str = "The commits after it are rewritten with new SHAs. Uncommitted changes are stashed during the rebase and restored after it. Avoid this on commits others have already pulled.";
const COMMIT_CIRCLE_RADIUS: Pixels = px(4.5);
const COMMIT_CIRCLE_STROKE_WIDTH: Pixels = px(1.5);
const COMMIT_CIRCLE_HALO_WIDTH: Pixels = px(2.0);
const LANE_WIDTH: Pixels = px(18.0);
const LEFT_PADDING: Pixels = px(12.0);
const LINE_WIDTH: Pixels = px(2.0);
const RESIZE_HANDLE_WIDTH: f32 = 8.0;
const COPIED_STATE_DURATION: Duration = Duration::from_secs(2);
const COMMIT_TAG_LIST_WIDTH_IN_REMS: Rems = rems(10.);
const TREE_INDENT: f32 = 20.0;
const TABLE_COLUMN_COUNT: usize = 4;
const REFS_COLUMN_INDEX: usize = 0;
const GRAPH_COLUMN_INDEX: usize = 1;
const GRAPH_LAYOUT_TABLE_OFFSET: usize = 2;
const COLUMN_WIDTHS_KEY: &str = "git_graph_column_widths";
const COLUMN_WIDTHS_PATH_HISTORY_KEY: &str = "git_graph_path_history_column_widths";
const HIDDEN_COLUMNS_KEY: &str = "git_graph_hidden_columns";
const HIDDEN_COLUMNS_PATH_HISTORY_KEY: &str = "git_graph_path_history_hidden_columns";
const DETAIL_PANEL_POSITION_KEY: &str = "git_graph_detail_panel_position";
/// How far the pointer can move from where the middle button was pressed
/// before autoscroll starts moving the graph.
const AUTOSCROLL_DEAD_ZONE: Pixels = px(8.);
const AUTOSCROLL_FRAME: Duration = Duration::from_millis(16);
/// Pixels scrolled per frame for every pixel the pointer is beyond the dead zone.
const AUTOSCROLL_SPEED: f32 = 0.12;
const AUTOSCROLL_MAX_STEP: Pixels = px(160.);

/// Middle-click autoscroll: the graph scrolls towards the pointer, faster the
/// farther it is from `anchor`, until any button is pressed or Escape. Holding
/// the middle button and dragging ends it on release instead.
struct MiddleClickAutoscroll {
    anchor: Point<Pixels>,
    /// The pointer has left the dead zone since the press, so releasing the
    /// middle button ends the autoscroll.
    moved: bool,
    _task: Task<()>,
}
const DETAIL_PANEL_RATIOS_KEY: &str = "git_graph_detail_panel_ratios";
const LAST_SELECTION_KEY: &str = "git_graph_last_selection";
/// One entry per repository ever shown, so the store is bounded; repositories of projects not
/// opened in a long time fall off the end.
const LAST_SELECTION_LIMIT: usize = 64;
const ROW_VERTICAL_PADDING: Pixels = px(4.0);

struct CopiedState {
    copied_at: Option<Instant>,
}

impl CopiedState {
    fn new(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { copied_at: None }
    }

    fn is_copied(&self) -> bool {
        self.copied_at
            .map(|t| t.elapsed() < COPIED_STATE_DURATION)
            .unwrap_or(false)
    }

    fn mark_copied(&mut self) {
        self.copied_at = Some(Instant::now());
    }
}

struct DraggedSplitHandle;

struct CommitTagPicker {
    picker: Entity<Picker<CommitTagPickerDelegate>>,
}

impl CommitTagPicker {
    fn new(tag_names: Vec<SharedString>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let delegate = CommitTagPickerDelegate {
            picker: cx.entity().downgrade(),
            tag_names,
            selected_index: 0,
        };
        let picker = cx.new(|cx| {
            Picker::nonsearchable_uniform_list(delegate, window, cx)
                .initial_width(COMMIT_TAG_LIST_WIDTH_IN_REMS)
        });
        Self { picker }
    }
}

impl EventEmitter<DismissEvent> for CommitTagPicker {}
impl ModalView for CommitTagPicker {}

impl Focusable for CommitTagPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for CommitTagPicker {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().child(self.picker.clone())
    }
}

struct CommitTagPickerDelegate {
    picker: WeakEntity<CommitTagPicker>,
    tag_names: Vec<SharedString>,
    selected_index: usize,
}

impl PickerDelegate for CommitTagPickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "commit-tag"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Copy Tag".into()
    }

    fn match_count(&self) -> usize {
        self.tag_names.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
    }

    fn update_matches(
        &mut self,
        _query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if let Some(tag_name) = self.tag_names.get(self.selected_index) {
            cx.write_to_clipboard(ClipboardItem::new_string(tag_name.to_string()));
        }
        self.dismissed(window, cx);
    }

    fn dismissed(&mut self, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.picker
            .update(cx, |_this, cx| cx.emit(DismissEvent))
            .ok();
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(Label::new(self.tag_names.get(ix)?.clone())),
        )
    }
}

#[derive(Clone)]
struct ChangedFileEntry {
    status: FileStatus,
    file_name: SharedString,
    dir_path: SharedString,
    repo_path: RepoPath,
}

impl ChangedFileEntry {
    fn from_commit_file(file: &CommitFile) -> Self {
        let file_name: SharedString = file
            .path
            .file_name()
            .map(|n| n.to_string())
            .unwrap_or_default()
            .into();
        let dir_path: SharedString = file
            .path
            .parent()
            .map(|p| p.as_unix_str().to_string())
            .unwrap_or_default()
            .into();

        let status_code = match (&file.old_text, &file.new_text) {
            (None, Some(_)) => StatusCode::Added,
            (Some(_), None) => StatusCode::Deleted,
            _ => StatusCode::Modified,
        };

        let status = FileStatus::Tracked(TrackedStatus {
            index_status: status_code,
            worktree_status: StatusCode::Unmodified,
        });

        Self {
            status,
            file_name,
            dir_path,
            repo_path: file.path.clone(),
        }
    }

    fn open_in_commit_view(
        &self,
        commit_sha: &SharedString,
        git_graph: &WeakEntity<GitGraph>,
        repository: &WeakEntity<Repository>,
        workspace: &WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // The graph already loaded this file's contents to list the commit's
        // changes; reading the whole commit from git again is what made
        // opening a file slow.
        let loaded_file = git_graph.upgrade().and_then(|git_graph| {
            let changes = git_graph.read(cx).selected_commit_changes.as_ref()?;
            if commit_sha.parse::<Oid>().ok()? != changes.sha {
                return None;
            }
            let file = changes
                .diff
                .files
                .iter()
                .find(|file| file.path == self.repo_path)?;
            Some(CommitFile {
                path: file.path.clone(),
                old_text: file.old_text.clone(),
                new_text: file.new_text.clone(),
                is_binary: file.is_binary,
            })
        });
        let Some(repository) = repository.upgrade() else {
            return;
        };
        let repo_path = self.repo_path.clone();
        let commit_sha = commit_sha.clone();
        let workspace = workspace.clone();
        // Opening the view deactivates the tab showing the graph, which updates
        // it, and the click is handled while the graph may still be updating.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    FileHistoryView::open_at_commit(
                        repo_path,
                        repository,
                        commit_sha,
                        loaded_file,
                        workspace,
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }

    fn render(
        &self,
        ix: usize,
        depth: usize,
        directory_label: Option<SharedString>,
        commit_sha: SharedString,
        git_graph: WeakEntity<GitGraph>,
        repository: WeakEntity<Repository>,
        workspace: WeakEntity<Workspace>,
        _cx: &App,
    ) -> AnyElement {
        let file_name = self.file_name.clone();
        let dir_path = self.dir_path.clone();
        let menu_entry = self.clone();
        let menu_git_graph = git_graph.clone();
        let menu_sha = commit_sha.parse::<Oid>().ok();

        let list_item = ListItem::new(("changed-file", ix))
            .spacing(ListItemSpacing::Sparse)
            .indent_level(depth)
            .indent_step_size(px(TREE_INDENT))
            .start_slot(git_status_icon(self.status))
            .child(
                Label::new(file_name.clone())
                    .size(LabelSize::Small)
                    .truncate(),
            )
            .when_some(directory_label, |this, directory_label| {
                this.child(
                    Label::new(directory_label)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .truncate_start(),
                )
            })
            .tooltip({
                let meta = if dir_path.is_empty() {
                    file_name
                } else {
                    format!("{}/{}", dir_path, file_name).into()
                };
                move |_, cx| Tooltip::with_meta("View Changes", None, meta.clone(), cx)
            })
            .on_click({
                let entry = self.clone();
                move |_, window, cx| {
                    entry.open_in_commit_view(
                        &commit_sha,
                        &git_graph,
                        &repository,
                        &workspace,
                        window,
                        cx,
                    );
                }
            });

        right_click_menu(("changed-file-menu", ix))
            .trigger(move |_, _, _| list_item)
            .maybe_menu(move |window, cx| {
                let sha = menu_sha?;
                let git_graph = menu_git_graph.upgrade()?;
                Some(git_graph.update(cx, |git_graph, cx| {
                    git_graph.changed_file_context_menu(menu_entry.clone(), sha, window, cx)
                }))
            })
            .into_any_element()
    }
}

enum ChangedFileTreeEntry {
    Directory(ChangedFileDirectoryEntry),
    File(ChangedFileTreeStatusEntry),
}

struct ChangedFileTreeStatusEntry {
    entry: ChangedFileEntry,
    depth: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ChangedFilesViewMode {
    Flat,
    #[default]
    Tree,
}

impl ChangedFilesViewMode {
    fn toggled(self) -> Self {
        match self {
            Self::Flat => Self::Tree,
            Self::Tree => Self::Flat,
        }
    }

    fn is_tree(self) -> bool {
        matches!(self, Self::Tree)
    }
}

struct ChangedFileDirectoryEntry {
    path: RepoPath,
    name: SharedString,
    depth: usize,
    expanded: bool,
}

impl ChangedFileDirectoryEntry {
    fn render(&self, ix: usize, git_graph: WeakEntity<GitGraph>, cx: &App) -> AnyElement {
        let path = self.path.clone();
        let expanded = self.expanded;
        let folder_icon = FileIcons::get_folder_icon(expanded, path.as_std_path(), cx)
            .map(|icon| {
                Icon::from_path(icon)
                    .size(IconSize::Small)
                    .color(Color::Muted)
            })
            .unwrap_or_else(|| {
                let icon = if expanded {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                };
                Icon::new(icon).size(IconSize::Small).color(Color::Muted)
            });

        ListItem::new(("changed-file-dir", ix))
            .spacing(ListItemSpacing::Sparse)
            .indent_level(self.depth)
            .indent_step_size(px(TREE_INDENT))
            .start_slot(folder_icon)
            .child(
                Label::new(self.name.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate(),
            )
            .tooltip({
                let name = self.name.clone();
                move |_, cx| Tooltip::with_meta("Toggle Folder", None, name.clone(), cx)
            })
            .on_click(move |_, _, cx| {
                git_graph
                    .update(cx, |git_graph, cx| {
                        git_graph
                            .changed_files_expanded_dirs
                            .insert(path.clone(), !expanded);
                        cx.notify();
                    })
                    .ok();
            })
            .into_any_element()
    }
}

#[derive(Default)]
struct ChangedFileTreeNode {
    name: SharedString,
    path: Option<RepoPath>,
    children: BTreeMap<SharedString, ChangedFileTreeNode>,
    files: Vec<ChangedFileEntry>,
}

fn build_changed_file_tree_entries(
    mut files: Vec<ChangedFileEntry>,
    expanded_dirs: &HashMap<RepoPath, bool>,
) -> Vec<ChangedFileTreeEntry> {
    files.sort_by(|a, b| a.repo_path.cmp(&b.repo_path));

    let mut root = ChangedFileTreeNode::default();
    for file in files {
        let components: Vec<&str> = file.repo_path.components().collect();
        if components.is_empty() {
            root.files.push(file);
            continue;
        }

        let mut current = &mut root;
        let mut current_path = String::new();

        for (ix, component) in components.iter().enumerate() {
            if ix == components.len() - 1 {
                current.files.push(file.clone());
            } else {
                if !current_path.is_empty() {
                    current_path.push('/');
                }
                current_path.push_str(component);

                let Ok(dir_path) = RepoPath::new(&current_path) else {
                    continue;
                };
                let component = SharedString::from(component.to_string());

                current = current
                    .children
                    .entry(component.clone())
                    .or_insert_with(|| ChangedFileTreeNode {
                        name: component,
                        path: Some(dir_path),
                        ..Default::default()
                    });
            }
        }
    }

    flatten_changed_file_tree(&root, 0, expanded_dirs)
}

fn flatten_changed_file_tree(
    node: &ChangedFileTreeNode,
    depth: usize,
    expanded_dirs: &HashMap<RepoPath, bool>,
) -> Vec<ChangedFileTreeEntry> {
    let mut entries = Vec::new();

    for child in node.children.values() {
        let (terminal, name) = compact_changed_file_directory_chain(child);
        let Some(path) = terminal.path.clone().or_else(|| child.path.clone()) else {
            continue;
        };
        let expanded = *expanded_dirs.get(&path).unwrap_or(&true);
        let child_entries = flatten_changed_file_tree(terminal, depth + 1, expanded_dirs);

        entries.push(ChangedFileTreeEntry::Directory(ChangedFileDirectoryEntry {
            path,
            name,
            depth,
            expanded,
        }));

        if expanded {
            entries.extend(child_entries);
        }
    }

    entries.extend(
        node.files
            .iter()
            .cloned()
            .map(|entry| ChangedFileTreeEntry::File(ChangedFileTreeStatusEntry { entry, depth })),
    );
    entries
}

fn compact_changed_file_directory_chain(
    mut node: &ChangedFileTreeNode,
) -> (&ChangedFileTreeNode, SharedString) {
    let mut parts = vec![node.name.clone()];
    while node.files.is_empty() && node.children.len() == 1 {
        let Some(child) = node.children.values().next() else {
            continue;
        };
        if child.path.is_none() {
            break;
        }
        parts.push(child.name.clone());
        node = child;
    }
    (node, SharedString::from(parts.join("/")))
}

enum QueryState {
    Pending(SharedString),
    Confirmed((SharedString, Task<()>)),
    Empty,
}

impl QueryState {
    fn next_state(&mut self) {
        match self {
            Self::Confirmed((query, _)) => *self = Self::Pending(std::mem::take(query)),
            _ => {}
        };
    }
}

struct SearchState {
    case_sensitive: bool,
    editor: Entity<Editor>,
    state: QueryState,
    matches: IndexSet<Oid>,
    selected_index: Option<usize>,
}

/// Which edge of the graph the commit detail panel is docked to. `Right` splits the tab
/// horizontally (panel beside the commits), `Bottom` splits it vertically (panel underneath),
/// which suits wide-but-short windows and long commit messages.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum DetailPanelPosition {
    #[default]
    Right,
    Bottom,
}

impl DetailPanelPosition {
    fn toggled(self) -> Self {
        match self {
            Self::Right => Self::Bottom,
            Self::Bottom => Self::Right,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Bottom => "bottom",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        match value {
            "right" => Some(Self::Right),
            "bottom" => Some(Self::Bottom),
            _ => None,
        }
    }
}

/// Ratios are expressed along whichever axis the split currently runs, so the same state drives
/// both a side-by-side and a stacked layout. `main` is the graph side, `detail` the panel side.
struct SplitState {
    main_ratio: f32,
    visible_main_ratio: f32,
}

impl SplitState {
    fn new() -> Self {
        Self {
            main_ratio: 1.0,
            visible_main_ratio: 1.0,
        }
    }

    fn detail_ratio(&self) -> f32 {
        1.0 - self.visible_main_ratio
    }

    /// The ratio actually being rendered. `commit_ratio` only copies this into `main_ratio` once
    /// a drag settles, so this is the value to trust when saving.
    fn visible_ratio(&self) -> f32 {
        self.visible_main_ratio
    }

    /// Jumps straight to a ratio, for restoring a split saved in an earlier session or when
    /// switching the panel to an axis that already has a remembered size.
    fn set_ratio(&mut self, ratio: f32) {
        self.main_ratio = ratio;
        self.visible_main_ratio = ratio;
    }

    fn on_drag_move(
        &mut self,
        drag_event: &DragMoveEvent<DraggedSplitHandle>,
        position: DetailPanelPosition,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let drag_position = drag_event.event.position;
        let bounds = drag_event.bounds;

        let min_ratio = 0.1;
        let max_ratio = 0.9;

        let new_ratio = match position {
            DetailPanelPosition::Right => {
                let width = bounds.right() - bounds.left();
                (drag_position.x - bounds.left()) / width
            }
            DetailPanelPosition::Bottom => {
                let height = bounds.bottom() - bounds.top();
                (drag_position.y - bounds.top()) / height
            }
        };
        self.visible_main_ratio = new_ratio.clamp(min_ratio, max_ratio);
    }

    fn commit_ratio(&mut self) {
        self.main_ratio = self.visible_main_ratio;
    }

    fn on_double_click(&mut self) {
        self.main_ratio = 1.0;
        self.visible_main_ratio = 1.0;
    }
}

actions!(
    git_graph,
    [
        /// Opens the Git Graph Tab.
        Open,
        /// Focuses the search field.
        FocusSearch,
        /// Focuses the next git graph tab stop.
        FocusNextTabStop,
        /// Focuses the previous git graph tab stop.
        FocusPreviousTabStop,
        /// Selects a commit half a page above the current selection.
        ScrollUp,
        /// Selects a commit half a page below the current selection.
        ScrollDown,
        /// Toggles the selected commit's changed files between flat and tree views.
        ToggleChangedFilesView,
        /// Moves the commit detail panel between the right side and the bottom.
        ToggleDetailPanelPosition,
        /// Extends the commit selection one row up.
        ExtendSelectionUp,
        /// Extends the commit selection one row down.
        ExtendSelectionDown,
    ]
);

/// Opens the Git Graph Tab at a specific commit.
#[derive(Clone, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
#[action(namespace = git_graph)]
pub struct OpenAtCommit {
    pub sha: String,
}

/// Adds to `env` what makes `git zed-graph-script` run `script` in git's
/// `sh` with `args` as its positional parameters. The arguments travel as
/// environment variables, so no shell parses them on the way.
fn git_script_env(
    script: &str,
    args: Vec<String>,
    mut env: HashMap<String, String>,
) -> HashMap<String, String> {
    let mut positional_args = String::new();
    for (index, arg) in args.into_iter().enumerate() {
        let name = format!("{GIT_SCRIPT_ARG_PREFIX}{}", index + 1);
        positional_args.push_str(&format!(" \"${name}\""));
        env.insert(name, arg);
    }
    env.insert("GIT_CONFIG_COUNT".to_string(), "1".to_string());
    env.insert(
        "GIT_CONFIG_KEY_0".to_string(),
        format!("alias.{GIT_SCRIPT_ALIAS}"),
    );
    env.insert(
        "GIT_CONFIG_VALUE_0".to_string(),
        format!("!f() {{\nset --{positional_args}\n{script}\n}}; f"),
    );
    env
}

fn timestamp_format() -> &'static [BorrowedFormatItem<'static>] {
    static FORMAT: OnceLock<Vec<BorrowedFormatItem<'static>>> = OnceLock::new();
    FORMAT.get_or_init(|| {
        time::format_description::parse("[day] [month repr:short] [year] [hour]:[minute]")
            .unwrap_or_default()
    })
}

#[derive(Clone, Debug, RegisterSetting)]
pub(crate) struct GitGraphSettings {
    pub date_style: GitDateStyle,
}

impl Settings for GitGraphSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self {
            date_style: content.git_graph.as_ref().unwrap().date_style.unwrap(),
        }
    }
}

/// Every visible row formats its date on every render, and asking the OS for
/// the time zone each time adds up. Re-read once a minute to follow DST and
/// time zone changes.
fn local_utc_offset() -> UtcOffset {
    const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
    thread_local! {
        static CACHED: Cell<Option<(Instant, UtcOffset)>> = const { Cell::new(None) };
    }
    CACHED.with(|cached| {
        if let Some((read_at, offset)) = cached.get()
            && read_at.elapsed() < REFRESH_INTERVAL
        {
            return offset;
        }
        let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
        cached.set(Some((Instant::now(), offset)));
        offset
    })
}

/// The details of `shas`, in order, loading the ones that aren't loaded yet
/// in one go rather than one after another. `None` for a commit that failed
/// to load.
async fn load_commit_data(
    repository: &Entity<Repository>,
    shas: Vec<Oid>,
    cx: &mut gpui::AsyncApp,
) -> Vec<Option<Arc<CommitData>>> {
    let pending: Vec<_> = repository.update(cx, |repository, cx| {
        shas.into_iter()
            .map(|sha| match repository.fetch_commit_data(sha, true, cx) {
                CommitDataState::Loaded(data) => Ok(data.clone()),
                CommitDataState::Loading(receiver) => Err(receiver.clone()),
            })
            .collect()
    });
    futures::future::join_all(pending.into_iter().map(|state| async move {
        match state {
            Ok(data) => Some(data),
            Err(Some(receiver)) => receiver.await.ok(),
            Err(None) => None,
        }
    }))
    .await
}

fn format_timestamp(timestamp: i64, date_style: GitDateStyle, cx: &App) -> String {
    let Ok(datetime) = OffsetDateTime::from_unix_timestamp(timestamp) else {
        return "Unknown".to_string();
    };

    if date_style == GitDateStyle::Relative {
        return format_git_timestamp(datetime, time_format::TimestampFormat::Relative, cx);
    }
    let local_offset = local_utc_offset();
    let local_datetime = datetime.to_offset(local_offset);

    ProjectSettings::get_global(cx)
        .git
        .date_format
        .format(local_datetime)
        .unwrap_or_else(|| {
            local_datetime
                .format(timestamp_format())
                .unwrap_or_default()
        })
}

fn accent_colors_count(accents: &AccentColors) -> usize {
    accents.0.len()
}

#[derive(Copy, Clone, Debug)]
struct BranchColor(u8);

#[derive(Debug)]
enum LaneState {
    Empty,
    Active {
        child: Oid,
        parent: Oid,
        color: Option<BranchColor>,
        starting_row: usize,
        starting_col: usize,
        destination_column: Option<usize>,
        segments: SmallVec<[CommitLineSegment; 1]>,
    },
}

impl LaneState {
    fn to_commit_lines(
        &mut self,
        ending_row: usize,
        lane_column: usize,
        parent_column: usize,
        parent_color: BranchColor,
    ) -> Option<CommitLine> {
        let state = std::mem::replace(self, LaneState::Empty);

        match state {
            LaneState::Active {
                #[cfg_attr(not(test), allow(unused_variables))]
                parent,
                #[cfg_attr(not(test), allow(unused_variables))]
                child,
                color,
                starting_row,
                starting_col,
                destination_column,
                mut segments,
            } => {
                let final_destination = destination_column.unwrap_or(parent_column);
                let final_color = color.unwrap_or(parent_color);

                Some(CommitLine {
                    #[cfg(test)]
                    child,
                    #[cfg(test)]
                    parent,
                    child_column: starting_col,
                    full_interval: starting_row..ending_row,
                    color_idx: final_color.0 as usize,
                    segments: {
                        match segments.last_mut() {
                            Some(CommitLineSegment::Straight { to_row })
                                if *to_row == usize::MAX =>
                            {
                                if final_destination != lane_column {
                                    *to_row = ending_row - 1;

                                    let curved_line = CommitLineSegment::Curve {
                                        to_column: final_destination,
                                        on_row: ending_row,
                                        curve_kind: CurveKind::Checkout,
                                    };

                                    if *to_row == starting_row {
                                        let last_index = segments.len() - 1;
                                        segments[last_index] = curved_line;
                                    } else {
                                        segments.push(curved_line);
                                    }
                                } else {
                                    *to_row = ending_row;
                                }
                            }
                            Some(CommitLineSegment::Curve {
                                on_row,
                                to_column,
                                curve_kind,
                            }) if *on_row == usize::MAX => {
                                if *to_column == usize::MAX {
                                    *to_column = final_destination;
                                }
                                if matches!(curve_kind, CurveKind::Merge) {
                                    *on_row = starting_row + 1;
                                    if *on_row < ending_row {
                                        if *to_column != final_destination {
                                            segments.push(CommitLineSegment::Straight {
                                                to_row: ending_row - 1,
                                            });
                                            segments.push(CommitLineSegment::Curve {
                                                to_column: final_destination,
                                                on_row: ending_row,
                                                curve_kind: CurveKind::Checkout,
                                            });
                                        } else {
                                            segments.push(CommitLineSegment::Straight {
                                                to_row: ending_row,
                                            });
                                        }
                                    } else if *to_column != final_destination {
                                        segments.push(CommitLineSegment::Curve {
                                            to_column: final_destination,
                                            on_row: ending_row,
                                            curve_kind: CurveKind::Checkout,
                                        });
                                    }
                                } else {
                                    *on_row = ending_row;
                                    if *to_column != final_destination {
                                        segments.push(CommitLineSegment::Straight {
                                            to_row: ending_row,
                                        });
                                        segments.push(CommitLineSegment::Curve {
                                            to_column: final_destination,
                                            on_row: ending_row,
                                            curve_kind: CurveKind::Checkout,
                                        });
                                    }
                                }
                            }
                            Some(CommitLineSegment::Curve {
                                on_row, to_column, ..
                            }) => {
                                if *on_row < ending_row {
                                    if *to_column != final_destination {
                                        segments.push(CommitLineSegment::Straight {
                                            to_row: ending_row - 1,
                                        });
                                        segments.push(CommitLineSegment::Curve {
                                            to_column: final_destination,
                                            on_row: ending_row,
                                            curve_kind: CurveKind::Checkout,
                                        });
                                    } else {
                                        segments.push(CommitLineSegment::Straight {
                                            to_row: ending_row,
                                        });
                                    }
                                } else if *to_column != final_destination {
                                    segments.push(CommitLineSegment::Curve {
                                        to_column: final_destination,
                                        on_row: ending_row,
                                        curve_kind: CurveKind::Checkout,
                                    });
                                }
                            }
                            _ => {}
                        }

                        segments
                    },
                })
            }
            LaneState::Empty => None,
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            LaneState::Empty => true,
            LaneState::Active { .. } => false,
        }
    }
}

struct CommitEntry {
    data: Arc<InitialGraphCommitData>,
    lane: usize,
    color_idx: usize,
}

type ActiveLaneIdx = usize;

enum AllCommitCount {
    NotLoaded,
    Loading(usize),
    FullyLoaded(usize),
}

#[derive(Debug)]
enum CurveKind {
    Merge,
    Checkout,
}

#[derive(Debug)]
enum CommitLineSegment {
    Straight {
        to_row: usize,
    },
    Curve {
        to_column: usize,
        on_row: usize,
        curve_kind: CurveKind,
    },
}

#[derive(Debug)]
struct CommitLine {
    #[cfg(test)]
    child: Oid,
    #[cfg(test)]
    parent: Oid,
    child_column: usize,
    full_interval: Range<usize>,
    color_idx: usize,
    segments: SmallVec<[CommitLineSegment; 1]>,
}

impl CommitLine {
    fn get_first_visible_segment_idx(&self, first_visible_row: usize) -> Option<(usize, usize)> {
        if first_visible_row > self.full_interval.end {
            return None;
        } else if first_visible_row <= self.full_interval.start {
            return Some((0, self.child_column));
        }

        let mut current_column = self.child_column;

        for (idx, segment) in self.segments.iter().enumerate() {
            match segment {
                CommitLineSegment::Straight { to_row } => {
                    if *to_row >= first_visible_row {
                        return Some((idx, current_column));
                    }
                }
                CommitLineSegment::Curve {
                    to_column, on_row, ..
                } => {
                    if *on_row >= first_visible_row {
                        return Some((idx, current_column));
                    }
                    current_column = *to_column;
                }
            }
        }

        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CommitLineKey {
    child: Oid,
    parent: Oid,
}

struct GraphData {
    lane_states: SmallVec<[LaneState; 8]>,
    lane_colors: HashMap<ActiveLaneIdx, BranchColor>,
    parent_to_lanes: HashMap<Oid, SmallVec<[usize; 1]>>,
    next_color: BranchColor,
    accent_colors_count: usize,
    commits: Vec<Rc<CommitEntry>>,
    max_commit_count: AllCommitCount,
    max_lanes: usize,
    /// Appended as each line's parent row is reached, so ordered by
    /// `full_interval.end`.
    lines: Vec<Rc<CommitLine>>,
    /// The most rows any line in `lines` spans.
    longest_line_rows: usize,
    /// The lines last painted, with the rows they were picked for and how many
    /// lines there were then. Lines are only ever appended until `clear`.
    visible_lines: RefCell<Option<(Range<usize>, usize, Rc<[Rc<CommitLine>]>)>>,
    active_commit_lines: HashMap<CommitLineKey, usize>,
    active_commit_lines_by_parent: HashMap<Oid, SmallVec<[usize; 1]>>,
    /// The rows for working trees' uncommitted changes that the graph starts
    /// with: the one the graph is open on first, then the other worktrees'.
    uncommitted_rows: Vec<UncommittedRow>,
    /// How many of those rows were added. They shift every commit below its
    /// index in the repository's graph data, see `repository_offset`.
    uncommitted_row_count: usize,
}

/// A row above the commits for a working tree's uncommitted changes.
#[derive(Clone, Debug, PartialEq)]
struct UncommittedRow {
    /// The linked worktree it is for, or `None` for the working tree the graph
    /// is open on.
    worktree: Option<PathBuf>,
    /// The commit the row is drawn as a child of: the working tree's HEAD,
    /// unless that is a detached HEAD the graph doesn't have, whose line would
    /// run to the bottom of the graph without ever reaching it.
    parent: Option<Oid>,
}

impl GraphData {
    fn new(accent_colors_count: usize) -> Self {
        GraphData {
            lane_states: SmallVec::default(),
            lane_colors: HashMap::default(),
            parent_to_lanes: HashMap::default(),
            next_color: BranchColor(0),
            accent_colors_count,
            commits: Vec::default(),
            max_commit_count: AllCommitCount::NotLoaded,
            max_lanes: 0,
            lines: Vec::default(),
            longest_line_rows: 0,
            visible_lines: RefCell::new(None),
            active_commit_lines: HashMap::default(),
            active_commit_lines_by_parent: HashMap::default(),
            uncommitted_rows: Vec::new(),
            uncommitted_row_count: 0,
        }
    }

    fn clear(&mut self) {
        self.lane_states.clear();
        self.lane_colors.clear();
        self.parent_to_lanes.clear();
        self.commits.clear();
        self.lines.clear();
        self.longest_line_rows = 0;
        self.visible_lines.replace(None);
        self.active_commit_lines.clear();
        self.active_commit_lines_by_parent.clear();
        self.next_color = BranchColor(0);
        self.max_commit_count = AllCommitCount::NotLoaded;
        self.max_lanes = 0;
        self.uncommitted_row_count = 0;
    }

    /// The lines that cross `rows`, without scanning every line in the graph:
    /// the canvas is repainted on every hover and scroll.
    fn lines_crossing(&self, rows: &Range<usize>) -> Rc<[Rc<CommitLine>]> {
        let mut visible_lines = self.visible_lines.borrow_mut();
        if let Some((cached_rows, line_count, lines)) = visible_lines.as_ref()
            && cached_rows == rows
            && *line_count == self.lines.len()
        {
            return lines.clone();
        }
        // A line crossing `rows` ends at or after their start, and no later
        // than the longest line could reach from their end.
        let first = self
            .lines
            .partition_point(|line| line.full_interval.end < rows.start);
        let last_end = rows.end.saturating_add(self.longest_line_rows);
        let end = self
            .lines
            .partition_point(|line| line.full_interval.end <= last_end)
            .max(first);
        let lines: Rc<[Rc<CommitLine>]> = self.lines[first..end]
            .iter()
            .filter(|line| line.full_interval.start <= rows.end)
            .cloned()
            .collect();
        *visible_lines = Some((rows.clone(), self.lines.len(), lines.clone()));
        lines
    }

    fn first_empty_lane_idx(&mut self) -> ActiveLaneIdx {
        self.lane_states
            .iter()
            .position(LaneState::is_empty)
            .unwrap_or_else(|| {
                self.lane_states.push(LaneState::Empty);
                self.lane_states.len() - 1
            })
    }

    fn get_lane_color(&mut self, lane_idx: ActiveLaneIdx) -> BranchColor {
        let accent_colors_count = self.accent_colors_count;
        *self.lane_colors.entry(lane_idx).or_insert_with(|| {
            let color_idx = self.next_color;
            self.next_color = BranchColor((self.next_color.0 + 1) % accent_colors_count as u8);
            color_idx
        })
    }

    fn add_commits(&mut self, commits: &[Arc<InitialGraphCommitData>]) {
        if self.commits.is_empty() && !commits.is_empty() && !self.uncommitted_rows.is_empty() {
            let rows = self
                .uncommitted_rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| {
                    // No commit has an id of zeros but for its last byte, so
                    // those stand for the uncommitted rows.
                    let mut sha = [0; 20];
                    sha[19] = u8::try_from(index).ok()?;
                    Some(Arc::new(InitialGraphCommitData {
                        sha: Oid::from_bytes(&sha).ok()?,
                        parents: row.parent.into_iter().collect(),
                        ref_names: Vec::new(),
                    }))
                })
                .collect::<Vec<_>>();
            self.uncommitted_row_count = rows.len();
            self.add_commit_rows(&rows);
        }
        self.add_commit_rows(commits);
    }

    /// How many rows come before the repository's first commit, to turn the
    /// repository's commit indices into rows and back.
    fn repository_offset(&self) -> usize {
        self.uncommitted_row_count
    }

    fn add_commit_rows(&mut self, commits: &[Arc<InitialGraphCommitData>]) {
        self.commits.reserve(commits.len());
        self.lines.reserve(commits.len() / 2);

        for commit in commits.iter() {
            let commit_row = self.commits.len();

            let commit_lane = self
                .parent_to_lanes
                .get(&commit.sha)
                .and_then(|lanes| lanes.iter().min().copied());

            let commit_lane = commit_lane.unwrap_or_else(|| self.first_empty_lane_idx());

            let commit_color = self.get_lane_color(commit_lane);

            if let Some(lanes) = self.parent_to_lanes.remove(&commit.sha) {
                for lane_column in lanes {
                    let state = &mut self.lane_states[lane_column];

                    if let LaneState::Active {
                        starting_row,
                        segments,
                        ..
                    } = state
                    {
                        if let Some(CommitLineSegment::Curve {
                            to_column,
                            curve_kind: CurveKind::Merge,
                            ..
                        }) = segments.first_mut()
                        {
                            let curve_row = *starting_row + 1;
                            let would_overlap =
                                if lane_column != commit_lane && curve_row < commit_row {
                                    self.commits[curve_row..commit_row]
                                        .iter()
                                        .any(|c| c.lane == commit_lane)
                                } else {
                                    false
                                };

                            if would_overlap {
                                *to_column = lane_column;
                            }
                        }
                    }

                    if let Some(commit_line) =
                        state.to_commit_lines(commit_row, lane_column, commit_lane, commit_color)
                    {
                        debug_assert!(self.lines.last().is_none_or(|last| {
                            last.full_interval.end <= commit_line.full_interval.end
                        }));
                        self.longest_line_rows = self.longest_line_rows.max(
                            commit_line
                                .full_interval
                                .end
                                .saturating_sub(commit_line.full_interval.start),
                        );
                        self.lines.push(Rc::new(commit_line));
                    }
                }
            }

            commit
                .parents
                .iter()
                .enumerate()
                .for_each(|(parent_idx, parent)| {
                    if parent_idx == 0 {
                        self.lane_states[commit_lane] = LaneState::Active {
                            parent: *parent,
                            child: commit.sha,
                            color: Some(commit_color),
                            starting_col: commit_lane,
                            starting_row: commit_row,
                            destination_column: None,
                            segments: smallvec![CommitLineSegment::Straight { to_row: usize::MAX }],
                        };

                        self.parent_to_lanes
                            .entry(*parent)
                            .or_default()
                            .push(commit_lane);
                    } else {
                        let new_lane = self.first_empty_lane_idx();

                        self.lane_states[new_lane] = LaneState::Active {
                            parent: *parent,
                            child: commit.sha,
                            color: None,
                            starting_col: commit_lane,
                            starting_row: commit_row,
                            destination_column: None,
                            segments: smallvec![CommitLineSegment::Curve {
                                to_column: usize::MAX,
                                on_row: usize::MAX,
                                curve_kind: CurveKind::Merge,
                            },],
                        };

                        self.parent_to_lanes
                            .entry(*parent)
                            .or_default()
                            .push(new_lane);
                    }
                });

            self.max_lanes = self.max_lanes.max(self.lane_states.len());

            self.commits.push(Rc::new(CommitEntry {
                data: commit.clone(),
                lane: commit_lane,
                color_idx: commit_color.0 as usize,
            }));
        }

        self.max_commit_count = AllCommitCount::Loading(self.commits.len());
    }
}

pub fn init(cx: &mut App) {
    workspace::register_serializable_item::<GitGraph>(cx);

    cx.observe_new(|workspace: &mut workspace::Workspace, _, _| {
        workspace.register_action_renderer(|div, workspace, window, cx| {
            div.when_some(
                resolve_file_history_target(workspace, window, cx),
                |div, (repo_id, log_source)| {
                    let git_store = workspace.project().read(cx).git_store().clone();
                    let workspace = workspace.weak_handle();

                    div.on_action(move |_: &git::FileHistory, window, cx| {
                        let git_store = git_store.clone();
                        workspace
                            .update(cx, |workspace, cx| {
                                open_or_reuse_graph(
                                    workspace,
                                    repo_id,
                                    git_store,
                                    log_source.clone(),
                                    None,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    })
                },
            )
        });
    })
    .detach();
}

/// What `Open` and `OpenAtCommit` show. The zed crate handles those actions: it shows the
/// project's graph in the permanent Git tab, and falls back to `open_or_reuse_graph` without one.
pub fn active_repository_target(
    workspace: &Workspace,
    cx: &App,
) -> Option<(RepositoryId, Entity<GitStore>)> {
    let project = workspace.project().read(cx);
    let repository = project.active_repository(cx)?;
    Some((repository.read(cx).id, project.git_store().clone()))
}

/// The repository and branch the project's graph was last left showing, most recently shown
/// first. Kept per repository path rather than per workspace because the Git tab's graph is not
/// a serialized item, and so that each project finds its own repository among the entries.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct LastGraphSelection {
    repositories: Vec<RememberedRepository>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RememberedRepository {
    path: PathBuf,
    branch: Option<String>,
}

fn read_last_graph_selection(cx: &App) -> LastGraphSelection {
    KeyValueStore::global(cx)
        .read_kvp(LAST_SELECTION_KEY)
        .log_err()
        .flatten()
        .and_then(|json| serde_json::from_str::<LastGraphSelection>(&json).log_err())
        .unwrap_or_default()
}

/// What the project's graph showed when it was last left, if one of the project's repositories
/// was shown before. A remembered branch that no longer exists falls back to all branches.
pub fn remembered_project_graph_target(
    git_store: &Entity<GitStore>,
    cx: &App,
) -> Option<(RepositoryId, LogSource)> {
    let selection = read_last_graph_selection(cx);
    let repositories = git_store.read(cx).repositories();
    selection.repositories.iter().find_map(|remembered| {
        let (repo_id, repository) = repositories.iter().find(|(_, repository)| {
            repository.read(cx).work_directory_abs_path.as_ref() == remembered.path.as_path()
        })?;
        let repository = repository.read(cx);
        let log_source = match &remembered.branch {
            // The branch list may not be loaded yet this early after startup, so only a loaded
            // list that lacks the branch rules it out.
            Some(branch)
                if repository.branch_list.is_empty()
                    || repository.branch_list.iter().any(|candidate| {
                        !candidate.is_remote() && candidate.name() == branch.as_str()
                    }) =>
            {
                LogSource::Branch(SharedString::from(branch.clone()))
            }
            _ => LogSource::All,
        };
        Some((*repo_id, log_source))
    })
}

/// Points the project's graph, which is reused rather than opened again, at `repo_id`, and
/// selects `sha` once it is loaded.
pub fn retarget_project_graph(
    git_graph: &Entity<GitGraph>,
    repo_id: RepositoryId,
    sha: Option<String>,
    cx: &mut App,
) {
    git_graph.update(cx, |graph, cx| {
        let switches_repository = graph.repo_id != repo_id;
        graph.set_repo_id(repo_id, cx);
        // A branch filter names a branch of the previous repository, and the commit to select
        // may be outside the branch the graph is narrowed to.
        if switches_repository || sha.is_some() {
            graph.set_log_source(LogSource::All, cx);
        }
        graph.remember_selection(cx);
    });
    select_commit_when_loaded(git_graph.clone(), sha, cx);
}

fn select_commit_when_loaded(git_graph: Entity<GitGraph>, sha: Option<String>, cx: &mut App) {
    if let Some(sha) = sha {
        cx.defer(move |cx| {
            git_graph.update(cx, |graph, cx| {
                graph.select_commit_by_sha(sha.as_str(), cx);
            });
        });
    }
}

/// Resolves a `git::FileHistory` target from a known project path (used by
/// callers like `project_panel` that own a focused selection but cannot be
/// referenced from this module due to dependency direction).
pub fn resolve_file_history_target_from_project_path(
    workspace: &Workspace,
    project_path: &ProjectPath,
    cx: &App,
) -> Option<(RepositoryId, LogSource)> {
    let git_store = workspace.project().read(cx).git_store();
    let (repo, repo_path) = git_store
        .read(cx)
        .repository_and_path_for_project_path(project_path, cx)?;
    let log_source = if repo_path.is_empty() {
        LogSource::All
    } else {
        LogSource::Path(repo_path)
    };
    Some((repo.read(cx).id, log_source))
}

fn resolve_file_history_target(
    workspace: &Workspace,
    window: &Window,
    cx: &App,
) -> Option<(RepositoryId, LogSource)> {
    if let Some(panel) = workspace.panel::<crate::git_panel::GitPanel>(cx)
        && panel.read(cx).focus_handle(cx).contains_focused(window, cx)
        && let Some((repository, repo_path)) = panel.read(cx).selected_file_history_target()
    {
        return Some((repository.read(cx).id, LogSource::Path(repo_path)));
    }

    let editor = workspace.active_item_as::<Editor>(cx)?;

    let file = editor
        .read(cx)
        .file_at(editor.read(cx).selections.newest_anchor().head(), cx)?;
    let project_path = ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    };

    let git_store = workspace.project().read(cx).git_store();
    let (repo, repo_path) = git_store
        .read(cx)
        .repository_and_path_for_project_path(&project_path, cx)?;
    Some((repo.read(cx).id, LogSource::Path(repo_path)))
}

pub fn open_or_reuse_graph(
    workspace: &mut Workspace,
    repo_id: RepositoryId,
    git_store: Entity<GitStore>,
    log_source: LogSource,
    sha: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = if matches!(log_source, LogSource::Path(_)) {
        workspace.items_of_type::<GitGraph>(cx).find(|graph| {
            let graph = graph.read(cx);
            graph.repo_id == repo_id && graph.log_source == log_source
        })
    } else {
        // The project's graph is a single tab: narrowing it to a branch or switching its
        // repository must not make the next open create another one.
        let mut graphs = workspace
            .items_of_type::<GitGraph>(cx)
            .filter(|graph| !matches!(graph.read(cx).log_source, LogSource::Path(_)))
            .collect::<Vec<_>>();
        let same_repository = graphs
            .iter()
            .position(|graph| graph.read(cx).repo_id == repo_id);
        match same_repository {
            Some(index) => Some(graphs.swap_remove(index)),
            None => graphs.into_iter().next(),
        }
    };

    if let Some(existing) = existing {
        workspace.activate_item(&existing, true, true, window, cx);
        if matches!(log_source, LogSource::Path(_)) {
            select_commit_when_loaded(existing, sha, cx);
        } else {
            retarget_project_graph(&existing, repo_id, sha, cx);
        }
    } else {
        let workspace_handle = workspace.weak_handle();
        let git_graph = cx.new(|cx| {
            GitGraph::new(
                repo_id,
                git_store,
                workspace_handle,
                Some(log_source),
                window,
                cx,
            )
        });
        workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        select_commit_when_loaded(git_graph, sha, cx);
    }
}

/// Runs `operation` on the workspace's git panel for `repository`, for the
/// views that show a repository other than the panel's active one.
pub(crate) fn with_git_panel(
    workspace: &WeakEntity<Workspace>,
    repository: Option<Entity<Repository>>,
    window: &mut Window,
    cx: &mut App,
    operation: fn(&mut GitPanel, Entity<Repository>, &mut Window, &mut Context<GitPanel>),
) {
    let Some(repository) = repository else {
        return;
    };
    let Some(panel) = workspace
        .upgrade()
        .and_then(|workspace| workspace.read(cx).panel::<GitPanel>(cx))
    else {
        return;
    };
    panel.update(cx, |panel, cx| operation(panel, repository, window, cx));
}

/// A menu entry that is disabled while `blocker` is set, with the blocker
/// shown beside it, so the reason isn't left to guesswork.
/// The git subcommand in `args`, past any `-c name=value` and other options
/// given to git itself.
fn git_subcommand(args: &[String]) -> Option<&str> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "-c" {
            args.next();
        } else if !arg.starts_with('-') {
            return Some(arg);
        }
    }
    None
}

/// What a git command run by the graph is guarded under, so clicking it again
/// while it runs does nothing: one key for every command that moves HEAD or
/// rewrites history, since two of them at once would fight over the same
/// branch, and the command line itself for one that writes a single ref or a
/// remote.
fn git_action_key(args: &[String]) -> String {
    match git_subcommand(args) {
        Some(command) if HISTORY_GIT_COMMANDS.contains(&command) => HISTORY_GIT_ACTION.to_string(),
        _ => format!("git {}", args.join(" ")),
    }
}

fn blockable_entry(
    label: impl Into<SharedString>,
    blocker: Option<&'static str>,
    handler: impl Fn(&mut Window, &mut App) + 'static,
) -> ContextMenuEntry {
    ContextMenuEntry::new(label)
        .disabled(blocker.is_some())
        .handler(handler)
        .when_some(blocker, |entry, blocker| {
            entry.documentation_aside(DocumentationSide::Left, move |_| {
                Label::new(blocker).into_any_element()
            })
        })
}

fn lane_center_x(bounds: Bounds<Pixels>, lane: f32) -> Pixels {
    bounds.origin.x + LEFT_PADDING + lane * LANE_WIDTH + LANE_WIDTH / 2.0
}

fn to_row_center(
    to_row: usize,
    row_height: Pixels,
    scroll_offset: Pixels,
    bounds: Bounds<Pixels>,
) -> Pixels {
    bounds.origin.y + to_row as f32 * row_height + row_height / 2.0 - scroll_offset
}

fn fill_circle(
    center_x: Pixels,
    center_y: Pixels,
    radius: Pixels,
    color: Hsla,
    window: &mut Window,
) {
    let mut builder = PathBuilder::fill();

    // Start at the rightmost point of the circle
    builder.move_to(point(center_x + radius, center_y));

    // Draw the circle using two arc_to calls (top half, then bottom half)
    builder.arc_to(
        point(radius, radius),
        px(0.),
        false,
        true,
        point(center_x - radius, center_y),
    );
    builder.arc_to(
        point(radius, radius),
        px(0.),
        false,
        true,
        point(center_x + radius, center_y),
    );
    builder.close();

    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Paints a horizontal dashed line between two x positions at a given y, used
/// to connect a branch/tag ref label in the gutter to its commit node.
fn paint_dashed_connector(
    from_x: Pixels,
    to_x: Pixels,
    y: Pixels,
    color: Hsla,
    window: &mut Window,
) {
    const DASH: f32 = 4.0;
    const GAP: f32 = 3.0;
    const THICKNESS: f32 = 1.0;

    let (start, end) = if from_x <= to_x {
        (from_x, to_x)
    } else {
        (to_x, from_x)
    };

    let mut x = start;
    while x < end {
        let segment_end = (x + px(DASH)).min(end);
        let dash_bounds = Bounds::new(
            point(x, y - px(THICKNESS / 2.0)),
            gpui::Size {
                width: segment_end - x,
                height: px(THICKNESS),
            },
        );
        window.paint_quad(gpui::fill(dash_bounds, color));
        x = segment_end + px(GAP);
    }
}

/// Draws a commit node: a background-colored "halo" ring that masks any
/// connector lines passing through the lane, an outer ring in the branch
/// color, and a lighter center so the node reads as a clear, distinct point.
fn draw_commit_circle(
    center_x: Pixels,
    center_y: Pixels,
    color: Hsla,
    background: Hsla,
    window: &mut Window,
) {
    // Halo: clears space around the node so crossing lines don't touch it.
    fill_circle(
        center_x,
        center_y,
        COMMIT_CIRCLE_RADIUS + COMMIT_CIRCLE_HALO_WIDTH,
        background,
        window,
    );

    // Outer ring in the branch color.
    fill_circle(center_x, center_y, COMMIT_CIRCLE_RADIUS, color, window);

    // Inner fill makes the node read as a ring rather than a solid dot.
    fill_circle(
        center_x,
        center_y,
        (COMMIT_CIRCLE_RADIUS - COMMIT_CIRCLE_STROKE_WIDTH).max(px(0.)),
        background,
        window,
    );
}

/// The selected commit's diff with what the detail panel shows of it worked out
/// once, since the panel is rebuilt on every render of the graph.
struct SelectedCommitChanges {
    sha: Oid,
    diff: CommitDiff,
    lines_added: usize,
    lines_removed: usize,
    files_by_status: Rc<Vec<ChangedFileEntry>>,
    /// The tree view's rows and the folder states they were laid out with.
    tree_entries: RefCell<Option<(HashMap<RepoPath, bool>, Rc<Vec<ChangedFileTreeEntry>>)>>,
}

impl SelectedCommitChanges {
    /// Runs off the foreground: the line counts diff every file in the commit.
    fn compute(diff: CommitDiff) -> (CommitDiff, (usize, usize), Vec<ChangedFileEntry>) {
        let stats = compute_diff_stats(&diff);
        let mut files = diff.files.iter().collect::<Vec<_>>();
        files.sort_by_key(|file| file.status());
        let files_by_status = files
            .into_iter()
            .map(ChangedFileEntry::from_commit_file)
            .collect();
        (diff, stats, files_by_status)
    }

    fn new(
        sha: Oid,
        (diff, (lines_added, lines_removed), files_by_status): (
            CommitDiff,
            (usize, usize),
            Vec<ChangedFileEntry>,
        ),
    ) -> Self {
        Self {
            sha,
            diff,
            lines_added,
            lines_removed,
            files_by_status: Rc::new(files_by_status),
            tree_entries: RefCell::new(None),
        }
    }

    fn tree_entries(
        &self,
        expanded_dirs: &HashMap<RepoPath, bool>,
    ) -> Rc<Vec<ChangedFileTreeEntry>> {
        let mut cached = self.tree_entries.borrow_mut();
        if let Some((cached_expanded_dirs, entries)) = cached.as_ref()
            && cached_expanded_dirs == expanded_dirs
        {
            return entries.clone();
        }
        let entries = Rc::new(build_changed_file_tree_entries(
            self.files_by_status.as_ref().clone(),
            expanded_dirs,
        ));
        *cached = Some((expanded_dirs.clone(), entries.clone()));
        entries
    }
}

fn compute_diff_stats(diff: &CommitDiff) -> (usize, usize) {
    diff.files.iter().fold((0, 0), |(added, removed), file| {
        let old_text = file.old_text.as_deref().unwrap_or("");
        let new_text = file.new_text.as_deref().unwrap_or("");
        let hunks = line_diff(old_text, new_text);
        hunks
            .iter()
            .fold((added, removed), |(a, r), (old_range, new_range)| {
                (
                    a + (new_range.end - new_range.start) as usize,
                    r + (old_range.end - old_range.start) as usize,
                )
            })
    })
}

struct GitGraphContextMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    target_entry_index: Option<usize>,
    _subscription: Subscription,
}

#[derive(Clone)]
struct RefMenuEntry {
    ref_name: Option<SharedString>,
    git_tasks: Vec<(TaskSourceKind, ResolvedTask)>,
}

impl RefMenuEntry {
    fn add_entries(
        self,
        mut menu: ContextMenu,
        git_graph: &Entity<GitGraph>,
        window: &mut Window,
    ) -> ContextMenu {
        if let Some(ref_name) = self.ref_name {
            menu = menu.entry("Copy Ref Name", None, move |_window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(ref_name.to_string()));
            });
        }

        menu = menu.separator().header("Custom Commands");

        if self.git_tasks.is_empty() {
            return menu.item(
                ContextMenuEntry::new("Learn More")
                    .icon(IconName::ArrowUpRight)
                    .icon_color(Color::Muted)
                    .icon_position(IconPosition::End)
                    .handler(|_window, cx| {
                        cx.open_url(&release_channel::docs_url(
                            CUSTOM_GIT_COMMANDS_DOCS_SLUG,
                            cx,
                        ));
                    }),
            );
        }

        for (task_source_kind, resolved_task) in self.git_tasks {
            let label = resolved_task.display_label().to_string();
            menu = menu.entry(
                label,
                None,
                window.handler_for(git_graph, move |this, window, cx| {
                    this.schedule_git_task(
                        task_source_kind.clone(),
                        resolved_task.clone(),
                        window,
                        cx,
                    );
                }),
            );
        }

        menu
    }
}

/// A merge, rebase, cherry-pick or revert that stopped and waits for the user,
/// or a bisect waiting for the checked-out commit to be marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OperationInProgress {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Bisect,
}

impl OperationInProgress {
    async fn detect(fs: &dyn Fs, git_dir: &Path) -> Option<Self> {
        // A rebase that stops on a conflict can leave other state files around
        // too, so it is checked first.
        if fs.is_dir(&git_dir.join("rebase-merge")).await
            || fs.is_dir(&git_dir.join("rebase-apply")).await
        {
            return Some(Self::Rebase);
        }
        for (file_name, operation) in [
            ("MERGE_HEAD", Self::Merge),
            ("CHERRY_PICK_HEAD", Self::CherryPick),
            ("REVERT_HEAD", Self::Revert),
        ] {
            if fs.is_file(&git_dir.join(file_name)).await {
                return Some(operation);
            }
        }
        // Checked last: a cherry-pick made while bisecting is what needs
        // finishing first.
        if fs.is_file(&git_dir.join("BISECT_LOG")).await {
            return Some(Self::Bisect);
        }
        None
    }

    fn label(self) -> &'static str {
        match self {
            Self::Merge => "Merge",
            Self::Rebase => "Rebase",
            Self::CherryPick => "Cherry-pick",
            Self::Revert => "Revert",
            Self::Bisect => "Bisect",
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Bisect => "bisect",
        }
    }

    fn can_skip(self) -> bool {
        self != Self::Merge
    }
}

/// A worktree of the graph's repository, other than the one the graph is
/// open in.
#[derive(Clone)]
struct GraphWorktree {
    name: SharedString,
    branch_name: Option<SharedString>,
    path: PathBuf,
}

/// "incapon-z1 (focus-z1)", or "back-wt (detached at 1a2b3c4)" for a worktree
/// with no branch checked out. The main checkout goes by its folder's name,
/// not `directory_name`'s "main worktree".
fn worktree_label(
    worktree: &GitWorktree,
    name_anchor_path: Option<&Path>,
    path_style: PathStyle,
) -> SharedString {
    let name = if worktree.is_main {
        path_style
            .file_name(&worktree.path)
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| worktree.path.display().to_string())
    } else {
        worktree.directory_name(name_anchor_path, path_style)
    };
    match worktree.branch_name() {
        Some(branch_name) => format!("{name} ({branch_name})").into(),
        None => format!("{name} (detached at {})", worktree.display_name()).into(),
    }
}

/// The chip of another worktree's uncommitted row: its name, with its branch
/// after it when it has one ("incapon-z1 \u{b7} focus-z1"). A detached worktree
/// goes by its name alone.
fn worktree_chip_label(
    worktree: &GitWorktree,
    name_anchor_path: Option<&Path>,
    path_style: PathStyle,
) -> SharedString {
    let name = if worktree.is_main {
        path_style
            .file_name(&worktree.path)
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| worktree.path.display().to_string())
    } else {
        worktree.directory_name(name_anchor_path, path_style)
    };
    match worktree.branch_name() {
        Some(branch_name) => format!("{name} \u{b7} {branch_name}").into(),
        None => name.into(),
    }
}

/// What the chips show ahead of the repository while a git command that
/// deletes, moves or checks out a ref runs: the reload that shows its real
/// effect only comes after the command and a scan. Taken back when the
/// command fails, and dropped with the first reload after it succeeds.
#[derive(Default)]
struct RefOverlay {
    id: usize,
    /// The command succeeded, so the next reload shows the same thing.
    done: bool,
    /// Decorations, as in `ref_names`, not shown.
    hidden: Vec<SharedString>,
    /// Decorations shown on a commit that the graph doesn't have them on yet.
    added: Vec<(Oid, SharedString)>,
    hidden_worktrees: Vec<PathBuf>,
}

impl RefOverlay {
    fn is_empty(&self) -> bool {
        self.hidden.is_empty() && self.added.is_empty() && self.hidden_worktrees.is_empty()
    }
}

/// A local branch that a context menu offers to delete.
#[derive(Clone)]
struct BranchDeletion {
    name: String,
    is_current: bool,
    /// A linked worktree that has the branch checked out. Git refuses to delete
    /// the branch until that worktree is removed.
    worktree: Option<GraphWorktree>,
}

/// A branch chip being dragged onto another commit.
#[derive(Clone)]
struct DraggedRef {
    name: SharedString,
}

impl Render for DraggedRef {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Chip::new(self.name.clone())
            .label_size(LabelSize::Small)
            .icon(IconName::GitBranch)
    }
}

#[derive(Clone, Copy)]
enum StashAction {
    Apply,
    Pop,
    Drop,
}

enum RefKind {
    Tag(String),
    LocalBranch {
        name: String,
        upstream: Option<String>,
    },
    RemoteBranch {
        remote: String,
        name: String,
    },
}
/// A cheap copy of the selection for render closures that outlive `&self`.
#[derive(Clone)]
struct SelectedRows {
    cursor: Option<usize>,
    rows: Rc<BTreeSet<usize>>,
    uncommitted_row_selected: Option<usize>,
}

impl SelectedRows {
    fn contains(&self, idx: usize) -> bool {
        if let Some(row) = self.uncommitted_row_selected {
            return idx == row;
        }
        if self.rows.is_empty() {
            self.cursor == Some(idx)
        } else {
            self.rows.contains(&idx)
        }
    }
}

struct DetailPanelCommitMessage {
    sha: Oid,
    message: Entity<Markdown>,
    scroll_handle: ScrollHandle,
}

/// One chip in the ref labels: a decoration from git's `%D`, with the remotes
/// whose branch of the same name is on the same commit folded into it. The
/// folded remotes are shown as an icon after the name, not as text.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RefBadge {
    /// The decoration as git printed it. The chip's menu, drag and head check
    /// act on it.
    decoration: SharedString,
    /// Remotes whose same-named branch points at this commit too.
    remotes: Vec<SharedString>,
    /// A remote branch with no local branch of its name on this commit.
    is_remote_only: bool,
}

impl RefBadge {
    fn label(&self) -> SharedString {
        SharedString::from(GitGraph::ref_display_name(&self.decoration).to_string())
    }

    /// "Also on origin, origin2", or `None` when no remote is folded in.
    fn remotes_tooltip(&self) -> Option<SharedString> {
        if self.remotes.is_empty() {
            return None;
        }
        Some(SharedString::from(format!(
            "Also on {}",
            self.remotes.join(", ")
        )))
    }

    fn merged_remote_refs(&self) -> impl Iterator<Item = String> + '_ {
        let name = GitGraph::ref_display_name(&self.decoration);
        self.remotes
            .iter()
            .map(move |remote| format!("{remote}/{name}"))
    }
}

pub struct GitGraph {
    focus_handle: FocusHandle,
    search_state: SearchState,
    graph_data: GraphData,
    git_store: Entity<GitStore>,
    workspace: WeakEntity<Workspace>,
    context_menu: Option<GitGraphContextMenu>,
    table_interaction_state: Entity<TableInteractionState>,
    column_widths: Entity<RedistributableColumnsState>,
    /// Per-column visibility mask owned by the view (not the resize state) so columns can be
    /// hidden regardless of whether the table is resizable. `true` means the column is hidden.
    column_visibility: TableRow<bool>,
    selected_entry_idx: Option<usize>,
    selected_commit_sha: Option<Oid>,
    /// The row a shift-extended range starts from: the row the cursor was on
    /// when the range was first extended, or the row last ctrl-clicked.
    selection_anchor_idx: Option<usize>,
    /// Every selected row once more than one is selected. Empty means only
    /// `selected_entry_idx` is selected, which keeps the single-commit code
    /// paths untouched; otherwise the cursor is always one of these rows.
    multi_selected_idxs: Rc<BTreeSet<usize>>,
    hovered_entry_idx: Option<usize>,
    graph_canvas_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    ref_labels_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    log_source: LogSource,
    log_order: LogOrder,
    selected_commit_changes: Option<SelectedCommitChanges>,
    git_remote_cache: RefCell<Option<(Option<String>, Option<GitRemote>)>>,
    _commit_diff_task: Option<Task<()>>,
    selected_commit_message: Option<DetailPanelCommitMessage>,
    _selected_commit_message_task: Option<Task<()>>,
    commit_details_split_state: Entity<SplitState>,
    repo_id: RepositoryId,
    /// Where the repository's working tree is. A repository the project scans again comes
    /// back under a new id, and this is how the graph finds it.
    repo_work_directory: Option<Arc<Path>>,
    changed_files_scroll_handle: UniformListScrollHandle,
    selected_commits_scroll_handle: UniformListScrollHandle,
    /// Whether an "Uncommitted Changes" row is selected instead of a commit.
    uncommitted_selected: bool,
    /// Which of the uncommitted rows is selected, by row.
    selected_uncommitted_row: usize,
    /// Set once the uncommitted row was selected on opening or the user picked
    /// something, so it is not selected again behind their back on a later edit.
    uncommitted_default_applied: bool,
    working_tree_changes: Entity<WorkingTreeChanges>,
    operation_in_progress: Option<OperationInProgress>,
    autoscroll: Option<MiddleClickAutoscroll>,
    _author_day_task: Option<Task<()>>,
    _operation_in_progress_task: Option<Task<()>>,
    changed_files_view_mode: ChangedFilesViewMode,
    commit_details_position: DetailPanelPosition,
    /// Split ratio per panel position, so the width chosen on the right and the height
    /// chosen at the bottom are remembered independently.
    commit_details_split_ratios: HashMap<String, f32>,
    commit_details_metadata_collapsed: bool,
    commit_details_message_collapsed: bool,
    changed_files_expanded_dirs: HashMap<RepoPath, bool>,
    pending_select_sha: Option<Oid>,
    /// Set while the repository reloads the graph after a ref change and the
    /// previous graph is still shown, see `reload_after_ref_change`.
    reload_pending: bool,
    nav_history: Option<ItemNavHistory>,
    /// The repository's remotes as `git remote` lists them, so a remote
    /// nothing was fetched from yet can still be pushed to.
    remote_names: Vec<String>,
    _remote_names_task: Option<Task<()>>,
    /// The git commands this graph runs now, by `git_action_key`, with what
    /// the running strip shows for each.
    running_git_actions: BTreeMap<String, SharedString>,
    ref_overlays: Vec<RefOverlay>,
    next_ref_overlay_id: usize,
    /// The repository's other worktrees by path, as last probed in the background.
    worktree_probes: HashMap<PathBuf, WorktreeProbe>,
    _worktree_probe_task: Option<Task<()>>,
    last_worktree_probe: Option<Instant>,
    /// Linked worktrees opened in the project, out of sight, so that the git store has a
    /// repository to stage and commit in for each. The project only keeps a weak handle to an
    /// invisible worktree, so they live as long as the graph holds them here.
    opened_worktrees: HashMap<PathBuf, Entity<Worktree>>,
    opening_worktrees: HashMap<PathBuf, Shared<Task<()>>>,
    /// A menu action on another worktree's uncommitted row, waiting for the
    /// worktree to be opened.
    _uncommitted_row_action_task: Option<Task<()>>,
    /// A linked worktree picked in the repository menu before the git store had a repository
    /// for it. The graph moves to that repository as soon as it appears.
    pending_worktree_selection: Option<PathBuf>,
}

/// What the graph last found out, in the background, about one of the repository's other
/// worktrees. Their working trees are outside the project, so nothing tells the graph when
/// they change: they are probed again when the graph opens or gets focus, when it switches
/// repository, and when the worktree list or the refs change.
#[derive(Clone, Debug, Default, PartialEq)]
struct WorktreeProbe {
    /// The folder is gone, which `git worktree list` calls prunable.
    missing: bool,
    /// Files with uncommitted changes, from `git status`. Not probed for a worktree the git
    /// store has a repository for, whose own status is live.
    changed_files: usize,
}

/// How many other worktrees get an uncommitted row and are probed with `git status`.
const MAX_WORKTREE_ROWS: usize = 8;

/// How long a probe of the other worktrees counts as fresh when the graph gets focus.
const WORKTREE_PROBE_INTERVAL: Duration = Duration::from_secs(5);

/// How many files have uncommitted changes in the worktree at `path`, by the
/// same `git status` the git store runs for its repositories.
async fn changed_file_count(
    fs: &dyn Fs,
    path: &Path,
    git_binary_path: Option<&Path>,
) -> anyhow::Result<usize> {
    let repository = fs.open_repo(&path.join(".git"), git_binary_path)?;
    let status = repository
        .status(&[RepoPath::from_rel_path(util::rel_path::RelPath::empty())])
        .await?;
    Ok(status
        .entries
        .iter()
        .filter(|(_, status)| status.has_changes())
        .count())
}

/// What an entry of the repository menu switches the graph to.
#[derive(Clone, Debug, PartialEq)]
enum RepositoryMenuTarget {
    Repository(RepositoryId),
    /// A linked worktree the project has no repository for yet.
    Worktree(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
struct RepositoryMenuEntry {
    target: RepositoryMenuTarget,
    label: SharedString,
    is_worktree: bool,
    is_selected: bool,
}

impl GitGraph {
    fn invalidate_state(&mut self, cx: &mut Context<Self>) {
        // Whatever finished commands showed ahead of the repository is in the
        // graph being loaded now.
        self.ref_overlays.retain(|overlay| !overlay.done);
        if self.pending_select_sha.is_none() {
            self.pending_select_sha = self.selected_commit_sha;
        }
        self.selected_entry_idx = None;
        self.hovered_entry_idx = None;
        self.reload_pending = false;
        self.graph_data.clear();
        self.selection_anchor_idx = None;
        self.multi_selected_idxs = Rc::default();
        self.search_state.matches.clear();
        self.search_state.selected_index = None;
        self.search_state.state.next_state();
        self.context_menu = None;
        cx.emit(ItemEvent::Edit);
        cx.notify();
    }

    fn clear_selection(&mut self) {
        self.pending_select_sha = None;
        self.selected_entry_idx = None;
        self.uncommitted_selected = false;
        self.uncommitted_default_applied = true;
        self.selection_anchor_idx = None;
        self.multi_selected_idxs = Rc::default();
        self.selected_commit_sha = None;
        self.selected_commit_changes = None;
        self._commit_diff_task = None;
        self.selected_commit_message = None;
        self._selected_commit_message_task = None;
        self.changed_files_expanded_dirs.clear();
    }

    fn pending_selection_not_found(&mut self) {
        self.pending_select_sha = None;
        if self.selected_entry_idx.is_none() {
            self.clear_selection();
        }
    }

    /// Computes the height of a single commit row in the git graph.
    ///
    /// The returned value is snapped to the nearest physical pixel. This is
    /// required so that the canvas's float math and the `uniform_list` layout
    /// (which snaps to device pixels) agree on row positions; otherwise rows
    /// drift apart as the user scrolls when `ui_font_size` is fractional.
    fn row_height(window: &Window, _cx: &App) -> Pixels {
        let rem_size = window.rem_size();
        let line_height = window.text_style().line_height_in_pixels(rem_size);
        let raw = line_height + ROW_VERTICAL_PADDING;
        let scale = window.scale_factor();

        (raw * scale).round() / scale
    }

    fn visible_row_count(&self, window: &Window, cx: &App) -> usize {
        let row_height = Self::row_height(window, cx);
        let viewport_height = self
            .table_interaction_state
            .read(cx)
            .scroll_handle
            .0
            .borrow()
            .last_item_size
            .map_or(window.viewport_size().height, |size| size.item.height);

        ((viewport_height / row_height).ceil() as usize).min(self.graph_data.commits.len())
    }

    fn graph_canvas_content_width(&self) -> Pixels {
        (LANE_WIDTH * self.graph_data.max_lanes.max(6) as f32) + LEFT_PADDING * 2.0
    }

    fn is_path_history(&self) -> bool {
        matches!(self.log_source, LogSource::Path(_))
    }

    fn is_column_visible(&self, col_idx: usize) -> bool {
        !self
            .column_visibility
            .get(col_idx)
            .copied()
            .unwrap_or(false)
    }

    fn is_refs_column_visible(&self) -> bool {
        !self.is_path_history() && self.is_column_visible(REFS_COLUMN_INDEX)
    }

    fn is_graph_column_visible(&self) -> bool {
        !self.is_path_history() && self.is_column_visible(GRAPH_COLUMN_INDEX)
    }

    fn table_column_offset(&self) -> usize {
        if self.is_path_history() {
            0
        } else {
            GRAPH_LAYOUT_TABLE_OFFSET
        }
    }

    /// Returns the column fractions in display order:
    /// `[refs, graph, description, date, author, commit]`.
    /// For path history there are no refs or graph columns, so their fractions are 0.
    fn preview_column_fractions(&self, window: &Window, cx: &App) -> [f32; 6] {
        let raw = self
            .column_widths
            .read(cx)
            .preview_fractions(window.rem_size());
        let fractions = redistribute_hidden_fractions(&raw, Some(&self.column_visibility));

        // Hidden columns occupy no space in the layout, so report them as zero here even though
        // the shared redistribution helper preserves their stored width for when they return.
        let value = |idx: usize| {
            if self.column_visibility.get(idx).copied().unwrap_or(false) {
                0.0
            } else {
                fractions[idx]
            }
        };

        let (refs_fraction, graph_fraction) = if self.is_path_history() {
            (0.0, 0.0)
        } else {
            (value(REFS_COLUMN_INDEX), value(GRAPH_COLUMN_INDEX))
        };
        let offset = self.table_column_offset();

        [
            refs_fraction,
            graph_fraction,
            value(offset),
            value(offset + 1),
            value(offset + 2),
            value(offset + 3),
        ]
    }

    fn table_column_width_config(&self, window: &Window, cx: &App) -> ColumnWidthConfig {
        let [_, _, description, date, author, commit] = self.preview_column_fractions(window, cx);
        let table_total = description + date + author + commit;

        let widths = if table_total > 0.0 {
            vec![
                DefiniteLength::Fraction(description / table_total),
                DefiniteLength::Fraction(date / table_total),
                DefiniteLength::Fraction(author / table_total),
                DefiniteLength::Fraction(commit / table_total),
            ]
        } else {
            vec![DefiniteLength::Fraction(0.25); 4]
        };

        ColumnWidthConfig::explicit(widths)
    }

    pub fn new(
        repo_id: RepositoryId,
        git_store: Entity<GitStore>,
        workspace: WeakEntity<Workspace>,
        log_source: Option<LogSource>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_focus(&focus_handle, window, |_, _, cx| cx.notify())
            .detach();
        // The other worktrees' files change without any event reaching this project, so coming
        // back to the graph is when they are looked at again.
        cx.on_focus_in(&focus_handle, window, |this, _, cx| {
            if this
                .last_worktree_probe
                .is_none_or(|probed| probed.elapsed() >= WORKTREE_PROBE_INTERVAL)
            {
                this.refresh_worktree_probes(cx);
            }
        })
        .detach();
        let working_tree_changes = cx.new(|cx| {
            WorkingTreeChanges::new(
                workspace.clone(),
                git_store.clone(),
                Some(repo_id),
                window,
                cx,
            )
        });

        let accent_colors = cx.theme().accents();
        let graph = GraphData::new(accent_colors_count(accent_colors));
        let log_source = log_source.unwrap_or_default();
        let log_order = LogOrder::default();

        cx.subscribe(&git_store, |this, _, event, cx| match event {
            GitStoreEvent::RepositoryUpdated(updated_repo_id, repo_event, _) => {
                if this.repo_id == *updated_repo_id {
                    if let Some(repository) = this.get_repository(cx) {
                        this.on_repository_event(repository, repo_event, cx);
                    }
                } else if matches!(
                    repo_event,
                    RepositoryEvent::StatusesChanged
                        | RepositoryEvent::HeadChanged
                        | RepositoryEvent::BranchListChanged
                ) && this.is_other_worktree_repository(*updated_repo_id, cx)
                {
                    // From its first status on, the repository counts the
                    // worktree's changes rather than the probe.
                    if matches!(repo_event, RepositoryEvent::StatusesChanged)
                        && let Some(path) = this
                            .git_store
                            .read(cx)
                            .repositories()
                            .get(updated_repo_id)
                            .map(|repository| repository.read(cx).work_directory_abs_path.clone())
                        && let Some(probe) = this.worktree_probes.get_mut(path.as_ref())
                    {
                        probe.changed_files = 0;
                    }
                    this.sync_uncommitted_row(cx);
                    cx.notify();
                }
            }
            GitStoreEvent::RepositoryAdded | GitStoreEvent::RepositoryRemoved(_) => {
                this.follow_rescanned_repository(cx);
                this.follow_pending_worktree_selection(cx);
                this.sync_uncommitted_row(cx);
                cx.notify();
            }
            _ => {}
        })
        .detach();
        let repo_work_directory = git_store
            .read(cx)
            .repositories()
            .get(&repo_id)
            .map(|repository| repository.read(cx).work_directory_abs_path.clone());

        let search_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search commits… (author:, since:, until:)", window, cx);
            editor
        });

        let table_interaction_state = cx.new(|cx| {
            let mut state = TableInteractionState::new(cx);
            state.focus_handle = state.focus_handle.tab_index(1).tab_stop(true);
            state
        });

        let column_widths = if matches!(log_source, LogSource::Path(_)) {
            cx.new(|_cx| {
                RedistributableColumnsState::new(
                    4,
                    vec![
                        DefiniteLength::Fraction(0.64),
                        DefiniteLength::Fraction(0.14),
                        DefiniteLength::Fraction(0.12),
                        DefiniteLength::Fraction(0.10),
                    ],
                    vec![TableResizeBehavior::Resizable; 4],
                )
            })
        } else {
            cx.new(|_cx| {
                RedistributableColumnsState::new(
                    GRAPH_LAYOUT_TABLE_OFFSET + TABLE_COLUMN_COUNT,
                    vec![
                        DefiniteLength::Fraction(0.18),
                        DefiniteLength::Fraction(0.14),
                        DefiniteLength::Fraction(0.35),
                        DefiniteLength::Fraction(0.13),
                        DefiniteLength::Fraction(0.11),
                        DefiniteLength::Fraction(0.09),
                    ],
                    vec![
                        TableResizeBehavior::Resizable;
                        GRAPH_LAYOUT_TABLE_OFFSET + TABLE_COLUMN_COUNT
                    ],
                )
            })
        };
        Self::restore_and_persist_column_widths(&column_widths, &log_source, cx);
        let column_visibility = Self::restore_column_visibility(&log_source, cx);
        let mut row_height = Self::row_height(window, cx);
        let mut was_date_style = GitGraphSettings::get_global(cx).date_style;
        let mut was_date_format = ProjectSettings::get_global(cx).git.date_format.clone();
        let mut was_auto_fetch = ProjectSettings::get_global(cx).git.auto_fetch.enabled;

        cx.observe_global_in::<settings::SettingsStore>(window, move |this, window, cx| {
            let date_style = GitGraphSettings::get_global(cx).date_style;
            let git_settings = &ProjectSettings::get_global(cx).git;
            let date_format = &git_settings.date_format;
            let auto_fetch = git_settings.auto_fetch.enabled;
            if date_style != was_date_style
                || *date_format != was_date_format
                || auto_fetch != was_auto_fetch
            {
                was_date_style = date_style;
                was_date_format = date_format.clone();
                was_auto_fetch = auto_fetch;
                cx.notify();
            }
            let new_row_height = Self::row_height(window, cx);
            if new_row_height != row_height {
                // The `uniform_list` powering the table caches the item size
                // from its last layout; invalidate it so it re-measures with
                // the new row height on the next frame.
                this.table_interaction_state.update(cx, |state, _cx| {
                    state.scroll_handle.0.borrow_mut().last_item_size = None;
                });
                row_height = new_row_height;
                cx.notify();
            }
        })
        .detach();

        let mut this = GitGraph {
            focus_handle,
            git_store,
            search_state: SearchState {
                case_sensitive: false,
                editor: search_editor,
                matches: IndexSet::default(),
                selected_index: None,
                state: QueryState::Empty,
            },
            workspace,
            graph_data: graph,
            _commit_diff_task: None,
            context_menu: None,
            table_interaction_state,
            column_widths,
            column_visibility,
            selected_entry_idx: None,
            selected_commit_sha: None,
            selection_anchor_idx: None,
            multi_selected_idxs: Rc::default(),
            hovered_entry_idx: None,
            graph_canvas_bounds: Rc::new(Cell::new(None)),
            ref_labels_bounds: Rc::new(Cell::new(None)),
            selected_commit_changes: None,
            git_remote_cache: RefCell::new(None),
            selected_commit_message: None,
            _selected_commit_message_task: None,
            log_source,
            log_order,
            commit_details_split_state: cx.new(|_cx| SplitState::new()),
            repo_id,
            repo_work_directory,
            changed_files_scroll_handle: UniformListScrollHandle::new(),
            selected_commits_scroll_handle: UniformListScrollHandle::new(),
            uncommitted_selected: false,
            selected_uncommitted_row: 0,
            uncommitted_default_applied: false,
            working_tree_changes,
            operation_in_progress: None,
            autoscroll: None,
            _author_day_task: None,
            _operation_in_progress_task: None,
            changed_files_view_mode: ChangedFilesViewMode::default(),
            commit_details_position: Self::restore_detail_panel_position(cx),
            commit_details_split_ratios: Self::restore_split_ratios(cx),
            commit_details_metadata_collapsed: false,
            commit_details_message_collapsed: false,
            changed_files_expanded_dirs: HashMap::default(),
            pending_select_sha: None,
            reload_pending: false,
            nav_history: None,
            remote_names: Vec::new(),
            _remote_names_task: None,
            running_git_actions: BTreeMap::default(),
            ref_overlays: Vec::new(),
            next_ref_overlay_id: 0,
            worktree_probes: HashMap::default(),
            _worktree_probe_task: None,
            last_worktree_probe: None,
            opened_worktrees: HashMap::default(),
            opening_worktrees: HashMap::default(),
            _uncommitted_row_action_task: None,
            pending_worktree_selection: None,
        };

        this.apply_saved_split_ratio(cx);
        this.refresh_worktree_probes(cx);
        this.graph_data.uncommitted_rows = this.wanted_uncommitted_rows(cx);
        this.fetch_initial_graph_data(cx);
        this.refresh_operation_in_progress(cx);
        this.select_uncommitted_by_default(cx);
        this.reload_remote_names(cx);
        this
    }

    fn reload_remote_names(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.get_repository(cx) else {
            self.remote_names.clear();
            return;
        };
        let remote_urls = repository.update(cx, |repository, _| repository.remote_urls());
        self._remote_names_task = Some(cx.spawn(async move |this, cx| {
            let Some(remote_urls) = remote_urls.await.log_err().and_then(|urls| urls.log_err())
            else {
                return;
            };
            let mut remote_names = remote_urls.into_keys().collect::<Vec<_>>();
            remote_names.sort();
            this.update(cx, |this, _| this.remote_names = remote_names)
                .log_err();
        }));
    }

    /// Like the column widths, the detail panel position is global and survives restarts, so the
    /// layout chosen once applies to every git graph opened afterwards. An unreadable or
    /// unrecognised value falls back to the default rather than failing to open the graph.
    fn restore_detail_panel_position(cx: &App) -> DetailPanelPosition {
        KeyValueStore::global(cx)
            .read_kvp(DETAIL_PANEL_POSITION_KEY)
            .log_err()
            .flatten()
            .and_then(|value| DetailPanelPosition::from_str(&value))
            .unwrap_or_default()
    }

    fn restore_split_ratios(cx: &App) -> HashMap<String, f32> {
        KeyValueStore::global(cx)
            .read_kvp(DETAIL_PANEL_RATIOS_KEY)
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str::<HashMap<String, f32>>(&json).log_err())
            .map(|mut ratios| {
                // A ratio outside the range the divider itself allows would wedge the panel
                // open or shut with no way to drag it back, so drop anything unusable.
                ratios.retain(|_, ratio| ratio.is_finite() && (0.1..=1.0).contains(ratio));
                ratios
            })
            .unwrap_or_default()
    }

    fn apply_saved_split_ratio(&mut self, cx: &mut Context<Self>) {
        let Some(ratio) = self
            .commit_details_split_ratios
            .get(self.commit_details_position.as_str())
            .copied()
        else {
            return;
        };
        self.commit_details_split_state.update(cx, |state, _| {
            state.set_ratio(ratio);
        });
    }

    /// Records where the divider was left for the current position and writes every remembered
    /// ratio back out. Called once a drag settles, not while it is moving.
    fn persist_split_ratio(&mut self, cx: &mut Context<Self>) {
        let ratio = self.commit_details_split_state.read(cx).visible_ratio();
        if !ratio.is_finite() {
            return;
        }
        // Called on tab switches too, so skip the sqlite round-trip when nothing moved.
        let key = self.commit_details_position.as_str();
        if self.commit_details_split_ratios.get(key) == Some(&ratio) {
            return;
        }
        // Re-read before writing: another git graph holds its own copy of this map, and writing
        // ours wholesale would drop whatever axis that one has since saved. The stored map wins
        // over our in-memory copy, which may itself be stale; only the entry being changed here
        // is ours to impose. Our earlier drags are already in the store.
        let mut ratios = Self::restore_split_ratios(cx);
        ratios.insert(self.commit_details_position.as_str().to_string(), ratio);
        self.commit_details_split_ratios = ratios;

        let Some(json) = serde_json::to_string(&self.commit_details_split_ratios).log_err() else {
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.write_kvp(DETAIL_PANEL_RATIOS_KEY.to_string(), json)
                .await
                .log_err()
        })
        .detach();
    }

    fn toggle_detail_panel_position(
        &mut self,
        _: &ToggleDetailPanelPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Save where the divider sits on the axis being left, so returning to it restores that
        // size rather than whatever the other axis happened to use.
        self.persist_split_ratio(cx);
        self.commit_details_position = self.commit_details_position.toggled();
        self.commit_details_split_state.update(cx, |state, _| {
            state.set_ratio(1.0);
        });
        self.apply_saved_split_ratio(cx);

        let value = self.commit_details_position.as_str().to_string();
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.write_kvp(DETAIL_PANEL_POSITION_KEY.to_string(), value)
                .await
                .log_err()
        })
        .detach();
        cx.notify();
    }

    /// Column widths are global rather than per item: the widths last dragged in any git graph
    /// apply to every git graph opened afterwards, across restarts. Path history has a different
    /// column layout, so it gets its own key.
    fn restore_and_persist_column_widths(
        column_widths: &Entity<RedistributableColumnsState>,
        log_source: &LogSource,
        cx: &mut Context<Self>,
    ) {
        let key = if matches!(log_source, LogSource::Path(_)) {
            COLUMN_WIDTHS_PATH_HISTORY_KEY
        } else {
            COLUMN_WIDTHS_KEY
        };

        let saved = KeyValueStore::global(cx)
            .read_kvp(key)
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str::<Vec<f32>>(&json).log_err())
            .filter(|fractions| {
                let sum: f32 = fractions.iter().sum();
                fractions.iter().all(|f| f.is_finite() && *f > 0.0) && (0.9..=1.1).contains(&sum)
            });
        if let Some(fractions) = saved {
            column_widths.update(cx, |state, _| {
                state.restore_widths(
                    fractions
                        .into_iter()
                        .map(DefiniteLength::Fraction)
                        .collect(),
                );
            });
        }

        let mut last_saved = column_widths.read(cx).committed_widths().clone();
        cx.observe(column_widths, move |_, column_widths, cx| {
            let widths = column_widths.read(cx).committed_widths().clone();
            if widths == last_saved {
                return;
            }
            last_saved = widths.clone();

            let fractions: Vec<f32> = widths
                .as_slice()
                .iter()
                .filter_map(|width| match width {
                    DefiniteLength::Fraction(fraction) => Some(*fraction),
                    DefiniteLength::Absolute(_) => None,
                })
                .collect();
            if fractions.len() != widths.cols() {
                return;
            }
            let Some(json) = serde_json::to_string(&fractions).log_err() else {
                return;
            };
            let kvp = KeyValueStore::global(cx);
            cx.background_spawn(
                async move { kvp.write_kvp(key.to_string(), json).await.log_err() },
            )
            .detach();
        })
        .detach();
    }

    fn hidden_columns_key(log_source: &LogSource) -> &'static str {
        if matches!(log_source, LogSource::Path(_)) {
            HIDDEN_COLUMNS_PATH_HISTORY_KEY
        } else {
            HIDDEN_COLUMNS_KEY
        }
    }

    /// Like the column widths, the hidden columns are global: closing a git graph and opening a
    /// new one keeps the columns hidden last. A restored item still applies its own saved mask
    /// on top of this.
    fn restore_column_visibility(log_source: &LogSource, cx: &App) -> TableRow<bool> {
        let cols = if matches!(log_source, LogSource::Path(_)) {
            TABLE_COLUMN_COUNT
        } else {
            GRAPH_LAYOUT_TABLE_OFFSET + TABLE_COLUMN_COUNT
        };
        let saved_mask = KeyValueStore::global(cx)
            .read_kvp(Self::hidden_columns_key(log_source))
            .log_err()
            .flatten()
            .and_then(|value| value.parse::<i32>().log_err())
            .map(|bits| {
                persistence::deserialize_hidden_columns(
                    bits,
                    persistence::hidden_column_bits(log_source),
                )
            })
            .filter(|mask| mask.iter().any(|is_hidden| !is_hidden));
        match saved_mask {
            Some(mask) => TableRow::from_vec(mask, cols),
            None => TableRow::from_element(false, cols),
        }
    }

    fn persist_column_visibility(&self, cx: &mut Context<Self>) {
        let key = Self::hidden_columns_key(&self.log_source);
        let bits = persistence::serialize_hidden_columns(
            self.column_visibility.as_slice(),
            persistence::hidden_column_bits(&self.log_source),
        );
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.write_kvp(key.to_string(), bits.to_string())
                .await
                .log_err()
        })
        .detach();
    }

    fn on_repository_event(
        &mut self,
        repository: Entity<Repository>,
        event: &RepositoryEvent,
        cx: &mut Context<Self>,
    ) {
        // Starting, stopping and finishing a merge or rebase all show up as
        // status, head or branch changes, and those are also the only events
        // that move HEAD or dirty the tree for the uncommitted row.
        if matches!(
            event,
            RepositoryEvent::StatusesChanged
                | RepositoryEvent::HeadChanged
                | RepositoryEvent::BranchListChanged
        ) {
            self.refresh_operation_in_progress(cx);
            self.sync_uncommitted_row(cx);
            self.select_uncommitted_by_default(cx);
        }
        // Adding, renaming or removing a remote, and fetching one, all rewrite
        // the remote-tracking branches.
        if matches!(event, RepositoryEvent::BranchListChanged) {
            self.reload_remote_names(cx);
        }
        match event {
            RepositoryEvent::GraphEvent((source, order), event)
                if source == &self.log_source && order == &self.log_order =>
            {
                if self.reload_pending {
                    self.finish_pending_reload(cx);
                }
                match event {
                    GitGraphEvent::FullyLoaded => {
                        if let Some(oid) = self.pending_select_sha {
                            let pending_sha_index = repository
                                .read(cx)
                                .get_graph_data(source.clone(), *order)
                                .and_then(|data| data.commit_oid_to_index.get(&oid).copied());
                            match pending_sha_index {
                                Some(index) => {
                                    let row = index + self.graph_data.repository_offset();
                                    self.select_entry(row, ScrollStrategy::Nearest, cx)
                                }
                                None => self.pending_selection_not_found(),
                            }
                        }
                        let count = match self.graph_data.max_commit_count {
                            AllCommitCount::FullyLoaded(count) | AllCommitCount::Loading(count) => {
                                count
                            }
                            AllCommitCount::NotLoaded => 0,
                        };
                        self.graph_data.max_commit_count = AllCommitCount::FullyLoaded(count);
                        // A detached worktree's HEAD gets a line once the
                        // whole graph shows whether it has that commit.
                        self.sync_uncommitted_row(cx);
                        cx.notify();
                    }
                    GitGraphEvent::LoadingError => {
                        cx.notify();
                    }
                    GitGraphEvent::CountUpdated(commit_count) => {
                        // The repository counts its own commits, without the uncommitted row.
                        let old_count = self
                            .graph_data
                            .commits
                            .len()
                            .saturating_sub(self.graph_data.repository_offset());

                        if let Some(pending_selection_index) =
                            repository.update(cx, |repository, cx| {
                                let GraphDataResponse {
                                    commits,
                                    is_loading,
                                    error: _,
                                } = repository.graph_data(
                                    source.clone(),
                                    *order,
                                    old_count..*commit_count,
                                    cx,
                                );
                                // Finishing a pending reload already added every
                                // loaded commit, and `graph_data` clamps an empty
                                // range at the end to the last commit.
                                if old_count < *commit_count {
                                    self.graph_data.add_commits(commits);
                                }

                                let pending_sha_index = self.pending_select_sha.and_then(|oid| {
                                    repository
                                        .get_graph_data(source.clone(), *order)
                                        .and_then(|data| {
                                            data.commit_oid_to_index.get(&oid).copied()
                                        })
                                        .map(|index| index + self.graph_data.repository_offset())
                                });

                                if !is_loading && pending_sha_index.is_none() {
                                    self.pending_selection_not_found();
                                }

                                pending_sha_index
                            })
                        {
                            self.select_entry(pending_selection_index, ScrollStrategy::Nearest, cx);
                        }

                        cx.notify();
                    }
                }
            }
            // The repository threw its graph away because refs moved. It does
            // so once per scan, however many of HEAD, the branches, the tags
            // and the stash changed, and not for the initial scans.
            RepositoryEvent::GraphDataCleared => {
                self.reload_after_ref_change(cx);
                // Refs moving can mean a commit in another worktree.
                self.refresh_worktree_probes(cx);
            }
            RepositoryEvent::GitWorktreeListChanged => {
                self.refresh_worktree_probes(cx);
                cx.notify();
            }
            RepositoryEvent::GraphEvent(_, _) => {}
            _ => {}
        }
    }

    /// Refs changed, so the repository threw its graph away and loads it again.
    /// The rows on screen stay until the first batch of the new graph arrives,
    /// rather than the graph going blank, and the selected commit is selected
    /// again once it is loaded.
    fn reload_after_ref_change(&mut self, cx: &mut Context<Self>) {
        // A commit asked for before the reload, but not loaded yet, wins over the selected row.
        if self.pending_select_sha.is_none() {
            self.pending_select_sha = self
                .selected_entry_idx
                .filter(|idx| !self.is_uncommitted_row(*idx))
                .and_then(|idx| self.graph_data.commits.get(idx))
                .map(|commit| commit.data.sha);
        }
        if self.graph_data.commits.is_empty() {
            self.invalidate_state(cx);
            return;
        }
        let Some(repository) = self.get_repository(cx) else {
            self.invalidate_state(cx);
            return;
        };
        self.reload_pending = true;
        repository.update(cx, |repository, cx| {
            repository.graph_data(self.log_source.clone(), self.log_order, 0..0, cx);
        });
    }

    fn finish_pending_reload(&mut self, cx: &mut Context<Self>) {
        self.invalidate_state(cx);
        self.fetch_initial_graph_data(cx);
    }

    fn fetch_initial_graph_data(&mut self, cx: &mut App) {
        if let Some(repository) = self.get_repository(cx) {
            repository.update(cx, |repository, cx| {
                let commits = repository
                    .graph_data(self.log_source.clone(), self.log_order, 0..usize::MAX, cx)
                    .commits;
                self.graph_data.add_commits(commits);
            });
        }
    }

    fn get_repository(&self, cx: &App) -> Option<Entity<Repository>> {
        let git_store = self.git_store.read(cx);
        git_store.repositories().get(&self.repo_id).cloned()
    }

    /// The hosting provider of the repository's default remote. Parsing the
    /// URL tries every registered provider, and the table and detail panel
    /// both need it on every render, so it is kept until the URL changes.
    fn git_remote(&self, cx: &App) -> Option<GitRemote> {
        let remote_url = self.get_repository(cx)?.read(cx).default_remote_url();
        let mut cached = self.git_remote_cache.borrow_mut();
        if let Some((cached_url, remote)) = cached.as_ref()
            && *cached_url == remote_url
        {
            return remote.clone();
        }
        let remote = remote_url.as_ref().and_then(|remote_url| {
            // Without a registry, which only tests lack, no provider would match.
            let provider_registry = GitHostingProviderRegistry::try_global(cx)?;
            let (provider, parsed) = parse_git_remote_url(provider_registry, remote_url)?;
            Some(GitRemote {
                host: provider,
                owner: parsed.owner.into(),
                repo: parsed.repo.into(),
            })
        });
        *cached = Some((remote_url, remote.clone()));
        remote
    }

    /// Groups the repository's other worktrees (its linked worktrees, plus the
    /// main checkout when the graph is open in a linked worktree) by the commit
    /// they have checked out, so that worktrees created outside of Zed, e.g. by
    /// an agent, can be found in the graph.
    fn worktrees_by_commit(&self, cx: &App) -> HashMap<Oid, Vec<GraphWorktree>> {
        let mut worktrees_by_commit: HashMap<Oid, Vec<GraphWorktree>> = HashMap::default();
        let Some(repository) = self.get_repository(cx) else {
            return worktrees_by_commit;
        };
        let repository = repository.read(cx);
        let name_anchor_path = repository.main_worktree_abs_path();
        for worktree in repository.linked_worktrees() {
            if worktree.is_bare
                || self
                    .ref_overlays
                    .iter()
                    .any(|overlay| overlay.hidden_worktrees.contains(&worktree.path))
            {
                continue;
            }
            let Some(sha) = worktree.sha.parse::<Oid>().log_err() else {
                continue;
            };
            worktrees_by_commit
                .entry(sha)
                .or_default()
                .push(GraphWorktree {
                    name: worktree
                        .directory_name(name_anchor_path, repository.path_style)
                        .into(),
                    branch_name: worktree
                        .branch_name()
                        .map(|branch| SharedString::from(branch.to_string())),
                    path: worktree.path.clone(),
                });
        }
        worktrees_by_commit
    }

    /// Returns the worktree, if any, that has the branch named by a `%D`
    /// decoration checked out.
    fn worktree_for_ref<'a>(
        ref_name: &str,
        worktrees: &'a [GraphWorktree],
    ) -> Option<&'a GraphWorktree> {
        let branch_name = Self::ref_name_from_decoration(ref_name)?;
        worktrees
            .iter()
            .find(|worktree| worktree.branch_name.as_ref() == Some(&branch_name))
    }

    /// Checks whether a ref name from git's `%D` decoration
    ///  format refers to the currently checked-out branch.
    fn is_head_ref(ref_name: &str, head_branch_name: &Option<SharedString>) -> bool {
        head_branch_name.as_ref().is_some_and(|head| {
            ref_name == head.as_ref() || ref_name.strip_prefix("HEAD -> ") == Some(head.as_ref())
        })
    }

    /// A decoration as the graph shows it: the checked-out branch without git's
    /// `HEAD -> ` prefix.
    fn ref_display_name(decoration: &str) -> &str {
        decoration.strip_prefix("HEAD -> ").unwrap_or(decoration)
    }

    /// The remotes a decoration can name: those `git remote` lists, plus any
    /// the branch list has remote branches of, in case the former is not read yet.
    fn known_remotes(&self, cx: &App) -> Vec<String> {
        let branch_list_remotes = self
            .get_repository(cx)
            .map(|repository| {
                repository
                    .read(cx)
                    .branch_list
                    .iter()
                    .filter_map(|branch| branch.remote_name())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.remote_names
            .iter()
            .cloned()
            .chain(branch_list_remotes)
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect()
    }

    /// The chip the refs column shows for a row, with whether it is the
    /// checked-out branch (the only chip with a check); every other ref on the
    /// row goes behind the "+N" counter. The checked-out branch wins. Without
    /// it, the remote ref it tracks is shown, since that is where the branch
    /// stands against its remote, then a local branch, a remote branch and a
    /// tag, in that order.
    fn primary_ref_badge(
        badges: &[RefBadge],
        head_branch_name: &Option<SharedString>,
        head_upstream_name: &Option<SharedString>,
    ) -> Option<(usize, bool)> {
        if let Some(index) = badges
            .iter()
            .position(|badge| Self::is_head_ref(badge.decoration.as_ref(), head_branch_name))
        {
            return Some((index, true));
        }
        if let Some(index) = badges
            .iter()
            .position(|badge| head_upstream_name.as_ref() == Some(&badge.decoration))
        {
            return Some((index, false));
        }
        let rank = |badge: &RefBadge| {
            if badge.decoration.starts_with("tag: ") {
                2
            } else if badge.is_remote_only {
                1
            } else {
                0
            }
        };
        badges
            .iter()
            .enumerate()
            .min_by_key(|(index, badge)| (rank(badge), *index))
            .map(|(index, _)| (index, false))
    }

    /// A detached `HEAD` and a remote's `HEAD` (`origin/HEAD`) only repeat
    /// another ref, so no chip is shown for them.
    fn is_hidden_decoration(decoration: &str) -> bool {
        decoration == "HEAD" || decoration.ends_with("/HEAD")
    }

    /// Turns a commit's decorations into the chips shown for it. A bare
    /// `HEAD` (detached) and every `<remote>/HEAD` are dropped, since they
    /// only repeat another ref, and a remote branch that sits on the same
    /// commit as the local branch of its name is folded into that branch's
    /// chip.
    fn ref_badges(ref_names: &[SharedString], remotes: &[String]) -> Vec<RefBadge> {
        // A remote name can contain a slash, so the longest matching remote wins.
        let split_remote = |name: &str| -> Option<(String, String)> {
            remotes
                .iter()
                .filter_map(|remote| {
                    let branch = name.strip_prefix(remote.as_str())?.strip_prefix('/')?;
                    (!branch.is_empty()).then(|| (remote.clone(), branch.to_string()))
                })
                .max_by_key(|(remote, _)| remote.len())
        };

        let mut local_branches = Vec::new();
        let mut remote_branches = Vec::new();
        for (position, decoration) in ref_names.iter().enumerate() {
            if Self::is_hidden_decoration(decoration) {
                continue;
            }
            if decoration.starts_with("tag: ") {
                local_branches.push((position, decoration.clone(), None));
                continue;
            }
            let is_checked_out = decoration.starts_with("HEAD -> ");
            let name = Self::ref_display_name(decoration);
            match split_remote(name).filter(|_| !is_checked_out) {
                Some((remote, branch)) => {
                    remote_branches.push((position, decoration.clone(), remote, branch))
                }
                None => local_branches.push((position, decoration.clone(), Some(name.to_string()))),
            }
        }

        let mut badges: Vec<(usize, RefBadge)> = Vec::new();
        let mut merged = vec![false; remote_branches.len()];
        for (position, decoration, branch) in local_branches {
            let mut remotes = Vec::new();
            if let Some(branch) = branch {
                for (index, (_, _, remote, remote_branch)) in remote_branches.iter().enumerate() {
                    if !merged[index] && *remote_branch == branch {
                        merged[index] = true;
                        remotes.push(SharedString::from(remote.clone()));
                    }
                }
            }
            badges.push((
                position,
                RefBadge {
                    decoration,
                    remotes,
                    is_remote_only: false,
                },
            ));
        }
        for (index, (position, decoration, _, _)) in remote_branches.into_iter().enumerate() {
            if !merged[index] {
                badges.push((
                    position,
                    RefBadge {
                        decoration,
                        remotes: Vec::new(),
                        is_remote_only: true,
                    },
                ));
            }
        }
        badges.sort_by_key(|(position, _)| *position);
        badges.into_iter().map(|(_, badge)| badge).collect()
    }

    /// Extracts a ref name (branch, remote ref, or tag) from a decoration in
    /// git's `%D` format, returning `None` for a detached `HEAD`.
    fn ref_name_from_decoration(decoration: &str) -> Option<SharedString> {
        let name = decoration
            .strip_prefix("tag: ")
            .or_else(|| decoration.strip_prefix("HEAD -> "))
            .unwrap_or(decoration);
        if name.is_empty() || name == "HEAD" {
            return None;
        }
        Some(SharedString::from(name.to_string()))
    }

    /// Renders a ref chip for the commit at `commit_idx`. Chips get a
    /// right-click handler that opens a ref-specific context menu, so that
    /// custom commands can be resolved against the clicked ref.
    /// `as_remote` draws the checked-out branch's chip on HEAD's commit as the
    /// remote it matches, for when its own chip is on the uncommitted row.
    fn render_ref_chip(
        &self,
        badge: &RefBadge,
        accent_color: gpui::Hsla,
        is_head: bool,
        as_remote: bool,
        worktree: Option<&GraphWorktree>,
        commit_idx: usize,
        background: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = badge.decoration.clone();
        let is_remote_only = badge.is_remote_only;
        let display_name = badge.label();
        let remotes_tooltip = badge.remotes_tooltip();
        let mut tooltip_text = Self::ref_display_name(&name).to_string();
        if let Some(remotes_tooltip) = &remotes_tooltip {
            tooltip_text.push('\n');
            tooltip_text.push_str(remotes_tooltip);
        }
        if let Some(worktree) = worktree {
            tooltip_text.push_str(&format!(
                "\nChecked out in worktree {}",
                worktree.path.display()
            ));
        }
        let tooltip_text = SharedString::from(tooltip_text);
        let is_in_worktree = worktree.is_some();
        let chip_id = SharedString::from(format!("git-graph-ref-chip-{commit_idx}-{name}"));
        let is_branch =
            !name.starts_with("tag: ") && Self::ref_name_from_decoration(&name).is_some();

        div()
            .id(chip_id)
            .min_w_0()
            .overflow_hidden()
            .when(is_branch, |chip| {
                chip.on_drag(
                    DraggedRef { name: name.clone() },
                    |dragged, _offset, _window, cx| cx.new(|_| dragged.clone()),
                )
            })
            .child(
                Chip::new(display_name)
                    .label_size(LabelSize::Small)
                    .truncate()
                    .when_some(
                        remotes_tooltip.filter(|_| !as_remote),
                        |chip, remotes_tooltip| {
                            chip.end_slot(
                                div()
                                    .id("remotes")
                                    .flex_none()
                                    .child(
                                        Icon::new(IconName::Server)
                                            .size(IconSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .tooltip(Tooltip::text(remotes_tooltip)),
                            )
                        },
                    )
                    .map(|chip| {
                        if is_head {
                            chip.icon(IconName::Check)
                                .bg_color(background.blend(accent_color.opacity(0.25)))
                                .border_color(accent_color.opacity(0.5))
                        } else if as_remote {
                            chip.icon(IconName::Server)
                                .icon_color(Color::Custom(accent_color))
                                .bg_color(background.blend(accent_color.opacity(0.08)))
                                .border_color(accent_color.opacity(0.25))
                        } else if is_in_worktree {
                            chip.icon(IconName::GitWorktree)
                                .icon_color(Color::Custom(accent_color))
                                .bg_color(background.blend(accent_color.opacity(0.08)))
                                .border_color(accent_color.opacity(0.25))
                        } else if is_remote_only {
                            chip.icon(IconName::Server)
                                .icon_color(Color::Muted)
                                .bg_color(background)
                                .border_color(accent_color.opacity(0.25))
                        } else {
                            chip.icon(IconName::GitBranch)
                                .icon_color(Color::Custom(accent_color))
                                .bg_color(background.blend(accent_color.opacity(0.08)))
                                .border_color(accent_color.opacity(0.25))
                        }
                    }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();

                        this.deploy_ref_context_menu(
                            event.position,
                            commit_idx,
                            name.clone(),
                            window,
                            cx,
                        );
                    }
                }),
            )
            .tooltip(move |_window, cx| Tooltip::simple(tooltip_text.clone(), cx))
            .into_any_element()
    }

    fn render_stash_chip(
        &self,
        stash: StashEntry,
        accent_color: gpui::Hsla,
        background: gpui::Hsla,
        commit_idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = SharedString::from(format!("stash@{{{}}}", stash.index));
        let tooltip_text = SharedString::from(format!("{name}\n{}", stash.message));
        div()
            .id(SharedString::from(format!(
                "git-graph-stash-chip-{commit_idx}"
            )))
            .min_w_0()
            .overflow_hidden()
            .child(
                Chip::new(name)
                    .label_size(LabelSize::Small)
                    .truncate()
                    .icon(IconName::Archive)
                    .icon_color(Color::Custom(accent_color))
                    .bg_color(background.blend(accent_color.opacity(0.08)))
                    .border_color(accent_color.opacity(0.25)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.deploy_stash_context_menu(
                        event.position,
                        commit_idx,
                        stash.clone(),
                        window,
                        cx,
                    );
                }),
            )
            .tooltip(move |_window, cx| Tooltip::simple(tooltip_text.clone(), cx))
            .into_any_element()
    }

    fn render_ref_count_chip(
        &self,
        hidden_refs: Vec<RefBadge>,
        hidden_worktrees: Vec<GraphWorktree>,
        accent_color: gpui::Hsla,
        commit_idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hidden_refs_text = hidden_refs
            .iter()
            .map(|badge| match badge.remotes_tooltip() {
                Some(remotes) => format!("- {} ({remotes})", badge.label()),
                None => format!("- {}", badge.label()),
            })
            .chain(
                hidden_worktrees
                    .iter()
                    .map(|worktree| format!("- Worktree {}", worktree.name)),
            )
            .collect::<Vec<_>>()
            .join("\n");
        let chip_id = SharedString::from(format!("git-graph-ref-count-chip-{commit_idx}"));
        let hidden_count = hidden_refs.len() + hidden_worktrees.len();

        div()
            .id(chip_id)
            .flex_none()
            .cursor_pointer()
            .child(
                Chip::new(format!("+{hidden_count}"))
                    .label_size(LabelSize::Small)
                    .label_color(Color::Muted)
                    .border_color(accent_color.opacity(0.25)),
            )
            .tooltip(move |_window, cx| Tooltip::simple(hidden_refs_text.clone(), cx))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();

                    this.deploy_hidden_refs_context_menu(
                        event.position,
                        commit_idx,
                        hidden_refs.clone(),
                        hidden_worktrees.clone(),
                        window,
                        cx,
                    );
                }),
            )
            .into_any_element()
    }

    /// Renders a chip for worktrees whose checkout isn't already shown by a
    /// branch chip (e.g. a detached worktree). Clicking it switches to the
    /// first worktree; the tooltip lists all of them.
    fn render_worktree_chip(
        &self,
        worktrees: Vec<GraphWorktree>,
        accent_color: gpui::Hsla,
        background: gpui::Hsla,
        commit_idx: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let first_worktree = worktrees.first()?.clone();
        let label: SharedString = if worktrees.len() > 1 {
            format!("{} +{}", first_worktree.name, worktrees.len() - 1).into()
        } else {
            first_worktree.name.clone()
        };
        let tooltip_text = worktrees
            .iter()
            .map(|worktree| match &worktree.branch_name {
                Some(branch_name) => format!(
                    "Worktree {} ({branch_name})\n{}",
                    worktree.name,
                    worktree.path.display()
                ),
                None => format!("Worktree {}\n{}", worktree.name, worktree.path.display()),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let chip_id = SharedString::from(format!(
            "git-graph-worktree-chip-{commit_idx}-{}",
            first_worktree.path.display()
        ));

        Some(
            div()
                .id(chip_id)
                .min_w_0()
                .overflow_hidden()
                .cursor_pointer()
                .child(
                    Chip::new(label)
                        .label_size(LabelSize::Small)
                        .truncate()
                        .icon(IconName::GitWorktree)
                        .icon_color(Color::Custom(accent_color))
                        .bg_color(background.blend(accent_color.opacity(0.08)))
                        .border_color(accent_color.opacity(0.25)),
                )
                .tooltip(move |_window, cx| Tooltip::simple(tooltip_text.clone(), cx))
                .on_click(move |_, window, cx| {
                    Self::switch_to_worktree(&first_worktree, window, cx);
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.deploy_worktree_context_menu(
                            event.position,
                            commit_idx,
                            worktrees.clone(),
                            window,
                            cx,
                        );
                    }),
                )
                .into_any_element(),
        )
    }

    /// A horizontal dashed line that grows to fill the space between a ref badge
    /// and the right edge of the refs column, visually connecting the badge to its
    /// commit node (the canvas paints the rest of the connector up to the node).
    fn render_dashed_connector(color: Hsla) -> AnyElement {
        gpui::canvas(
            move |_bounds, _window, _cx| {},
            move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _cx: &mut App| {
                let y = bounds.origin.y + bounds.size.height / 2.0;
                paint_dashed_connector(
                    bounds.origin.x,
                    bounds.origin.x + bounds.size.width,
                    y,
                    color,
                    window,
                );
            },
        )
        .flex_1()
        .h_full()
        .into_any_element()
    }

    fn render_table_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Vec<AnyElement>> {
        let repository = self.get_repository(cx);

        let row_height = Self::row_height(window, cx);

        let remote = self.git_remote(cx);

        // We fetch data outside the visible viewport to avoid loading entries when
        // users scroll through the git graph
        if let Some(repository) = repository.as_ref() {
            const FETCH_RANGE: usize = 100;
            // The uncommitted rows stand for no commit.
            let first_commit_row = self.graph_data.repository_offset();
            repository.update(cx, |repository, cx| {
                self.graph_data.commits[range.start.saturating_sub(FETCH_RANGE)
                    ..(range.end + FETCH_RANGE)
                        .min(self.graph_data.commits.len().saturating_sub(1))]
                    .iter()
                    .enumerate()
                    .filter(|(offset, _)| {
                        range.start.saturating_sub(FETCH_RANGE) + offset >= first_commit_row
                    })
                    .map(|(_, commit)| commit)
                    .for_each(|commit| {
                        repository.fetch_commit_data(commit.data.sha, false, cx);
                    });
            });
        }

        range
            .map(|idx| {
                let Some((commit, repository)) =
                    self.graph_data.commits.get(idx).zip(repository.as_ref())
                else {
                    return (0..4)
                        .map(|_| div().h(row_height).into_any_element())
                        .collect();
                };

                if self.is_uncommitted_row(idx) {
                    return self.render_uncommitted_row_cells(idx, row_height, cx);
                }

                let data = repository.update(cx, |repository, cx| {
                    repository
                        .fetch_commit_data(commit.data.sha, false, cx)
                        .clone()
                });

                let short_sha = commit.data.sha.display_short();
                let mut formatted_time = String::new();
                let subject: SharedString;
                let author_name: SharedString;
                let author_email: Option<SharedString>;

                if let CommitDataState::Loaded(ref data) = data {
                    subject = data.subject.clone();
                    author_name = data.author_name.clone();
                    author_email =
                        (!data.author_email.is_empty()).then(|| data.author_email.clone());
                    formatted_time = format_timestamp(
                        data.commit_timestamp,
                        GitGraphSettings::get_global(cx).date_style,
                        cx,
                    );
                } else {
                    subject = "Loading…".into();
                    author_name = SharedString::default();
                    author_email = None;
                }

                let is_selected = self.selected_rows().contains(idx);
                let is_matched = self.search_state.matches.contains(&commit.data.sha);
                let column_label = |label: SharedString| {
                    Label::new(label)
                        .when(!is_selected, |c| c.color(Color::Muted))
                        .truncate()
                        .into_any_element()
                };

                let subject_label = if is_matched {
                    let query = match &self.search_state.state {
                        QueryState::Confirmed((query, _)) => Some(query.clone()),
                        _ => None,
                    };
                    let highlight_ranges = query
                        .and_then(|q| {
                            let ranges = if self.search_state.case_sensitive {
                                subject
                                    .match_indices(q.as_str())
                                    .map(|(start, matched)| start..start + matched.len())
                                    .collect::<Vec<_>>()
                            } else {
                                let q = q.to_lowercase();
                                let subject_lower = subject.to_lowercase();

                                subject_lower
                                    .match_indices(&q)
                                    .filter_map(|(start, matched)| {
                                        let end = start + matched.len();
                                        subject.is_char_boundary(start).then_some(()).and_then(
                                            |_| subject.is_char_boundary(end).then_some(start..end),
                                        )
                                    })
                                    .collect::<Vec<_>>()
                            };

                            (!ranges.is_empty()).then_some(ranges)
                        })
                        .unwrap_or_default();
                    HighlightedLabel::from_ranges(subject, highlight_ranges)
                        .when(!is_selected, |c| c.color(Color::Muted))
                        .truncate()
                        .into_any_element()
                } else {
                    column_label(subject)
                };

                vec![
                    div()
                        .id(ElementId::NamedInteger("commit-subject".into(), idx as u64))
                        .overflow_hidden()
                        .child(h_flex().gap_2().overflow_hidden().child(subject_label))
                        .into_any_element(),
                    column_label(formatted_time.into()),
                    {
                        let avatar_sha: SharedString = commit.data.sha.to_string().into();
                        let avatar = CommitAvatar::new(&avatar_sha, author_email, remote.as_ref())
                            .size(px(16.))
                            .render(window, cx);
                        h_flex()
                            .id(ElementId::NamedInteger("commit-author".into(), idx as u64))
                            .items_center()
                            .gap_1p5()
                            .overflow_hidden()
                            .child(avatar)
                            .child(column_label(author_name))
                            .into_any_element()
                    },
                    column_label(short_sha.into()),
                ]
            })
            .collect()
    }

    fn cancel(&mut self, _: &Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        if self.autoscroll.is_some() {
            self.stop_autoscroll(cx);
            return;
        }
        self.clear_selection();
        cx.emit(ItemEvent::Edit);
        cx.notify();
    }

    fn start_autoscroll(
        &mut self,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(AUTOSCROLL_FRAME).await;
                let Ok(true) =
                    this.update_in(cx, |this, window, cx| this.step_autoscroll(window, cx))
                else {
                    break;
                };
            }
        });
        self.autoscroll = Some(MiddleClickAutoscroll {
            anchor,
            moved: false,
            _task: task,
        });
        cx.notify();
    }

    /// Selects every commit the author of the commit at `row` made on the same
    /// local day, by author date, the one the Date column shows. git can only
    /// limit by committer date, which is never before the author date, so it
    /// narrows the search to commits committed since that day and the author
    /// date is checked here; rebased commits keep their author date.
    fn select_author_day(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.is_uncommitted_row(row) {
            return;
        }
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let Some(sha) = self
            .graph_data
            .commits
            .get(row)
            .map(|commit| commit.data.sha)
        else {
            return;
        };
        let log_source = self.log_source.clone();
        self._author_day_task = Some(cx.spawn(async move |this, cx| {
            let Some(clicked) = load_commit_data(&repository, vec![sha], cx)
                .await
                .into_iter()
                .next()
                .flatten()
            else {
                return;
            };
            let Ok(time) = OffsetDateTime::from_unix_timestamp(clicked.commit_timestamp) else {
                return;
            };
            let day_start = time
                .to_offset(local_utc_offset())
                .replace_time(time::Time::MIDNIGHT)
                .unix_timestamp();
            let day_end = day_start + 24 * 60 * 60;

            // People commit from more than one address, so a commit by the
            // same name counts as well as one from the same email. git ORs
            // nothing within one query, hence a search for each.
            let author_name = clicked.author_name.replace('"', "");
            let authors = [clicked.author_email.to_string(), author_name]
                .into_iter()
                .filter(|author| !author.trim().is_empty());
            let (request_tx, request_rx) = async_channel::unbounded::<Oid>();
            repository.update(cx, |repository, cx| {
                for author in authors {
                    repository.search_commits(
                        log_source.clone(),
                        SearchCommitArgs {
                            query: format!("author:\"{author}\" since:@{day_start}").into(),
                            case_sensitive: false,
                            // The author is matched by the identity the commit
                            // records, the one its details were loaded with.
                            ignore_mailmap: true,
                        },
                        request_tx.clone(),
                        cx,
                    );
                }
            });
            drop(request_tx);
            let mut candidates = HashSet::default();
            while let Ok(oid) = request_rx.recv().await {
                candidates.insert(oid);
            }
            let candidates: Vec<Oid> = candidates.into_iter().collect();

            let matches: Vec<Oid> = load_commit_data(&repository, candidates, cx)
                .await
                .into_iter()
                .flatten()
                .filter(|data| {
                    (data.author_email == clicked.author_email
                        || data.author_name == clicked.author_name)
                        && (day_start..day_end).contains(&data.commit_timestamp)
                })
                .map(|data| data.sha)
                .collect();

            this.update(cx, |this, cx| this.select_commits(sha, &matches, cx))
                .ok();
        }));
    }

    /// Selects the loaded rows of `oids`, with the cursor on `cursor_sha`.
    fn select_commits(&mut self, cursor_sha: Oid, oids: &[Oid], cx: &mut Context<Self>) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let offset = self.graph_data.repository_offset();
        let rows: BTreeSet<usize> = {
            let repository = repository.read(cx);
            let Some(data) = repository.get_graph_data(self.log_source.clone(), self.log_order)
            else {
                return;
            };
            oids.iter()
                .chain([&cursor_sha])
                .filter_map(|oid| data.commit_oid_to_index.get(oid))
                .map(|index| index + offset)
                .filter(|row| *row < self.graph_data.commits.len())
                .collect()
        };
        let Some(cursor) = rows
            .iter()
            .copied()
            .find(|row| self.graph_data.commits[*row].data.sha == cursor_sha)
        else {
            return;
        };
        self.selection_anchor_idx = Some(cursor);
        self.multi_selected_idxs = if rows.len() > 1 {
            Rc::new(rows)
        } else {
            Rc::default()
        };
        self.move_selection_cursor(cursor, ScrollStrategy::Nearest, cx);
        cx.notify();
    }

    fn stop_autoscroll(&mut self, cx: &mut Context<Self>) {
        if self.autoscroll.take().is_some() {
            cx.notify();
        }
    }

    /// Scrolls one frame's worth towards the pointer. Returns whether the
    /// autoscroll is still running.
    fn step_autoscroll(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(autoscroll) = self.autoscroll.as_mut() else {
            return false;
        };
        let offset = window.mouse_position().y - autoscroll.anchor.y;
        let beyond = offset.abs() - AUTOSCROLL_DEAD_ZONE;
        if beyond > px(0.) {
            autoscroll.moved = true;
            let step = (beyond * AUTOSCROLL_SPEED).min(AUTOSCROLL_MAX_STEP);
            // A pointer below the anchor moves further down the history,
            // which is a more negative scroll offset.
            let delta = if offset > px(0.) { -step } else { step };
            self.scroll_graph_by(delta, window, cx);
        }
        true
    }

    fn selected_rows(&self) -> SelectedRows {
        SelectedRows {
            cursor: self.selected_entry_idx,
            rows: self.multi_selected_idxs.clone(),
            uncommitted_row_selected: (self.uncommitted_selected
                && self.selected_uncommitted_row < self.graph_data.uncommitted_row_count)
                .then_some(self.selected_uncommitted_row),
        }
    }

    /// The selected rows in graph order, newest first. Rows past the end of the
    /// loaded commits are dropped because the selection is kept as indices and
    /// the graph can reload with fewer rows under it.
    fn selected_indices(&self) -> Vec<usize> {
        let commit_count = self.graph_data.commits.len();
        if self.multi_selected_idxs.is_empty() {
            return self
                .selected_entry_idx
                .filter(|idx| *idx < commit_count)
                .into_iter()
                .collect();
        }
        self.multi_selected_idxs
            .iter()
            .copied()
            .take_while(|idx| *idx < commit_count)
            .collect()
    }

    fn selected_commit_count(&self) -> usize {
        if self.multi_selected_idxs.is_empty() {
            return self.selected_entry_idx.is_some() as usize;
        }
        self.multi_selected_idxs.len()
    }

    fn extend_selection_up(
        &mut self,
        _: &ExtendSelectionUp,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cursor) = self.selected_entry_idx else {
            self.select_entry(0, ScrollStrategy::Nearest, cx);
            return;
        };
        self.extend_selection(cursor.saturating_sub(1), ScrollStrategy::Nearest, cx);
    }

    fn extend_selection_down(
        &mut self,
        _: &ExtendSelectionDown,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cursor) = self.selected_entry_idx else {
            self.select_entry(0, ScrollStrategy::Nearest, cx);
            return;
        };
        let Some(last_idx) = self.graph_data.commits.len().checked_sub(1) else {
            return;
        };
        self.extend_selection((cursor + 1).min(last_idx), ScrollStrategy::Nearest, cx);
    }

    /// Selects the contiguous range from the anchor to `idx`, replacing any
    /// other selected rows, the way shift-click does in a file list.
    fn extend_selection(
        &mut self,
        idx: usize,
        scroll_strategy: ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        // The uncommitted row is not a commit that ranges or the commit actions
        // could include.
        if self.is_uncommitted_row(idx) {
            return;
        }
        let anchor = *self
            .selection_anchor_idx
            .get_or_insert(self.selected_entry_idx.unwrap_or(idx));
        self.multi_selected_idxs = if anchor == idx {
            Rc::default()
        } else {
            Rc::new((anchor.min(idx)..=anchor.max(idx)).collect())
        };
        self.move_selection_cursor(idx, scroll_strategy, cx);
        cx.notify();
    }

    /// Adds `idx` to the selection or removes it, the way ctrl-click does in a
    /// file list. The toggled row becomes the anchor for a following shift-click.
    fn toggle_selection(
        &mut self,
        idx: usize,
        scroll_strategy: ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        if self.is_uncommitted_row(idx) {
            return;
        }
        let Some(cursor) = self.selected_entry_idx else {
            self.select_entry(idx, scroll_strategy, cx);
            return;
        };

        let rows = Rc::make_mut(&mut self.multi_selected_idxs);
        if rows.is_empty() {
            rows.insert(cursor);
        }
        let cursor_target = if rows.remove(&idx) {
            if cursor == idx {
                rows.iter().next_back().copied()
            } else {
                Some(cursor)
            }
        } else {
            rows.insert(idx);
            Some(idx)
        };
        if rows.len() <= 1 {
            rows.clear();
        }
        self.selection_anchor_idx = Some(idx);

        match cursor_target {
            Some(cursor_target) => self.move_selection_cursor(cursor_target, scroll_strategy, cx),
            None => {
                self.clear_selection();
                cx.emit(ItemEvent::Edit);
            }
        }
        cx.notify();
    }

    fn select_first(&mut self, _: &SelectFirst, _window: &mut Window, cx: &mut Context<Self>) {
        self.select_entry(0, ScrollStrategy::Nearest, cx);
    }

    fn select_prev(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(selected_entry_idx) = &self.selected_entry_idx {
            self.select_entry(
                selected_entry_idx.saturating_sub(1),
                ScrollStrategy::Nearest,
                cx,
            );
        } else if self.uncommitted_selected && self.selected_uncommitted_row > 0 {
            self.select_entry(
                self.selected_uncommitted_row - 1,
                ScrollStrategy::Nearest,
                cx,
            );
        } else {
            self.select_first(&SelectFirst, window, cx);
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(selected_entry_idx) = &self.selected_entry_idx {
            self.select_entry(
                selected_entry_idx
                    .saturating_add(1)
                    .min(self.graph_data.commits.len().saturating_sub(1)),
                ScrollStrategy::Nearest,
                cx,
            );
        } else if self.uncommitted_selected && self.graph_data.uncommitted_row_count > 0 {
            self.select_entry(
                (self.selected_uncommitted_row + 1)
                    .min(self.graph_data.commits.len().saturating_sub(1)),
                ScrollStrategy::Nearest,
                cx,
            );
        } else {
            self.select_prev(&SelectPrevious, window, cx);
        }
    }

    fn select_last(&mut self, _: &SelectLast, _window: &mut Window, cx: &mut Context<Self>) {
        self.select_entry(
            self.graph_data.commits.len().saturating_sub(1),
            ScrollStrategy::Nearest,
            cx,
        );
    }

    fn scroll_up(&mut self, _: &ScrollUp, window: &mut Window, cx: &mut Context<Self>) {
        let step = (self.visible_row_count(window, cx) / 2).max(1);
        let target_idx = self.selected_entry_idx.unwrap_or(0).saturating_sub(step);

        self.select_entry(target_idx, ScrollStrategy::Nearest, cx);
    }

    fn scroll_down(&mut self, _: &ScrollDown, window: &mut Window, cx: &mut Context<Self>) {
        let Some(last_entry_idx) = self.graph_data.commits.len().checked_sub(1) else {
            return;
        };

        let step = (self.visible_row_count(window, cx) / 2).max(1);
        let target_idx = self
            .selected_entry_idx
            .unwrap_or(0)
            .saturating_add(step)
            .min(last_entry_idx);

        self.select_entry(target_idx, ScrollStrategy::Nearest, cx);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected_commit_view(window, cx);
    }

    fn toggle_changed_files_view(
        &mut self,
        _: &ToggleChangedFilesView,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.changed_files_view_mode = self.changed_files_view_mode.toggled();
        self.changed_files_scroll_handle
            .scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn search(&mut self, query: SharedString, cx: &mut Context<Self>) {
        let Some(repo) = self.get_repository(cx) else {
            return;
        };

        self.search_state.matches.clear();
        self.search_state.selected_index = None;
        self.search_state.editor.update(cx, |editor, _cx| {
            editor.set_text_style_refinement(Default::default());
        });

        if query.as_str().is_empty() {
            self.search_state.state = QueryState::Empty;
            cx.notify();
            return;
        }

        let (request_tx, request_rx) = async_channel::unbounded::<Oid>();

        repo.update(cx, |repo, cx| {
            repo.search_commits(
                self.log_source.clone(),
                SearchCommitArgs {
                    query: query.clone(),
                    case_sensitive: self.search_state.case_sensitive,
                    ignore_mailmap: false,
                },
                request_tx,
                cx,
            );
        });

        let search_task = cx.spawn(async move |this, cx| {
            while let Ok(first_oid) = request_rx.recv().await {
                let mut pending_oids = vec![first_oid];
                while let Ok(oid) = request_rx.try_recv() {
                    pending_oids.push(oid);
                }

                this.update(cx, |this, cx| {
                    if this.search_state.selected_index.is_none() {
                        this.search_state.selected_index = Some(0);
                        this.select_commit_by_sha(first_oid, cx);
                    }

                    this.search_state.matches.extend(pending_oids);
                    cx.notify();
                })
                .ok();
            }

            this.update(cx, |this, cx| {
                if this.search_state.matches.is_empty() {
                    this.search_state.editor.update(cx, |editor, cx| {
                        editor.set_text_style_refinement(TextStyleRefinement {
                            color: Some(Color::Error.color(cx)),
                            ..Default::default()
                        });
                    });
                }
            })
            .ok();
        });

        self.search_state.state = QueryState::Confirmed((query, search_task));
        cx.emit(ItemEvent::Edit);
    }

    fn confirm_search(&mut self, _: &menu::Confirm, _window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search_state.editor.read(cx).text(cx).into();
        self.search(query, cx);
    }

    fn activate_search_editor_if_focused(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_state.editor.update(cx, |editor, cx| {
            if editor.is_focused(window) {
                editor.select_all(&Default::default(), window, cx);
                editor.show_cursor(cx);
            }
        });
    }

    fn focus_next_tab_stop(
        &mut self,
        _: &FocusNextTabStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus_next(cx);
        self.activate_search_editor_if_focused(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn focus_previous_tab_stop(
        &mut self,
        _: &FocusPreviousTabStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus_prev(cx);
        self.activate_search_editor_if_focused(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn select_entry(
        &mut self,
        idx: usize,
        scroll_strategy: ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        self.selection_anchor_idx = None;
        if !self.multi_selected_idxs.is_empty() {
            self.multi_selected_idxs = Rc::default();
            cx.notify();
        }
        self.move_selection_cursor(idx, scroll_strategy, cx);
    }

    fn move_selection_cursor(
        &mut self,
        idx: usize,
        scroll_strategy: ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        // Moving onto the uncommitted row (with the arrow keys, say) shows the
        // working tree's changes; it isn't a commit to load.
        if self.is_uncommitted_row(idx) {
            self.select_uncommitted_row(idx, cx);
            return;
        }
        if idx >= self.graph_data.commits.len() {
            debug_assert!(
                idx < self.graph_data.commits.len(),
                "attempted to select out of bounds index: {idx}, commits.len: {}",
                self.graph_data.commits.len()
            );
            return;
        }

        self.uncommitted_selected = false;
        self.uncommitted_default_applied = true;
        self.pending_select_sha = None;
        if self.selected_entry_idx == Some(idx) {
            return;
        }

        let Some(commit) = self.graph_data.commits.get(idx) else {
            return;
        };
        let sha = commit.data.sha;

        self.selected_entry_idx = Some(idx);
        self.table_interaction_state.update(cx, |state, cx| {
            state.scroll_handle.scroll_to_item(idx, scroll_strategy);
            cx.notify();
        });

        if self.selected_commit_sha == Some(sha) {
            cx.emit(ItemEvent::Edit);
            cx.notify();
            return;
        }

        self.selected_commit_sha = Some(sha);
        self.selected_commit_changes = None;
        self.changed_files_expanded_dirs.clear();
        self.changed_files_scroll_handle
            .scroll_to_item(0, ScrollStrategy::Top);

        let Some(repository) = self.get_repository(cx) else {
            return;
        };

        let commit_sha = commit.data.sha;
        let diff_handle = sha.to_string();

        self.load_selected_commit_message(cx, &sha, &repository);

        let diff_task =
            repository.update(cx, |repo, cx| repo.load_commit_diff(diff_handle, false, cx));

        self._commit_diff_task = Some(cx.spawn(async move |this, cx| {
            if let Ok(diff) = diff_task.await {
                let computed = cx
                    .background_spawn(async move { SelectedCommitChanges::compute(diff) })
                    .await;
                this.update(cx, |this, cx| {
                    this.selected_commit_changes =
                        Some(SelectedCommitChanges::new(commit_sha, computed));
                    cx.notify();
                })
                .ok();
            }
        }));

        cx.emit(ItemEvent::Edit);
        cx.notify();
    }

    fn load_selected_commit_message(
        &mut self,
        cx: &mut Context<'_, Self>,
        sha: &Oid,
        repository: &Entity<Repository>,
    ) {
        if self
            .selected_commit_message
            .as_ref()
            .is_some_and(|old| old.sha == *sha)
        {
            return;
        }

        self._selected_commit_message_task = None;
        match repository.update(cx, |repo, cx| {
            repo.fetch_commit_data(*sha, true, cx).clone()
        }) {
            CommitDataState::Loaded(commit_data) => {
                self.set_selected_commit_message(cx, commit_data.sha, commit_data.message.clone());
            }
            CommitDataState::Loading(Some(receiver)) => {
                self._selected_commit_message_task = Some(cx.spawn(async move |this, cx| {
                    if let Ok(commit_data) = receiver.await {
                        this.update(cx, |this, cx| {
                            this.set_selected_commit_message(
                                cx,
                                commit_data.sha,
                                commit_data.message.clone(),
                            );
                        })
                        .log_err();
                    }
                }))
            }
            _ => {
                debug_panic!(
                    "Fetched commit data asynchronously, but was not given a listener or cached commit data."
                );
            }
        };
    }

    fn set_selected_commit_message(
        &mut self,
        cx: &mut Context<'_, GitGraph>,
        sha: Oid,
        message: SharedString,
    ) {
        let languages = self
            .workspace
            .read_with(cx, |workspace, cx| {
                workspace.project().read(cx).languages().clone()
            })
            .log_err();
        self.selected_commit_message = Some(DetailPanelCommitMessage {
            sha,
            message: cx.new(|cx| Markdown::new(message, languages, None, cx)),
            scroll_handle: ScrollHandle::new(),
        });
        self._selected_commit_message_task = None;
        cx.notify();
    }

    fn select_previous_match(&mut self, cx: &mut Context<Self>) {
        if self.search_state.matches.is_empty() {
            return;
        }

        let mut prev_selection = self.search_state.selected_index.unwrap_or_default();

        if prev_selection == 0 {
            prev_selection = self.search_state.matches.len() - 1;
        } else {
            prev_selection -= 1;
        }

        let Some(&oid) = self.search_state.matches.get_index(prev_selection) else {
            return;
        };

        self.search_state.selected_index = Some(prev_selection);
        self.select_commit_by_sha(oid, cx);
    }

    fn select_next_match(&mut self, cx: &mut Context<Self>) {
        if self.search_state.matches.is_empty() {
            return;
        }

        let mut next_selection = self
            .search_state
            .selected_index
            .map(|index| index + 1)
            .unwrap_or_default();

        if next_selection >= self.search_state.matches.len() {
            next_selection = 0;
        }

        let Some(&oid) = self.search_state.matches.get_index(next_selection) else {
            return;
        };

        self.search_state.selected_index = Some(next_selection);
        self.select_commit_by_sha(oid, cx);
    }

    pub fn set_repo_id(&mut self, repo_id: RepositoryId, cx: &mut Context<Self>) {
        let repository = self
            .git_store
            .read(cx)
            .repositories()
            .get(&repo_id)
            .cloned();
        if repo_id != self.repo_id
            && let Some(repository) = repository
        {
            self.repo_id = repo_id;
            self.clear_selection();
            self.repo_work_directory = Some(repository.read(cx).work_directory_abs_path.clone());
            self.working_tree_changes.update(cx, |changes, cx| {
                changes.set_repository(Some(repo_id), cx);
            });
            self.invalidate_state(cx);
            self.reload_remote_names(cx);
            self.refresh_worktree_probes(cx);
        }
    }

    /// When the project scans a repository again, for example after one of its worktrees
    /// changed, the git store drops it and adds it back under a new id. The graph kept the old
    /// id and found no repository under it, so it showed no uncommitted changes and an empty
    /// detail panel while still drawing the commits it had loaded. It now moves to the
    /// repository at the same working directory.
    fn follow_rescanned_repository(&mut self, cx: &mut Context<Self>) {
        if self.get_repository(cx).is_some() {
            return;
        }
        let Some(work_directory) = self.repo_work_directory.clone() else {
            return;
        };
        let rescanned = self
            .git_store
            .read(cx)
            .repositories()
            .iter()
            .find(|(_, repository)| {
                repository.read(cx).work_directory_abs_path.as_ref() == work_directory.as_ref()
            })
            .map(|(repo_id, _)| *repo_id);
        if let Some(repo_id) = rescanned {
            self.set_repo_id(repo_id, cx);
        }
    }

    pub fn select_commit_by_sha(&mut self, sha: impl TryInto<Oid>, cx: &mut Context<Self>) {
        fn inner(this: &mut GitGraph, oid: Oid, cx: &mut Context<GitGraph>) {
            let Some(selected_repository) = this.get_repository(cx) else {
                return;
            };

            let Some(index) = selected_repository
                .read(cx)
                .get_graph_data(this.log_source.clone(), this.log_order)
                .and_then(|data| data.commit_oid_to_index.get(&oid))
                .copied()
            else {
                this.pending_select_sha = Some(oid);
                return;
            };

            this.pending_select_sha = None;
            let row = index + this.graph_data.repository_offset();
            this.select_entry(row, ScrollStrategy::Center, cx);
        }

        if let Ok(oid) = sha.try_into() {
            inner(self, oid, cx);
        }
    }

    fn open_selected_commit_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected_entry_index) = self.selected_entry_idx else {
            return;
        };

        self.open_commit_view(selected_entry_index, window, cx);
    }

    fn open_commit_view(
        &mut self,
        entry_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(commit_entry) = self.graph_data.commits.get(entry_index) else {
            return;
        };

        let Some(repository) = self.get_repository(cx) else {
            return;
        };

        let commit_view_options = CommitViewOptions {
            reveal_file: match &self.log_source {
                LogSource::Path(path) => Some(path.clone()),
                _ => None,
            },
            stash: self.stash_at(entry_index, cx).map(|stash| stash.index),
            ..Default::default()
        };

        CommitView::open(
            commit_entry.data.sha.to_string(),
            repository.downgrade(),
            self.workspace.clone(),
            commit_view_options,
            window,
            cx,
        );
    }

    /// The stash the row at `index` shows, if it is one.
    fn stash_at(&self, index: usize, cx: &App) -> Option<StashEntry> {
        let sha = self.graph_data.commits.get(index)?.data.sha;
        self.get_repository(cx)?
            .read(cx)
            .cached_stash()
            .entries
            .iter()
            .find(|stash| stash.oid == sha)
            .cloned()
    }

    fn stashes_by_commit(&self, cx: &App) -> HashMap<Oid, StashEntry> {
        let Some(repository) = self.get_repository(cx) else {
            return HashMap::default();
        };
        repository
            .read(cx)
            .cached_stash()
            .entries
            .iter()
            .map(|stash| (stash.oid, stash.clone()))
            .collect()
    }

    fn deploy_stash_context_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        stash: StashEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let git_graph = cx.entity();
        let stash_index = stash.index;
        let context_menu = ContextMenu::build(window, cx, move |menu, window, _| {
            menu.header(format!("stash@{{{stash_index}}}"))
                .entry(
                    "Open Stash",
                    None,
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.open_commit_view(index, window, cx);
                    }),
                )
                .separator()
                .entry(
                    "Apply Stash",
                    None,
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.run_stash_action(stash_index, StashAction::Apply, window, cx);
                    }),
                )
                .entry(
                    "Pop Stash",
                    None,
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.run_stash_action(stash_index, StashAction::Pop, window, cx);
                    }),
                )
                .entry(
                    "Drop Stash",
                    None,
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.confirm_then(
                            format!("Drop stash@{{{stash_index}}}?"),
                            "The stashed changes are deleted.",
                            "Drop",
                            window,
                            cx,
                            move |this, window, cx| {
                                this.run_stash_action(stash_index, StashAction::Drop, window, cx);
                            },
                        );
                    }),
                )
                .separator()
                .entry(
                    "Copy SHA",
                    None,
                    window.handler_for(&git_graph, move |this, _window, cx| {
                        this.copy_commit_sha(index, cx);
                    }),
                )
        });
        self.set_context_menu(context_menu, position, Some(index), window, cx);
    }

    fn run_stash_action(
        &mut self,
        stash_index: usize,
        action: StashAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let verb = match action {
            StashAction::Apply => "apply",
            StashAction::Pop => "pop",
            StashAction::Drop => "drop",
        };
        let label = format!("git stash {verb} stash@{{{stash_index}}}").into();
        let key = HISTORY_GIT_ACTION.to_string();
        let Some(overlay_id) = self.begin_git_action(key.clone(), label, RefOverlay::default(), cx)
        else {
            return;
        };
        let task = match action {
            StashAction::Apply => {
                repository.update(cx, |repo, cx| repo.stash_apply(Some(stash_index), cx))
            }
            StashAction::Pop => {
                repository.update(cx, |repo, cx| repo.stash_pop(Some(stash_index), cx))
            }
            StashAction::Drop => {
                let receiver =
                    repository.update(cx, |repo, cx| repo.stash_drop(Some(stash_index), cx));
                cx.background_spawn(async move { receiver.await? })
            }
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.end_git_action(&key, overlay_id, result, cx);
            })
            .ok();
        })
        .detach();
    }

    fn copy_commit_sha(&mut self, entry_index: usize, cx: &mut Context<Self>) {
        let Some(commit) = self.graph_data.commits.get(entry_index) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(commit.data.sha.to_string()));
    }

    fn copy_selected_commit_sha(
        &mut self,
        _: &CopyCommitSha,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selected_entry_index) = self.selected_entry_idx else {
            return;
        };
        self.copy_commit_sha(selected_entry_index, cx);
    }

    fn copy_commit_tag(&mut self, entry_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.graph_data.commits.get(entry_index) else {
            return;
        };

        let tag_names = commit
            .data
            .tag_names()
            .into_iter()
            .map(|tag_name| SharedString::from(tag_name.to_string()))
            .collect::<Vec<_>>();

        match tag_names.as_slice() {
            [] => {}
            [tag_name] => cx.write_to_clipboard(ClipboardItem::new_string(tag_name.to_string())),
            _ => {
                self.workspace
                    .update(cx, |workspace, cx| {
                        workspace.toggle_modal(window, cx, |window, cx| {
                            CommitTagPicker::new(tag_names, window, cx)
                        });
                    })
                    .ok();
            }
        }
    }

    fn copy_selected_commit_tag(
        &mut self,
        _: &CopyCommitTag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selected_entry_index) = self.selected_entry_idx else {
            return;
        };
        self.copy_commit_tag(selected_entry_index, window, cx);
    }

    fn schedule_git_task(
        &mut self,
        task_source_kind: TaskSourceKind,
        resolved_task: ResolvedTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.schedule_resolved_task(
                    task_source_kind,
                    resolved_task,
                    false,
                    window,
                    cx,
                );
            })
            .ok();
    }

    fn deploy_ref_context_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(commit) = self.graph_data.commits.get(index) else {
            return;
        };

        let ref_entry = self.ref_menu_entry(commit.data.sha, &name, cx);
        let git_operations =
            self.git_operation_menu_entries(index, Self::ref_name_from_decoration(&name), cx);
        let ref_management = self.ref_management_menu_entries(&name, cx);
        let merged_remote_management =
            Self::ref_badges(&commit.data.ref_names, &self.known_remotes(cx))
                .into_iter()
                .find(|badge| badge.decoration == name)
                .map(|badge| {
                    badge
                        .merged_remote_refs()
                        .filter_map(|remote_ref| {
                            let entries = self.ref_management_menu_entries(&remote_ref, cx)?;
                            Some((remote_ref, entries))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
        let git_graph = cx.entity();
        let context_menu = ContextMenu::build(window, cx, move |menu, window, _| {
            menu.header(format!("Ref {name}"))
                .map(|menu| match ref_management {
                    Some(add_entries) => add_entries(menu, window).separator(),
                    None => menu,
                })
                .map(|mut menu| {
                    for (remote_ref, add_entries) in merged_remote_management {
                        menu = add_entries(menu.header(format!("Ref {remote_ref}")), window)
                            .separator();
                    }
                    menu
                })
                .map(|menu| match git_operations {
                    Some(add_entries) => add_entries(menu, window).separator(),
                    None => menu,
                })
                .map(|menu| ref_entry.add_entries(menu, &git_graph, window))
        });

        self.set_context_menu(context_menu, position, Some(index), window, cx);
    }

    /// Builds a context menu listing the refs that aren't shown inline in the
    /// gutter. Each ref is a submenu exposing that ref's actions, so users can
    /// still act on refs hidden behind the "+N" badge.
    fn deploy_hidden_refs_context_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        hidden_refs: Vec<RefBadge>,
        hidden_worktrees: Vec<GraphWorktree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(commit) = self.graph_data.commits.get(index) else {
            return;
        };

        let ref_entries = hidden_refs
            .into_iter()
            .map(|badge| {
                (
                    self.ref_menu_entry(commit.data.sha, &badge.decoration, cx),
                    badge.label(),
                )
            })
            .collect::<Vec<_>>();

        let git_graph = cx.entity();
        let context_menu = ContextMenu::build(window, cx, move |mut menu, _window, _| {
            if !ref_entries.is_empty() {
                menu = menu.header("Refs");
            }
            for (ref_entry, label) in ref_entries {
                let git_graph = git_graph.clone();
                menu = menu.submenu(label, move |submenu, window, _cx| {
                    ref_entry.clone().add_entries(submenu, &git_graph, window)
                });
            }
            if !hidden_worktrees.is_empty() {
                menu = menu.header("Worktrees");
            }
            for worktree in hidden_worktrees {
                let git_graph = git_graph.clone();
                menu = menu.submenu(worktree.name.clone(), move |submenu, window, _cx| {
                    Self::add_worktree_entries(submenu, worktree.clone(), &git_graph, window)
                });
            }
            menu
        });

        self.set_context_menu(context_menu, position, Some(index), window, cx);
    }

    /// Resolves the data needed to populate a single ref's context-menu entries
    /// (its short name and any custom git command tasks). Kept separate so the
    /// same entries can be rendered both as a standalone menu and as a submenu.
    fn ref_menu_entry(&self, sha: Oid, name: &SharedString, cx: &App) -> RefMenuEntry {
        let ref_name = Self::ref_name_from_decoration(name);
        let repository = self
            .get_repository(cx)
            .map(|repository| repository.downgrade());
        let git_tasks = git_context_menu_tasks(
            git_task_context(&repository, sha, ref_name.as_deref(), cx),
            &self.workspace,
            cx,
        );
        RefMenuEntry {
            ref_name,
            git_tasks,
        }
    }

    fn deploy_entry_context_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        ref_name: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let right_clicked_inside_selection = self.selected_rows().contains(index);
        if right_clicked_inside_selection && self.selected_commit_count() > 1 {
            self.deploy_multi_selection_context_menu(position, index, window, cx);
            return;
        }
        if let Some(stash) = self.stash_at(index, cx) {
            self.deploy_stash_context_menu(position, index, stash, window, cx);
            return;
        }

        let git_operations = self.git_operation_menu_entries(index, ref_name.clone(), cx);
        let branch_deletions = self.branch_deletions_at(index, cx);
        let commit_worktrees = self
            .graph_data
            .commits
            .get(index)
            .and_then(|commit| self.worktrees_by_commit(cx).remove(&commit.data.sha))
            .unwrap_or_default();
        let extra_entries: Option<CommitMenuEntries> = if branch_deletions.is_empty()
            && commit_worktrees.is_empty()
        {
            git_operations
        } else {
            let git_graph = cx.entity();
            Some(Box::new(move |menu: ContextMenu, window: &mut Window| {
                let mut menu = match git_operations {
                    Some(add_entries) => add_entries(menu, window).separator(),
                    None => menu,
                };
                for deletion in branch_deletions {
                    menu =
                        Self::add_branch_deletion_entries(menu, deletion, true, &git_graph, window);
                }
                for worktree in commit_worktrees {
                    menu =
                        Self::add_worktree_removal_entry(menu, worktree, true, &git_graph, window);
                }
                menu
            }))
        };
        let Some(commit) = self.graph_data.commits.get(index) else {
            return;
        };
        let repository = self
            .get_repository(cx)
            .map(|repository| repository.downgrade());
        let context_menu = commit_context_menu(
            CommitContextMenuData {
                sha: commit.data.sha,
                tag_names: commit
                    .data
                    .tag_names()
                    .into_iter()
                    .map(|tag_name| SharedString::from(tag_name.to_string()))
                    .collect(),
                extra_entries,
            },
            CommitContextMenuSource::GitGraph,
            ref_name,
            self.focus_handle.clone(),
            repository,
            self.workspace.clone(),
            window,
            cx,
        );
        self.set_context_menu(context_menu, position, Some(index), window, cx);
    }

    fn set_context_menu(
        &mut self,
        context_menu: Entity<ContextMenu>,
        position: Point<Pixels>,
        target_entry_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&context_menu.focus_handle(cx), cx);

        let subscription = cx.subscribe_in(
            &context_menu,
            window,
            |this, _, _: &DismissEvent, window, cx| {
                if this.context_menu.as_ref().is_some_and(|context_menu| {
                    context_menu
                        .menu
                        .focus_handle(cx)
                        .contains_focused(window, cx)
                }) {
                    cx.focus_self(window);
                }
                this.context_menu.take();
                cx.notify();
            },
        );
        self.context_menu = Some(GitGraphContextMenu {
            menu: context_menu,
            position,
            target_entry_index,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn toggle_column_visibility(&mut self, col_idx: usize, cx: &mut Context<Self>) {
        if let Some(slot) = self.column_visibility.as_mut_slice().get_mut(col_idx) {
            *slot = !*slot;
            self.persist_column_visibility(cx);
            // Column visibility is also persisted per item, so schedule a workspace serialization.
            cx.emit(ItemEvent::Edit);
        }
    }

    fn deploy_header_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_path_history = matches!(self.log_source, LogSource::Path(_));
        let columns: &[&str] = if is_path_history {
            &["Description", "Date", "Author", "Commit"]
        } else {
            &["Refs", "Graph", "Description", "Date", "Author", "Commit"]
        };

        let filter = self.column_visibility.clone();
        let visible_count = filter
            .as_slice()
            .iter()
            .filter(|filtered| !**filtered)
            .count();

        let focus_handle = self.focus_handle.clone();
        let git_graph = cx.entity();
        let context_menu = ContextMenu::build(window, cx, |mut context_menu, _window, _cx| {
            context_menu = context_menu.context(focus_handle).header("Columns");
            for (col_idx, label) in columns.iter().enumerate() {
                let is_visible = !filter.get(col_idx).copied().unwrap_or(false);
                // Disable hiding the last remaining visible column.
                let can_toggle = !is_visible || visible_count > 1;
                let git_graph = git_graph.clone();
                context_menu = context_menu.toggleable_entry_disabled_when(
                    label.to_string(),
                    is_visible,
                    !can_toggle,
                    IconPosition::End,
                    None,
                    move |_window, cx| {
                        git_graph.update(cx, |this, cx| {
                            this.toggle_column_visibility(col_idx, cx);
                            cx.notify();
                        });
                    },
                );
            }
            context_menu
        });

        self.set_context_menu(context_menu, position, None, window, cx);
    }

    fn render_search_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let color = cx.theme().colors();
        let query_focus_handle = self
            .search_state
            .editor
            .focus_handle(cx)
            .tab_index(1)
            .tab_stop(true);

        h_flex()
            .key_context("GitGraphSearchBar")
            .tab_index(1)
            .tab_group()
            .tab_stop(false)
            .w_full()
            .p_1p5()
            .gap_1p5()
            .border_b_1()
            .border_color(color.border_variant)
            .child(
                h_flex()
                    .h_8()
                    .flex_1()
                    .min_w_0()
                    .px_1p5()
                    .gap_1()
                    .track_focus(&query_focus_handle)
                    .border_1()
                    .border_color(color.border_variant)
                    .rounded_md()
                    .bg(color.toolbar_background)
                    .on_action(cx.listener(Self::confirm_search))
                    .child(self.search_state.editor.clone())
                    .child({
                        let focus_handle = query_focus_handle.clone();
                        IconButton::new("git-graph-search-case-sensitive", IconName::CaseSensitive)
                            .shape(ui::IconButtonShape::Square)
                            .toggle_state(self.search_state.case_sensitive)
                            .on_click({
                                let focus_handle = query_focus_handle.clone();
                                move |_, window, cx| {
                                    if !focus_handle.is_focused(window) {
                                        window.focus(&focus_handle, cx);
                                    }
                                    window.dispatch_action(ToggleCaseSensitive.boxed_clone(), cx);
                                }
                            })
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action_in(
                                    "Match Case Sensitivity",
                                    &ToggleCaseSensitive,
                                    &focus_handle,
                                    cx,
                                )
                            })
                    }),
            )
            .child(
                h_flex()
                    .min_w_64()
                    .gap_1()
                    .child({
                        let focus_handle = self.focus_handle.clone();
                        IconButton::new("git-graph-search-prev", IconName::ChevronLeft)
                            .shape(ui::IconButtonShape::Square)
                            .icon_size(IconSize::Small)
                            .tooltip(move |_, cx| {
                                Tooltip::for_action_in(
                                    "Select Previous Match",
                                    &SelectPreviousMatch,
                                    &focus_handle,
                                    cx,
                                )
                            })
                            .map(|this| {
                                if self.search_state.matches.is_empty() {
                                    this.disabled(true)
                                } else {
                                    this.disabled(false).on_click(cx.listener(|this, _, _, cx| {
                                        this.select_previous_match(cx);
                                    }))
                                }
                            })
                    })
                    .child({
                        let focus_handle = self.focus_handle.clone();
                        IconButton::new("git-graph-search-next", IconName::ChevronRight)
                            .shape(ui::IconButtonShape::Square)
                            .icon_size(IconSize::Small)
                            .tooltip(move |_, cx| {
                                Tooltip::for_action_in(
                                    "Select Next Match",
                                    &SelectNextMatch,
                                    &focus_handle,
                                    cx,
                                )
                            })
                            .map(|this| {
                                if self.search_state.matches.is_empty() {
                                    this.disabled(true)
                                } else {
                                    this.disabled(false).on_click(cx.listener(|this, _, _, cx| {
                                        this.select_next_match(cx);
                                    }))
                                }
                            })
                    })
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Label::new(format!(
                                    "{}/{}",
                                    self.search_state
                                        .selected_index
                                        .map(|index| index + 1)
                                        .unwrap_or(0),
                                    self.search_state.matches.len()
                                ))
                                .size(LabelSize::Small)
                                .when(self.search_state.matches.is_empty(), |this| {
                                    this.color(Color::Disabled)
                                }),
                            )
                            .when(
                                matches!(
                                    &self.search_state.state,
                                    QueryState::Confirmed((_, task)) if !task.is_ready()
                                ),
                                |this| {
                                    this.child(
                                        Icon::new(IconName::ArrowCircle)
                                            .color(Color::Accent)
                                            .size(IconSize::Small)
                                            .with_rotate_animation(2)
                                            .into_any_element(),
                                    )
                                },
                            ),
                    ),
            )
            .children(self.render_repository_filter(cx))
            .children(self.render_branch_filter(cx))
            .child(self.render_remote_buttons(cx))
    }

    fn set_log_source(&mut self, log_source: LogSource, cx: &mut Context<Self>) {
        if self.log_source == log_source {
            return;
        }
        self.log_source = log_source;
        self.graph_data.uncommitted_rows = self.wanted_uncommitted_rows(cx);
        self.pending_select_sha = None;
        // The selection is kept as row indices, which mean other commits once
        // the graph is reloaded for a different source.
        self.clear_selection();
        cx.emit(ItemEvent::Edit);
        cx.notify();
        self.invalidate_state(cx);
        self.fetch_initial_graph_data(cx);
        self.remember_selection(cx);
    }

    /// Saves the repository and branch shown, so the project's graph comes back to them when it
    /// is opened again, including after a restart. File history and a single commit's history are
    /// not what the project's graph is left on, so they are not remembered.
    fn remember_selection(&self, cx: &mut Context<Self>) {
        let branch = match &self.log_source {
            LogSource::All => None,
            LogSource::Branch(branch) => Some(branch.to_string()),
            LogSource::Sha(_) | LogSource::Path(_) => return,
        };
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let path = repository.read(cx).work_directory_abs_path.to_path_buf();
        // Re-read before writing: graphs in other windows remember their own repositories in
        // the same entry.
        let mut selection = read_last_graph_selection(cx);
        selection
            .repositories
            .retain(|remembered| remembered.path != path);
        selection
            .repositories
            .insert(0, RememberedRepository { path, branch });
        selection.repositories.truncate(LAST_SELECTION_LIMIT);
        let Some(json) = serde_json::to_string(&selection).log_err() else {
            return;
        };
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            kvp.write_kvp(LAST_SELECTION_KEY.to_string(), json)
                .await
                .log_err()
        })
        .detach();
    }

    /// Points the graph at another repository of the project, showing all of
    /// its branches: a branch filter or commit sha names something in the
    /// previous repository.
    fn select_repository(&mut self, repo_id: RepositoryId, cx: &mut Context<Self>) {
        self.pending_worktree_selection = None;
        if repo_id == self.repo_id {
            return;
        }
        self.set_repo_id(repo_id, cx);
        if self.repo_id != repo_id {
            return;
        }
        self.log_source = LogSource::All;
        self.graph_data.uncommitted_rows = self.wanted_uncommitted_rows(cx);
        self.pending_select_sha = None;
        self.clear_selection();
        cx.emit(ItemEvent::Edit);
        cx.notify();
        self.invalidate_state(cx);
        self.fetch_initial_graph_data(cx);
        self.remember_selection(cx);
    }

    /// A dropdown that switches the graph between the project's repositories
    /// and their linked worktrees, shown only when there is more than one to
    /// pick from. File history belongs to the repository containing the file,
    /// so it gets no dropdown.
    fn render_repository_filter(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if matches!(self.log_source, LogSource::Path(_)) {
            return None;
        }
        if self.repository_menu_entries(cx).len() < 2 {
            return None;
        }
        let label = self
            .git_store
            .read(cx)
            .repositories()
            .get(&self.repo_id)
            .map(|repository| repository.read(cx).display_name())
            .unwrap_or_else(|| "Repository".into());
        let git_graph = cx.weak_entity();

        Some(
            PopoverMenu::new("git-graph-repository-filter")
                .trigger_with_tooltip(
                    Button::new("git-graph-repository-filter-button", label)
                        .start_icon(
                            Icon::new(IconName::FileGit)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .label_size(LabelSize::Small),
                    Tooltip::text(
                        "Show the history of another repository or worktree in the project",
                    ),
                )
                .anchor(Anchor::TopRight)
                .menu(move |window, cx| {
                    let entries = git_graph.upgrade()?.read(cx).repository_menu_entries(cx);
                    let git_graph = git_graph.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        for entry in &entries {
                            let git_graph = git_graph.clone();
                            let target = entry.target.clone();
                            let mut item = ContextMenuEntry::new(entry.label.clone())
                                .toggleable(IconPosition::Start, entry.is_selected)
                                .handler(move |_: &mut Window, cx: &mut App| {
                                    git_graph
                                        .update(cx, |this, cx| {
                                            this.select_repository_menu_target(target.clone(), cx);
                                        })
                                        .log_err();
                                });
                            if entry.is_worktree {
                                item = item
                                    .icon(IconName::GitWorktree)
                                    .icon_color(Color::Muted)
                                    .icon_position(IconPosition::Start);
                            }
                            menu = menu.item(item);
                        }
                        menu
                    }))
                })
                .into_any_element(),
        )
    }

    /// The repository menu: the project's repositories by path, each followed
    /// by its linked worktrees whose folders still exist. A worktree the
    /// project has a repository for, such as one picked before, is listed
    /// under its main checkout rather than on its own.
    fn repository_menu_entries(&self, cx: &App) -> Vec<RepositoryMenuEntry> {
        struct Listed {
            id: RepositoryId,
            name: SharedString,
            work_directory: Arc<Path>,
            common_dir: Arc<Path>,
            is_linked: bool,
        }

        let git_store = self.git_store.read(cx);
        let mut repositories = git_store
            .repositories()
            .iter()
            .map(|(repo_id, repository)| {
                let repository = repository.read(cx);
                Listed {
                    id: *repo_id,
                    name: repository.display_name(),
                    work_directory: repository.work_directory_abs_path.clone(),
                    common_dir: repository.common_dir_abs_path.clone(),
                    is_linked: repository.is_linked_worktree(),
                }
            })
            .collect::<Vec<_>>();
        repositories.sort_by(|left, right| left.work_directory.cmp(&right.work_directory));
        let selected_path = self.repo_work_directory.clone();
        let repository_at = |path: &Path| {
            repositories
                .iter()
                .find(|listed| listed.work_directory.as_ref() == path)
                .map(|listed| listed.id)
        };

        let mut entries = Vec::new();
        for listed in &repositories {
            let listed_under_main = listed.is_linked
                && repositories
                    .iter()
                    .any(|other| !other.is_linked && other.common_dir == listed.common_dir);
            if listed_under_main {
                continue;
            }
            // Nested repositories often share a folder name (`frontend/app`,
            // `backend/app`), so those are told apart by their full path.
            let label = if repositories
                .iter()
                .filter(|other| other.name == listed.name)
                .count()
                > 1
            {
                SharedString::from(listed.work_directory.to_string_lossy().to_string())
            } else {
                listed.name.clone()
            };
            entries.push(RepositoryMenuEntry {
                target: RepositoryMenuTarget::Repository(listed.id),
                label,
                is_worktree: false,
                is_selected: listed.id == self.repo_id,
            });

            let Some(repository) = git_store.repositories().get(&listed.id) else {
                continue;
            };
            let repository = repository.read(cx);
            let name_anchor_path = repository.main_worktree_abs_path();
            let mut worktrees = repository
                .linked_worktrees()
                .iter()
                .filter(|worktree| {
                    !worktree.is_bare
                        && worktree.path.as_path() != listed.work_directory.as_ref()
                        && !self
                            .worktree_probes
                            .get(&worktree.path)
                            .is_some_and(|probe| probe.missing)
                })
                .collect::<Vec<_>>();
            worktrees.sort_by(|left, right| left.path.cmp(&right.path));
            for worktree in worktrees {
                let target = match repository_at(&worktree.path) {
                    Some(repo_id) => RepositoryMenuTarget::Repository(repo_id),
                    None => RepositoryMenuTarget::Worktree(worktree.path.clone()),
                };
                entries.push(RepositoryMenuEntry {
                    target,
                    label: worktree_label(worktree, name_anchor_path, repository.path_style),
                    is_worktree: true,
                    is_selected: selected_path
                        .as_ref()
                        .is_some_and(|selected| selected.as_ref() == worktree.path.as_path()),
                });
            }
        }
        entries
    }

    fn select_repository_menu_target(
        &mut self,
        target: RepositoryMenuTarget,
        cx: &mut Context<Self>,
    ) {
        match target {
            RepositoryMenuTarget::Repository(repo_id) => self.select_repository(repo_id, cx),
            RepositoryMenuTarget::Worktree(path) => self.select_worktree(path, cx),
        }
    }

    fn repository_at(&self, path: &Path, cx: &App) -> Option<RepositoryId> {
        self.git_store
            .read(cx)
            .repositories()
            .iter()
            .find(|(_, repository)| repository.read(cx).work_directory_abs_path.as_ref() == path)
            .map(|(repo_id, _)| *repo_id)
    }

    /// Points the graph at a linked worktree, opening it in the project first
    /// when the git store has no repository for it.
    fn select_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(repo_id) = self.repository_at(&path, cx) {
            self.select_repository(repo_id, cx);
            return;
        }
        self.pending_worktree_selection = Some(path.clone());
        self.open_worktree(path, cx);
    }

    fn follow_pending_worktree_selection(&mut self, cx: &mut Context<Self>) {
        let Some(repo_id) = self
            .pending_worktree_selection
            .as_ref()
            .and_then(|path| self.repository_at(path, cx))
        else {
            return;
        };
        self.select_repository(repo_id, cx);
    }

    /// Adds the linked worktree at `path` to the project as an invisible
    /// worktree that still tracks git. Scanning it gives the git store a
    /// repository for it, with the same staging, commits and file watching as
    /// the project's own; invisible worktrees are not listed in the project
    /// panel, searched, or subject to the trust prompt.
    fn open_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.opened_worktrees.contains_key(&path) || self.opening_worktrees.contains_key(&path) {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        // A worktree rooted at the path is reused. One that merely contains it,
        // like the main checkout for a worktree under `.claude/worktrees`, is not:
        // the git store only gives the nested checkout a repository of its own
        // when it is the root of a worktree.
        let existing = project
            .read(cx)
            .find_worktree(&path, cx)
            .filter(|(_, relative_path)| relative_path.is_empty())
            .map(|(worktree, _)| worktree);
        if let Some(worktree) = existing {
            self.opened_worktrees.insert(path, worktree);
            return;
        }
        let roots = cx.default_global::<project::GitTrackedInvisibleRoots>();
        if !roots.0.contains(&path) {
            roots.0.push(path.clone());
        }
        let create = project.update(cx, |project, cx| project.create_worktree(&path, false, cx));
        let task = cx.spawn({
            let path = path.clone();
            async move |this, cx| {
                let result = create.await;
                this.update(cx, |this, cx| {
                    this.opening_worktrees.remove(&path);
                    match result {
                        Ok(worktree) => {
                            this.opened_worktrees.insert(path, worktree);
                            this.follow_pending_worktree_selection(cx);
                        }
                        Err(error) => {
                            if this.pending_worktree_selection.as_ref() == Some(&path) {
                                this.pending_worktree_selection = None;
                            }
                            let action = format!("Open worktree {}", path.display());
                            match this.workspace.upgrade() {
                                Some(workspace) => show_error_toast(workspace, action, error, cx),
                                None => log::error!("{action} failed: {error:#}"),
                            }
                        }
                    }
                    cx.notify();
                })
                .log_err();
            }
        });
        self.opening_worktrees.insert(path, task.shared());
    }

    /// Probes the repository's other worktrees in the background: whether
    /// their folders exist and, for up to `MAX_WORKTREE_ROWS` the git store
    /// has no repository for, how many files `git status` lists, four at a
    /// time. Only a local repository's folders can be looked at.
    fn refresh_worktree_probes(&mut self, cx: &mut Context<Self>) {
        if !self.git_store.read(cx).is_local() {
            return;
        }
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let mut worktrees = repository
            .read(cx)
            .linked_worktrees()
            .iter()
            .filter(|worktree| !worktree.is_bare)
            .map(|worktree| worktree.path.clone())
            .collect::<Vec<_>>();
        worktrees.sort();
        let worktrees = worktrees
            .into_iter()
            .map(|path| {
                let has_repository = self.repository_at(&path, cx).is_some();
                (path, has_repository)
            })
            .collect::<Vec<_>>();
        let git_binary_path = repository.read(cx).git_binary_path(cx);
        let workspace = self.workspace.clone();
        self.last_worktree_probe = Some(Instant::now());
        self._worktree_probe_task = Some(cx.spawn(async move |this, cx| {
            // The graph is created inside a workspace update, so the workspace
            // can only be read once that update is over.
            let Ok(fs) = workspace.read_with(cx, |workspace, cx| {
                workspace.project().read(cx).fs().clone()
            }) else {
                return;
            };
            let git_binary_path = git_binary_path.await;
            let mut statuses_left = MAX_WORKTREE_ROWS;
            let probes = worktrees.into_iter().map(|(path, has_repository)| {
                let read_status = !has_repository && statuses_left > 0;
                if read_status {
                    statuses_left -= 1;
                }
                let fs = fs.clone();
                let git_binary_path = git_binary_path.clone();
                async move {
                    if !fs.is_dir(&path).await {
                        let probe = WorktreeProbe {
                            missing: true,
                            changed_files: 0,
                        };
                        return (path, probe);
                    }
                    let changed_files = if read_status {
                        changed_file_count(fs.as_ref(), &path, git_binary_path.as_deref())
                            .await
                            .with_context(|| format!("reading the status of {}", path.display()))
                            .log_err()
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    let probe = WorktreeProbe {
                        missing: false,
                        changed_files,
                    };
                    (path, probe)
                }
            });
            let probes = futures::stream::iter(probes)
                .buffer_unordered(4)
                .collect::<Vec<_>>()
                .await;
            this.update(cx, |this, cx| {
                this.worktree_probes = probes.into_iter().collect();
                this.sync_uncommitted_row(cx);
                cx.notify();
            })
            .log_err();
        }));
    }

    /// A dropdown that narrows the graph to one branch's history. File history
    /// keeps its own source, so it gets no dropdown.
    fn render_branch_filter(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if matches!(self.log_source, LogSource::Path(_)) {
            return None;
        }
        let repository = self.get_repository(cx)?.downgrade();
        let selected_branch = match &self.log_source {
            LogSource::Branch(branch) => Some(branch.clone()),
            _ => None,
        };
        let label: SharedString = match &self.log_source {
            LogSource::All => "All Branches".into(),
            LogSource::Branch(branch) => branch.clone(),
            LogSource::Sha(sha) => sha.display_short().into(),
            LogSource::Path(_) => return None,
        };
        let git_graph = cx.weak_entity();

        Some(
            PopoverMenu::new("git-graph-branch-filter")
                .trigger_with_tooltip(
                    Button::new("git-graph-branch-filter-button", label)
                        .start_icon(
                            Icon::new(IconName::GitBranch)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .label_size(LabelSize::Small),
                    Tooltip::text("Show the history of one branch"),
                )
                .anchor(Anchor::TopRight)
                .menu(move |window, cx| {
                    let git_graph = git_graph.clone();
                    // Listed only when the menu opens: the button is rendered
                    // with the graph, on every hover and scroll.
                    let repository = repository.upgrade()?;
                    let repository = repository.read(cx);
                    let mut branch_names = repository
                        .branch_list
                        .iter()
                        .filter(|branch| !branch.is_remote())
                        .map(|branch| SharedString::from(branch.name().to_string()))
                        .collect::<Vec<_>>();
                    branch_names.sort();
                    let current_branch = repository
                        .branch
                        .as_ref()
                        .map(|branch| SharedString::from(branch.name().to_string()));
                    let selected_branch = selected_branch.clone();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        let select = |log_source: LogSource| {
                            let git_graph = git_graph.clone();
                            move |_: &mut Window, cx: &mut App| {
                                git_graph
                                    .update(cx, |this, cx| {
                                        this.set_log_source(log_source.clone(), cx);
                                    })
                                    .log_err();
                            }
                        };
                        menu = menu.toggleable_entry(
                            "All Branches",
                            selected_branch.is_none(),
                            IconPosition::Start,
                            None,
                            select(LogSource::All),
                        );
                        if !branch_names.is_empty() {
                            menu = menu.separator();
                        }
                        for branch in &branch_names {
                            let label = if current_branch.as_ref() == Some(branch) {
                                format!("{branch} (current)")
                            } else {
                                branch.to_string()
                            };
                            menu = menu.toggleable_entry(
                                label,
                                selected_branch.as_ref() == Some(branch),
                                IconPosition::Start,
                                None,
                                select(LogSource::Branch(branch.clone())),
                            );
                        }
                        menu
                    }))
                })
                .into_any_element(),
        )
    }

    /// Turns Zed's background fetch (`git.auto_fetch`) on or off in the user's settings,
    /// the same fetch the git panel's setting controls.
    fn toggle_auto_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let fs = workspace.read(cx).app_state().fs.clone();
        let enabled = !ProjectSettings::get_global(cx).git.auto_fetch.enabled;
        cx.update_global::<settings::SettingsStore, _>(|store, _cx| {
            store.update_settings_file(fs, move |settings, _cx| {
                settings
                    .git
                    .get_or_insert_default()
                    .auto_fetch
                    .get_or_insert_default()
                    .enabled = Some(enabled);
            });
        });
    }

    /// Fetch, pull and push buttons. They dispatch the workspace's git actions so
    /// they share the git panel's remote picker, progress state and output
    /// toasts, which is also why they act on the active repository and are
    /// disabled while that is not the repository this graph shows.
    fn render_remote_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let repository = self.get_repository(cx);
        let branch = repository
            .as_ref()
            .and_then(|repository| repository.read(cx).branch.clone());
        let (ahead, behind) = branch
            .as_ref()
            .and_then(|branch| branch.upstream.as_ref()?.tracking.status())
            .map_or((0, 0), |status| (status.ahead, status.behind));
        // The git panel pushes such a branch with `--set-upstream`, the same
        // condition it uses to pick that option.
        let publishes = branch.as_ref().is_some_and(|branch| {
            branch
                .upstream
                .as_ref()
                .is_none_or(|upstream| matches!(upstream.tracking, UpstreamTracking::Gone))
        });

        // `git::Fetch`, `git::Pull` and `git::Push` act on the active
        // repository, so the buttons hand this graph's repository to the git
        // panel, which still picks the remote, asks for credentials and
        // reports the result.
        let remote_button = |id: &'static str,
                             label: String,
                             icon: IconName,
                             tooltip: &'static str,
                             operation: fn(
            &mut GitPanel,
            Entity<Repository>,
            &mut Window,
            &mut Context<GitPanel>,
        )| {
            let repository = repository.clone();
            let workspace = self.workspace.clone();
            Button::new(id, label)
                .start_icon(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                .label_size(LabelSize::Small)
                .disabled(repository.is_none())
                .tooltip(Tooltip::text(tooltip))
                .on_click(move |_, window, cx| {
                    with_git_panel(&workspace, repository.clone(), window, cx, operation);
                })
        };

        let auto_fetch = ProjectSettings::get_global(cx).git.auto_fetch;
        h_flex()
            .flex_shrink_0()
            .gap_0p5()
            .child(
                IconButton::new("git-graph-auto-fetch", IconName::Clock)
                    .icon_size(IconSize::Small)
                    .toggle_state(auto_fetch.enabled)
                    .tooltip(Tooltip::text(if auto_fetch.enabled {
                        format!(
                            "Auto-fetch is on: the branches' remotes are fetched every {} seconds",
                            auto_fetch.interval_secs
                        )
                    } else {
                        "Fetch the branches' remotes in the background (git.auto_fetch)".to_string()
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_auto_fetch(cx);
                    })),
            )
            .child(
                IconButton::new("git-graph-remotes", IconName::Server)
                    .icon_size(IconSize::Small)
                    .disabled(repository.is_none())
                    .tooltip(Tooltip::text(
                        "Manage remotes: add, rename, remove or change a URL",
                    ))
                    .on_click({
                        let repository = repository.clone();
                        let workspace = self.workspace.clone();
                        move |_, window, cx| {
                            let Some(repository) = repository.clone() else {
                                return;
                            };
                            workspace
                                .update(cx, |workspace, cx| {
                                    workspace.toggle_modal(window, cx, |window, cx| {
                                        crate::remotes_modal::RemotesModal::new(
                                            repository, window, cx,
                                        )
                                    });
                                })
                                .log_err();
                        }
                    }),
            )
            .child(remote_button(
                "git-graph-fetch",
                "Fetch".to_string(),
                IconName::ArrowCircle,
                "Fetch from all remotes",
                |panel, repository, window, cx| {
                    panel.fetch_repository(repository, true, window, cx)
                },
            ))
            .child(remote_button(
                "git-graph-pull",
                if behind > 0 {
                    format!("Pull {behind}")
                } else {
                    "Pull".to_string()
                },
                IconName::ArrowDown,
                "Pull",
                |panel, repository, window, cx| {
                    panel.pull_repository(repository, false, window, cx)
                },
            ))
            .child(remote_button(
                "git-graph-push",
                if publishes {
                    "Publish".to_string()
                } else if ahead > 0 {
                    format!("Push {ahead}")
                } else {
                    "Push".to_string()
                },
                IconName::ArrowUp,
                if publishes {
                    "Push the branch to a remote and track it there (git push --set-upstream)"
                } else {
                    "Push"
                },
                |panel, repository, window, cx| {
                    panel.push_repository(repository, false, false, window, cx)
                },
            ))
    }

    fn render_loading_spinner(&self, cx: &App) -> AnyElement {
        let rems = TextSize::Large.rems(cx);
        Icon::new(IconName::LoadCircle)
            .size(IconSize::Custom(rems))
            .color(Color::Accent)
            .with_rotate_animation(3)
            .into_any_element()
    }

    #[cfg(test)]
    fn uncommitted_entries(&self, cx: &App) -> Vec<StatusEntry> {
        self.uncommitted_changes(cx).collect()
    }

    /// Runs on every repository event and on every render of the uncommitted
    /// row, so callers count or test it rather than collecting every status.
    fn uncommitted_changes<'a>(&self, cx: &'a App) -> impl Iterator<Item = StatusEntry> + 'a {
        self.get_repository(cx)
            .into_iter()
            .flat_map(move |repository| {
                repository
                    .read(cx)
                    .cached_status()
                    .filter(|entry| entry.status.has_changes())
            })
    }

    fn is_uncommitted_row(&self, idx: usize) -> bool {
        idx < self.graph_data.uncommitted_row_count
    }

    /// The rows for uncommitted changes there should be, in order: the working
    /// tree the graph is open on, when it is dirty, then up to
    /// `MAX_WORKTREE_ROWS` other dirty worktrees by path. Only the
    /// all-branches graph gets them, because a single branch's history may not
    /// contain a working tree's HEAD, and the row would then have a line
    /// running to the bottom of the graph without ever reaching its parent.
    fn wanted_uncommitted_rows(&self, cx: &App) -> Vec<UncommittedRow> {
        if self.log_source != LogSource::All {
            return Vec::new();
        }
        let Some(repository) = self.get_repository(cx) else {
            return Vec::new();
        };
        let repository = repository.read(cx);
        let mut rows = Vec::new();
        if self.uncommitted_changes(cx).next().is_some()
            && let Some(head) = repository
                .head_commit
                .as_ref()
                .and_then(|head| head.sha.parse::<Oid>().ok())
        {
            rows.push(UncommittedRow {
                worktree: None,
                parent: Some(head),
            });
        }
        let loaded = repository.get_graph_data(self.log_source.clone(), self.log_order);
        let worktree_rows = self
            .other_worktrees(cx)
            .into_iter()
            .filter(|worktree| self.worktree_changed_file_count(&worktree.path, cx) > 0)
            .take(MAX_WORKTREE_ROWS)
            .map(|worktree| UncommittedRow {
                // A branch is in the graph's `--branches`, but a detached HEAD
                // is only there if a ref also reaches it.
                parent: worktree.sha.parse::<Oid>().ok().filter(|sha| {
                    worktree.ref_name.is_some()
                        || loaded.is_some_and(|data| data.commit_oid_to_index.contains_key(sha))
                }),
                worktree: Some(worktree.path.clone()),
            });
        rows.extend(worktree_rows);
        rows
    }

    /// The repository's worktrees other than the one the graph is open on,
    /// by path, without bare ones and ones whose folder is gone.
    fn other_worktrees<'a>(&self, cx: &'a App) -> Vec<&'a GitWorktree> {
        let Some(repository) = self.git_store.read(cx).repositories().get(&self.repo_id) else {
            return Vec::new();
        };
        let repository = repository.read(cx);
        let mut worktrees = repository
            .linked_worktrees()
            .iter()
            .filter(|worktree| {
                !worktree.is_bare
                    && worktree.path.as_path() != repository.work_directory_abs_path.as_ref()
                    && !self
                        .worktree_probes
                        .get(&worktree.path)
                        .is_some_and(|probe| probe.missing)
            })
            .collect::<Vec<_>>();
        worktrees.sort_by(|left, right| left.path.cmp(&right.path));
        worktrees
    }

    fn is_other_worktree_repository(&self, repo_id: RepositoryId, cx: &App) -> bool {
        let git_store = self.git_store.read(cx);
        let Some(updated) = git_store.repositories().get(&repo_id) else {
            return false;
        };
        let updated_path = updated.read(cx).work_directory_abs_path.clone();
        git_store
            .repositories()
            .get(&self.repo_id)
            .is_some_and(|repository| {
                repository
                    .read(cx)
                    .linked_worktrees()
                    .iter()
                    .any(|worktree| worktree.path.as_path() == updated_path.as_ref())
            })
    }

    fn repository_entity_at(&self, path: &Path, cx: &App) -> Option<Entity<Repository>> {
        let repo_id = self.repository_at(path, cx)?;
        self.git_store
            .read(cx)
            .repositories()
            .get(&repo_id)
            .cloned()
    }

    /// A worktree the git store has a repository for is counted from its live
    /// status, any other from the last probe. A repository just opened has no
    /// status until its first scan, so the probe counts until then: otherwise
    /// the row would drop out, taking the selection with it, and come back.
    fn worktree_changed_file_count(&self, path: &Path, cx: &App) -> usize {
        let probed = self
            .worktree_probes
            .get(path)
            .map_or(0, |probe| probe.changed_files);
        match self.repository_entity_at(path, cx) {
            Some(repository) => repository
                .read(cx)
                .cached_status()
                .filter(|entry| entry.status.has_changes())
                .count()
                .max(probed),
            None => probed,
        }
    }

    /// The repository of an uncommitted row: the graph's own, or the git
    /// store's repository for the worktree, which is `None` until the worktree
    /// has been opened.
    fn uncommitted_row_repository(
        &self,
        row: &UncommittedRow,
        cx: &App,
    ) -> Option<Entity<Repository>> {
        match &row.worktree {
            None => self.get_repository(cx),
            Some(path) => self.repository_entity_at(path, cx),
        }
    }

    /// The uncommitted row the detail panel shows, or `None` for the graph's
    /// own working tree, which it shows when nothing else is selected.
    fn panel_uncommitted_row(&self) -> Option<&UncommittedRow> {
        if !self.uncommitted_selected {
            return None;
        }
        self.graph_data
            .uncommitted_rows
            .get(self.selected_uncommitted_row)
            .filter(|row| row.worktree.is_some())
    }

    fn panel_repository(&self, cx: &App) -> Option<Entity<Repository>> {
        match self.panel_uncommitted_row() {
            Some(row) => self.uncommitted_row_repository(row, cx),
            None => self.get_repository(cx),
        }
    }

    /// "incapon-z1 (focus-z1)" for the worktree at `path`.
    fn worktree_row_label(&self, path: &Path, cx: &App) -> SharedString {
        let Some(repository) = self.get_repository(cx) else {
            return path.display().to_string().into();
        };
        let repository = repository.read(cx);
        repository
            .linked_worktrees()
            .iter()
            .find(|worktree| worktree.path.as_path() == path)
            .map(|worktree| {
                worktree_label(
                    worktree,
                    repository.main_worktree_abs_path(),
                    repository.path_style,
                )
            })
            .unwrap_or_else(|| path.display().to_string().into())
    }

    /// The chip an uncommitted row shows in the refs column, with whether it is
    /// the checked-out branch: that branch, with the check, on the graph's own
    /// row, and the worktree's name on another worktree's row.
    fn uncommitted_row_chip(&self, idx: usize, cx: &App) -> Option<(SharedString, bool)> {
        if !self.is_uncommitted_row(idx) {
            return None;
        }
        let row = self.graph_data.uncommitted_rows.get(idx)?;
        let repository = self.get_repository(cx)?;
        let repository = repository.read(cx);
        match &row.worktree {
            None => repository
                .branch
                .as_ref()
                .map(|branch| (SharedString::from(branch.name().to_string()), true)),
            Some(path) => repository
                .linked_worktrees()
                .iter()
                .find(|worktree| worktree.path.as_path() == path.as_path())
                .map(|worktree| {
                    let label = worktree_chip_label(
                        worktree,
                        repository.main_worktree_abs_path(),
                        repository.path_style,
                    );
                    (label, false)
                }),
        }
    }

    /// Whether the checked-out branch's chip is on the graph's own uncommitted
    /// row rather than on HEAD's commit.
    fn checked_out_branch_on_uncommitted_row(&self, cx: &App) -> bool {
        self.uncommitted_row_chip(0, cx)
            .is_some_and(|(_, is_current)| is_current)
    }

    fn render_uncommitted_row_chip(
        label: SharedString,
        is_current: bool,
        accent_color: gpui::Hsla,
        background: gpui::Hsla,
        row: usize,
    ) -> AnyElement {
        let tooltip_text = if is_current {
            SharedString::from(format!(
                "{label}\nChecked out here, with uncommitted changes"
            ))
        } else {
            SharedString::from(format!("Worktree {label}"))
        };
        div()
            .id(("git-graph-uncommitted-chip", row))
            .min_w_0()
            .overflow_hidden()
            .child(
                Chip::new(label)
                    .label_size(LabelSize::Small)
                    .truncate()
                    .map(|chip| {
                        if is_current {
                            chip.icon(IconName::Check)
                                .bg_color(background.blend(accent_color.opacity(0.25)))
                                .border_color(accent_color.opacity(0.5))
                        } else {
                            chip.icon(IconName::GitWorktree)
                                .icon_color(Color::Custom(accent_color))
                                .bg_color(background.blend(accent_color.opacity(0.08)))
                                .border_color(accent_color.opacity(0.25))
                        }
                    }),
            )
            .tooltip(move |_window, cx| Tooltip::simple(tooltip_text.clone(), cx))
            .into_any_element()
    }

    /// Adds, removes or moves the uncommitted rows when a working tree becomes
    /// dirty or clean, or its HEAD moves. The lanes are laid out once as
    /// commits arrive, so the graph is rebuilt rather than patched.
    fn sync_uncommitted_row(&mut self, cx: &mut Context<Self>) {
        let wanted = self.wanted_uncommitted_rows(cx);
        if wanted == self.graph_data.uncommitted_rows {
            return;
        }
        let old_count = self.graph_data.uncommitted_rows.len();
        let selected_worktree = self
            .uncommitted_selected
            .then(|| {
                self.graph_data
                    .uncommitted_rows
                    .get(self.selected_uncommitted_row)
                    .map(|row| row.worktree.clone())
            })
            .flatten();
        self.graph_data.uncommitted_rows = wanted;
        self.invalidate_state(cx);

        // The selection is kept as a row index, so it moves with the rows.
        if let Some(idx) = self.selected_entry_idx {
            self.selected_entry_idx =
                (idx + self.graph_data.uncommitted_rows.len()).checked_sub(old_count);
        }
        if self.uncommitted_selected {
            let still_there = selected_worktree.and_then(|selected| {
                self.graph_data
                    .uncommitted_rows
                    .iter()
                    .position(|row| row.worktree == selected)
            });
            match still_there {
                Some(row) => self.selected_uncommitted_row = row,
                None => {
                    self.clear_selection();
                    cx.emit(ItemEvent::Edit);
                    cx.notify();
                }
            }
        }
    }

    /// Selects the "Uncommitted Changes" row the first time there are any, so
    /// a graph opened on a dirty tree starts by showing what isn't committed.
    /// Statuses arrive after the graph is created, so this is retried on
    /// repository events until it applies or the user selects something.
    /// Only the graph's own working tree is selected this way.
    fn select_uncommitted_by_default(&mut self, cx: &mut Context<Self>) {
        if self.uncommitted_default_applied
            || self.pending_select_sha.is_some()
            || self.selected_entry_idx.is_some()
            || !self
                .wanted_uncommitted_rows(cx)
                .first()
                .is_some_and(|row| row.worktree.is_none())
        {
            return;
        }
        self.uncommitted_default_applied = true;
        self.uncommitted_selected = true;
        self.selected_uncommitted_row = 0;
        cx.notify();
    }

    #[cfg(test)]
    fn select_uncommitted(&mut self, cx: &mut Context<Self>) {
        self.select_uncommitted_row(0, cx);
    }

    /// Selects an uncommitted row. Another worktree's row opens that worktree
    /// in the project, if it isn't yet, so its changes can be staged and
    /// committed; the panel says so until the git store has its repository.
    fn select_uncommitted_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.clear_selection();
        cx.emit(ItemEvent::Edit);
        cx.notify();
        self.uncommitted_selected = true;
        self.selected_uncommitted_row = row;
        if let Some(path) = self
            .graph_data
            .uncommitted_rows
            .get(row)
            .and_then(|row| row.worktree.clone())
            && self.repository_at(&path, cx).is_none()
        {
            self.open_worktree(path, cx);
        }
        self.table_interaction_state.update(cx, |state, cx| {
            state
                .scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
            cx.notify();
        });
        cx.notify();
    }

    /// Runs `action` on the repository of the graph's own working tree, or of
    /// the other `worktree` given. One that isn't open in the project yet is
    /// selected, which opens it, and `action` runs once its status is known:
    /// before that there is nothing to diff or stash.
    fn with_uncommitted_repository(
        &mut self,
        worktree: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: fn(&mut Self, Entity<Repository>, &mut Window, &mut Context<Self>),
    ) {
        let Some(path) = worktree else {
            if let Some(repository) = self.get_repository(cx) {
                action(self, repository, window, cx);
            }
            return;
        };
        if let Some(repository) = self.changed_repository_at(&path, cx) {
            action(self, repository, window, cx);
            return;
        }
        if let Some(row) = self
            .graph_data
            .uncommitted_rows
            .iter()
            .position(|row| row.worktree.as_ref() == Some(&path))
        {
            self.select_uncommitted_row(row, cx);
        }
        let opening = self.opening_worktrees.get(&path).cloned();
        self._uncommitted_row_action_task = Some(cx.spawn_in(window, async move |this, cx| {
            if let Some(opening) = opening {
                opening.await;
            }
            // The first scan of the worktree gives the git store its repository,
            // whose status is the first job in its queue.
            let scan = this
                .read_with(cx, |this, cx| {
                    let worktree = this.opened_worktrees.get(&path)?.read(cx);
                    Some(worktree.as_local()?.scan_complete())
                })
                .ok()
                .flatten();
            if let Some(scan) = scan {
                scan.await;
            }
            let status = this
                .update(cx, |this, cx| {
                    let repository = this.repository_entity_at(&path, cx)?;
                    Some(repository.update(cx, |repository, _| repository.barrier()))
                })
                .ok()
                .flatten();
            if let Some(status) = status {
                status.await.log_err();
            }
            this.update_in(cx, |this, window, cx| {
                if let Some(repository) = this.changed_repository_at(&path, cx) {
                    action(this, repository, window, cx);
                }
            })
            .log_err();
        }));
    }

    fn changed_repository_at(&self, path: &Path, cx: &App) -> Option<Entity<Repository>> {
        self.repository_entity_at(path, cx).filter(|repository| {
            repository
                .read(cx)
                .cached_status()
                .any(|entry| entry.status.has_changes())
        })
    }

    /// Opens the project diff on `repository`'s changes. Those of another
    /// repository than the project's active one, which the project diff
    /// otherwise shows, are opened at their first file.
    fn open_uncommitted_diff(
        &self,
        repository: Option<Entity<Repository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_repository = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).project().read(cx).active_repository(cx));
        let project_path = repository
            .filter(|repository| Some(repository) != active_repository.as_ref())
            .and_then(|repository| {
                let repository = repository.read(cx);
                let first = repository
                    .cached_status()
                    .find(|entry| entry.status.has_changes())?;
                repository.repo_path_to_project_path(&first.repo_path, cx)
            });
        let workspace = self.workspace.clone();
        // Opening the diff activates it in the pane, which deactivates this
        // graph's tab and updates the graph. Callers are inside an update of
        // the graph, so doing it right away panicked with a double lease;
        // deferring runs it once that update is over.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| match project_path {
                    Some(project_path) => {
                        ProjectDiff::deploy_at_project_path(workspace, project_path, window, cx)
                    }
                    None => ProjectDiff::deploy_at(workspace, None, window, cx),
                })
                .log_err();
        });
    }

    /// The file count and, when the git store has the working tree's
    /// repository, its line totals. A worktree only probed with `git status`
    /// has no line totals.
    fn uncommitted_row_totals(
        &self,
        row: Option<&UncommittedRow>,
        cx: &App,
    ) -> (usize, Option<(usize, usize)>) {
        let repository = match row {
            Some(row) => self.uncommitted_row_repository(row, cx),
            None => self.get_repository(cx),
        };
        let Some(repository) = repository else {
            let file_count = row
                .and_then(|row| row.worktree.as_ref())
                .map_or(0, |path| self.worktree_changed_file_count(path, cx));
            return (file_count, None);
        };
        let (file_count, added, deleted) = repository
            .read(cx)
            .cached_status()
            .filter(|entry| entry.status.has_changes())
            .fold((0, 0, 0), |(file_count, added, deleted), entry| {
                let (entry_added, entry_deleted) = entry
                    .diff_stat
                    .map_or((0, 0), |stat| (stat.added as usize, stat.deleted as usize));
                (file_count + 1, added + entry_added, deleted + entry_deleted)
            });
        (file_count, Some((added, deleted)))
    }

    /// The table cells for an uncommitted row: what a commit row shows, with
    /// the file count in place of a subject and the line totals in place of
    /// the SHA. It has no date or author. Another worktree's row is titled
    /// with the worktree's name and branch.
    fn render_uncommitted_row_cells(
        &self,
        idx: usize,
        row_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let row = self.graph_data.uncommitted_rows.get(idx);
        let (file_count, line_totals) = self.uncommitted_row_totals(row, cx);
        let title: SharedString = match row.and_then(|row| row.worktree.as_ref()) {
            Some(path) => format!(
                "Uncommitted Changes \u{2014} {}",
                self.worktree_row_label(path, cx)
            )
            .into(),
            None => "Uncommitted Changes".into(),
        };
        let is_selected = self.selected_rows().contains(idx);

        vec![
            h_flex()
                .id(("uncommitted-subject", idx))
                .gap_2()
                .overflow_hidden()
                .child(
                    Label::new(title)
                        .italic()
                        .when(!is_selected, |label| label.color(Color::Muted))
                        .truncate(),
                )
                .child(
                    Label::new(format!(
                        "{file_count} {}",
                        if file_count == 1 { "file" } else { "files" }
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .into_any_element(),
            div().h(row_height).into_any_element(),
            div().h(row_height).into_any_element(),
            h_flex()
                .h(row_height)
                .children(line_totals.map(|(added, deleted)| {
                    DiffStat::new(("uncommitted-diff-stat", idx), added, deleted)
                }))
                .into_any_element(),
        ]
    }

    fn render_uncommitted_panel(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let row = self.panel_uncommitted_row().cloned();
        let repository = self.panel_repository(cx);
        // The changes list follows the row shown here, whichever way it was
        // selected; it does nothing when the repository is the same.
        if let Some(repository) = &repository {
            let repo_id = repository.read(cx).id;
            self.working_tree_changes.update(cx, |changes, cx| {
                changes.set_repository(Some(repo_id), cx);
            });
        }
        let (file_count, _) = self.uncommitted_row_totals(row.as_ref(), cx);
        let worktree_label = row
            .as_ref()
            .and_then(|row| row.worktree.as_ref())
            .map(|path| self.worktree_row_label(path, cx));
        let title = match &worktree_label {
            Some(label) => format!(
                "Uncommitted Changes \u{2014} {label} ({file_count} {})",
                if file_count == 1 { "file" } else { "files" }
            ),
            None => format!(
                "Uncommitted Changes ({file_count} {})",
                if file_count == 1 { "file" } else { "files" }
            ),
        };

        let header = h_flex()
            .w_full()
            .p_2()
            .gap_2()
            .child(
                Icon::new(IconName::Pencil)
                    .size(IconSize::Small)
                    .color(Color::Modified),
            )
            .child(div().flex_1().min_w_0().child(Label::new(title).truncate()))
            .child(self.render_detail_panel_controls(false, cx));

        let actions = h_flex()
            .w_full()
            .items_center()
            .px_2()
            .pb_2()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("uncommitted-open-diff", "Open Diff")
                    .start_icon(
                        Icon::new(IconName::Diff)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .style(ButtonStyle::OutlinedGhost)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_uncommitted_diff(this.panel_repository(cx), window, cx);
                    })),
            )
            .child(
                Button::new("uncommitted-stash", "Stash All")
                    .start_icon(
                        Icon::new(IconName::Archive)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .style(ButtonStyle::OutlinedGhost)
                    .label_size(LabelSize::Small)
                    .disabled(repository.is_none())
                    .on_click({
                        let workspace = self.workspace.clone();
                        let repository = repository.clone();
                        move |_, window, cx| {
                            with_git_panel(
                                &workspace,
                                repository.clone(),
                                window,
                                cx,
                                |panel, repository, window, cx| {
                                    panel.stash_all_in(repository, window, cx)
                                },
                            );
                        }
                    }),
            )
            .child(
                self.working_tree_changes
                    .update(cx, |changes, cx| changes.render_filter_controls(cx)),
            );

        self.detail_panel_container(cx)
            .child(header.flex_none())
            .child(actions.flex_none())
            .child(Divider::horizontal())
            .child(v_flex().flex_1().min_h_0().overflow_hidden().map(|this| {
                match (&repository, &worktree_label) {
                    (None, Some(label)) => this.p_2().child(
                        Label::new(format!("Opening {label}\u{2026}"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                    _ => this.child(self.working_tree_changes.clone()),
                }
            }))
            .into_any_element()
    }
    fn detail_panel_container(&self, cx: &App) -> Div {
        v_flex()
            .map(|this| match self.commit_details_position {
                DetailPanelPosition::Right => this.min_w(px(300.)).h_full(),
                DetailPanelPosition::Bottom => this.min_h(px(160.)).w_full(),
            })
            .overflow_hidden()
            .bg(cx.theme().colors().editor_background)
            .flex_basis(DefiniteLength::Fraction(
                self.commit_details_split_state.read(cx).detail_ratio(),
            ))
    }

    /// Looks for the files git leaves in the repository's git directory while a
    /// merge, rebase, cherry-pick or revert waits for the user, since the
    /// repository snapshot only exposes the merge message and conflicts.
    fn refresh_operation_in_progress(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let git_dir = repository.read(cx).repository_dir_abs_path.clone();
        let workspace = self.workspace.clone();
        self._operation_in_progress_task = Some(cx.spawn(async move |this, cx| {
            // The graph is created inside a workspace update, so the workspace
            // can only be read once that update is over, which a spawned task
            // guarantees.
            let Ok(fs) = workspace.read_with(cx, |workspace, cx| {
                workspace.project().read(cx).fs().clone()
            }) else {
                return;
            };
            let operation = OperationInProgress::detect(fs.as_ref(), &git_dir).await;
            this.update(cx, |this, cx| {
                if this.operation_in_progress != operation {
                    this.operation_in_progress = operation;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn render_bisect_banner(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().status();
        let busy = self.history_action_blocker().is_some();
        let mark_button = |id: &'static str, label: &'static str, tooltip: &'static str| {
            Button::new(id, label)
                .label_size(LabelSize::Small)
                .style(ButtonStyle::Filled)
                .disabled(busy)
                .tooltip(Tooltip::text(tooltip))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_git(vec!["bisect".to_string(), label.to_lowercase()], window, cx);
                }))
        };

        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .bg(colors.info_background)
            .border_b_1()
            .border_color(colors.info_border)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Info),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new("Bisecting. Test the checked-out commit, then mark it good or bad.")
                        .size(LabelSize::Small)
                        .truncate(),
                ),
            )
            .child(mark_button(
                "bisect-good",
                "Good",
                "The checked-out commit doesn't have the problem",
            ))
            .child(mark_button(
                "bisect-bad",
                "Bad",
                "The checked-out commit has the problem",
            ))
            .child(
                Button::new("bisect-skip", "Skip")
                    .label_size(LabelSize::Small)
                    .style(ButtonStyle::Subtle)
                    .disabled(busy)
                    .tooltip(Tooltip::text("The checked-out commit can't be tested"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_git(vec!["bisect".to_string(), "skip".to_string()], window, cx);
                    })),
            )
            .child(
                Button::new("bisect-reset", "End Bisect")
                    .label_size(LabelSize::Small)
                    .style(ButtonStyle::Subtle)
                    .disabled(busy)
                    .tooltip(Tooltip::text(
                        "Stop bisecting and check out the branch it started from",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_git(vec!["bisect".to_string(), "reset".to_string()], window, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_operation_in_progress_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let operation = self.operation_in_progress?;
        if operation == OperationInProgress::Bisect {
            return Some(self.render_bisect_banner(cx));
        }
        let colors = cx.theme().status();
        let command = operation.command();
        let busy = self.history_action_blocker().is_some();

        Some(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .gap_2()
                .bg(colors.warning_background)
                .border_b_1()
                .border_color(colors.warning_border)
                .child(
                    Icon::new(IconName::Warning)
                        .size(IconSize::Small)
                        .color(Color::Warning),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Label::new(format!(
                            "{} in progress. Resolve any conflicts and stage the files, then continue.",
                            operation.label()
                        ))
                        .size(LabelSize::Small)
                        .truncate(),
                    ),
                )
                .child(
                    Button::new("operation-continue", "Continue")
                        .label_size(LabelSize::Small)
                        .disabled(busy)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            // Continuing a merge, rebase or cherry-pick opens an
                            // editor for the commit message; `core.editor=true`
                            // accepts git's message so the task doesn't wait on an
                            // editor inside the terminal.
                            this.run_git(
                                vec![
                                    "-c".to_string(),
                                    "core.editor=true".to_string(),
                                    command.to_string(),
                                    "--continue".to_string(),
                                ],
                                window,
                                cx,
                            );
                        })),
                )
                .when(operation.can_skip(), |this| {
                    this.child(
                        Button::new("operation-skip", "Skip")
                            .label_size(LabelSize::Small)
                            .disabled(busy)
                            .style(ButtonStyle::Subtle)
                            .tooltip(Tooltip::text("Drop the commit that stopped and go on"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_git(
                                    vec![command.to_string(), "--skip".to_string()],
                                    window,
                                    cx,
                                );
                            })),
                    )
                })
                .child(
                    Button::new("operation-abort", "Abort")
                        .label_size(LabelSize::Small)
                        .disabled(busy)
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.confirm_and_run_git(
                                format!("Abort the {}?", operation.label().to_lowercase()),
                                ABORT_OPERATION_DETAIL,
                                "Abort",
                                vec![command.to_string(), "--abort".to_string()],
                                window,
                                cx,
                            );
                        })),
                )
                .into_any_element(),
        )
    }
    /// The panel's position toggle and, with `closable`, its close button. Closing a
    /// commit's details goes back to the uncommitted changes, which can't be closed.
    fn render_detail_panel_controls(
        &self,
        closable: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .flex_shrink_0()
            .gap_0p5()
            .child(
                IconButton::new(
                    "toggle-detail-position",
                    match self.commit_details_position {
                        DetailPanelPosition::Right => IconName::Split,
                        DetailPanelPosition::Bottom => IconName::SplitAlt,
                    },
                )
                .icon_size(IconSize::Small)
                .tooltip({
                    let label = match self.commit_details_position {
                        DetailPanelPosition::Right => "Move Panel to Bottom",
                        DetailPanelPosition::Bottom => "Move Panel to Right",
                    };
                    move |_, cx| Tooltip::for_action(label, &ToggleDetailPanelPosition, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_detail_panel_position(&ToggleDetailPanelPosition, window, cx);
                })),
            )
            .when(closable, |this| {
                this.child(
                    IconButton::new("close-detail", IconName::Close)
                        .icon_size(IconSize::Small)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.clear_selection();
                            cx.emit(ItemEvent::Edit);
                            cx.notify();
                        })),
                )
            })
    }

    /// The selected commits in graph order, newest first.
    fn selected_commit_shas(&self) -> Vec<Oid> {
        self.selected_indices()
            .into_iter()
            .filter_map(|idx| self.graph_data.commits.get(idx))
            .map(|commit| commit.data.sha)
            .collect()
    }

    /// The two selected commits as `(older, newer)`, when exactly two are selected.
    fn selected_comparison(&self) -> Option<(Oid, Oid)> {
        match self.selected_commit_shas().as_slice() {
            [newer, older] => Some((*older, *newer)),
            _ => None,
        }
    }

    fn compare_selected_commits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((older, newer)) = self.selected_comparison() else {
            return;
        };
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        CommitView::open_comparison(
            older.to_string(),
            newer.to_string(),
            repository.downgrade(),
            self.workspace.clone(),
            window,
            cx,
        );
    }

    fn render_multi_selection_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(repository) = self.get_repository(cx) else {
            return Empty.into_any_element();
        };
        let selected_indices = self.selected_indices();
        let shas = Rc::new(
            selected_indices
                .iter()
                .filter_map(|idx| Some((*idx, self.graph_data.commits.get(*idx)?.data.sha)))
                .collect::<Vec<_>>(),
        );
        let commit_count = shas.len();
        let can_compare = commit_count == 2;

        let header = h_flex()
            .w_full()
            .p_2()
            .gap_2()
            .child(
                Icon::new(IconName::GitCommit)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Label::new(format!("{commit_count} commits selected")).truncate()),
            )
            .child(self.render_detail_panel_controls(true, cx));

        let actions = h_flex()
            .w_full()
            .px_2()
            .pb_2()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("compare-selection", "Compare")
                    .start_icon(
                        Icon::new(IconName::Diff)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .style(ButtonStyle::OutlinedGhost)
                    .label_size(LabelSize::Small)
                    .disabled(!can_compare)
                    .tooltip(Tooltip::text(if can_compare {
                        "Show what changed from the older commit to the newer one"
                    } else {
                        "Select exactly two commits to compare them"
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.compare_selected_commits(window, cx);
                    })),
            )
            .child({
                let squash_blocker = self.squash_base(cx).err();
                Button::new("squash-selection", "Squash")
                    .start_icon(
                        Icon::new(IconName::GitCommit)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .style(ButtonStyle::OutlinedGhost)
                    .label_size(LabelSize::Small)
                    .disabled(squash_blocker.is_some())
                    .tooltip(Tooltip::text(
                        squash_blocker.unwrap_or("Combine these commits into one"),
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.squash_selection(window, cx);
                    }))
            })
            .child(
                Button::new("cherry-pick-selection", "Cherry-pick")
                    .start_icon(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .style(ButtonStyle::OutlinedGhost)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text(
                        "Apply these commits onto the current branch, oldest first",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cherry_pick_selection(window, cx);
                    })),
            )
            .child(
                Button::new("revert-selection", "Revert")
                    .start_icon(
                        Icon::new(IconName::Undo)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .style(ButtonStyle::OutlinedGhost)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text(
                        "Create commits that undo these commits, newest first",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.revert_selection(window, cx);
                    })),
            )
            .child(
                Button::new("copy-selection-shas", "Copy SHAs")
                    .start_icon(
                        Icon::new(IconName::Copy)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .style(ButtonStyle::OutlinedGhost)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy_selected_commit_shas(cx);
                    })),
            );

        let git_graph = cx.weak_entity();
        let commit_list = uniform_list(
            "selected-commits-list",
            commit_count,
            move |range, _window, cx| {
                range
                    .filter_map(|ix| {
                        let (graph_idx, sha) = *shas.get(ix)?;
                        let subject: SharedString = match repository.update(cx, |repository, cx| {
                            repository.fetch_commit_data(sha, false, cx).clone()
                        }) {
                            CommitDataState::Loaded(data) => data.subject.clone(),
                            CommitDataState::Loading(_) => "Loading…".into(),
                        };
                        let git_graph = git_graph.clone();
                        Some(
                            ListItem::new(("selected-commit", ix))
                                .spacing(ListItemSpacing::Dense)
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_2()
                                        .child(
                                            Label::new(sha.display_short())
                                                .size(LabelSize::Small)
                                                .color(Color::Muted)
                                                .buffer_font(cx),
                                        )
                                        .child(
                                            Label::new(subject).size(LabelSize::Small).truncate(),
                                        ),
                                )
                                .on_click(move |_, _, cx| {
                                    git_graph
                                        .update(cx, |this, cx| {
                                            this.select_entry(
                                                graph_idx,
                                                ScrollStrategy::Nearest,
                                                cx,
                                            );
                                        })
                                        .log_err();
                                })
                                .into_any_element(),
                        )
                    })
                    .collect()
            },
        )
        .size_full()
        .track_scroll(&self.selected_commits_scroll_handle);

        self.detail_panel_container(cx)
            .child(header)
            .child(actions)
            .child(Divider::horizontal())
            .child(
                div()
                    .id("selected-commits-container")
                    .flex_1()
                    .min_h_0()
                    .px_1()
                    .child(commit_list)
                    .vertical_scrollbar_for(&self.selected_commits_scroll_handle, window, cx),
            )
            .into_any_element()
    }

    fn copy_selected_commit_shas(&mut self, cx: &mut Context<Self>) {
        let shas = self
            .selected_commit_shas()
            .iter()
            .map(|sha| sha.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(shas));
    }

    fn cherry_pick_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The graph lists newest first, but each commit has to be applied after
        // the ones it builds on.
        let mut args = vec!["cherry-pick".to_string()];
        args.extend(
            self.selected_commit_shas()
                .iter()
                .rev()
                .map(|sha| sha.to_string()),
        );
        self.run_git(args, window, cx);
    }

    fn revert_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Newest first, so each revert undoes a change nothing later in the
        // range still depends on.
        let mut args = vec!["revert".to_string(), "--no-edit".to_string()];
        args.extend(
            self.selected_commit_shas()
                .iter()
                .map(|sha| sha.to_string()),
        );
        self.run_git(args, window, cx);
    }

    fn has_staged_changes(repository: &Repository) -> bool {
        repository
            .cached_status()
            .any(|entry| entry.status.staging().has_staged())
    }

    fn head_sha(repository: &Repository) -> Option<SharedString> {
        repository
            .head_commit
            .as_ref()
            .map(|commit| commit.sha.clone())
    }

    /// The commit the branch is soft-reset to when squashing the selection, or
    /// why the selection can't be squashed. Squashing is a soft reset and a new
    /// commit rather than an interactive rebase, which only works for a
    /// straight run of commits ending at HEAD.
    fn squash_base(&self, cx: &App) -> Result<Oid, &'static str> {
        let commits = self
            .selected_indices()
            .into_iter()
            .filter_map(|idx| self.graph_data.commits.get(idx))
            .map(|commit| commit.data.clone())
            .collect::<Vec<_>>();
        let (Some(newest), Some(oldest)) = (commits.first(), commits.last()) else {
            return Err("Select the commits to squash");
        };
        if commits.len() < 2 {
            return Err("Select at least two commits to squash");
        }
        let repository = self.get_repository(cx).ok_or("No repository")?;
        let repository = repository.read(cx);
        if Self::head_sha(repository).as_deref() != Some(newest.sha.to_string().as_str()) {
            return Err("The newest selected commit must be the checked-out commit (HEAD)");
        }
        if commits
            .windows(2)
            .any(|pair| pair[0].parents.as_slice() != [pair[1].sha])
        {
            return Err(
                "The selected commits must be one straight line of history, without gaps or merges",
            );
        }
        if Self::has_staged_changes(repository) {
            return Err(
                "Unstage your changes first, or they would be folded into the squashed commit",
            );
        }
        match oldest.parents.as_slice() {
            [parent] => Ok(*parent),
            [] => Err("The first commit of the repository can't be squashed this way"),
            _ => Err("The oldest selected commit is a merge"),
        }
    }

    /// Why the selected commit can't be reworded, if it can't. Rewording is an
    /// amend, so it's limited to HEAD.
    fn reword_blocker(&self, index: usize, cx: &App) -> Option<&'static str> {
        let commit = self.graph_data.commits.get(index)?;
        let repository = self.get_repository(cx)?;
        let repository = repository.read(cx);
        if Self::head_sha(repository).as_deref() != Some(commit.data.sha.to_string().as_str()) {
            return Some("Only the checked-out commit (HEAD) can be reworded");
        }
        if Self::has_staged_changes(repository) {
            return Some("Unstage your changes first, or they would be added to the commit");
        }
        None
    }

    fn load_commit_messages(
        &self,
        shas: Vec<Oid>,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<Vec<String>>> {
        let Some(repository) = self.get_repository(cx) else {
            return Task::ready(Err(anyhow::anyhow!("No repository")));
        };
        let receivers = repository.update(cx, |repository, _| {
            shas.iter()
                .map(|sha| repository.show(sha.to_string()))
                .collect::<Vec<_>>()
        });
        cx.background_spawn(async move {
            let mut messages = Vec::with_capacity(receivers.len());
            for receiver in receivers {
                messages.push(receiver.await??.message.trim().to_string());
            }
            Ok(messages)
        })
    }

    fn open_commit_message_modal(
        &self,
        title: String,
        confirm_label: &'static str,
        message: String,
        on_confirm: CommitMessageConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    CommitMessageModal::new(title, confirm_label, message, on_confirm, window, cx)
                });
            })
            .log_err();
    }

    fn squash_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(base) = self.squash_base(cx) else {
            return;
        };
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let mut shas = self.selected_commit_shas();
        shas.reverse();
        let commit_count = shas.len();
        let messages = self.load_commit_messages(shas, cx);

        cx.spawn_in(window, async move |this, cx| {
            let message = messages.await?.join("\n\n");
            this.update_in(cx, |this, window, cx| {
                let on_confirm: CommitMessageConfirm = Box::new(move |message, window, cx| {
                    let task = cx.spawn(async move |cx| {
                        repository
                            .update(cx, |repository, cx| {
                                repository.reset(base.to_string(), ResetMode::Soft, cx)
                            })
                            .await??;
                        let askpass = AskPassDelegate::new(cx, |_, _, _| {});
                        repository
                            .update(cx, |repository, cx| {
                                repository.commit(
                                    message.into(),
                                    None,
                                    CommitOptions::default(),
                                    askpass,
                                    cx,
                                )
                            })
                            .await?
                            .context(SQUASH_COMMIT_FAILED)
                    });
                    task.detach_and_prompt_err(
                        "Failed to squash commits",
                        window,
                        cx,
                        |error, _, _| Some(format!("{error:#}")),
                    );
                });
                this.open_commit_message_modal(
                    format!("Squash {commit_count} Commits"),
                    "Squash",
                    message,
                    on_confirm,
                    window,
                    cx,
                );
            })
        })
        .detach_and_prompt_err(
            "Failed to load the commit messages",
            window,
            cx,
            |error, _, _| Some(format!("{error:#}")),
        );
    }

    fn reword_commit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.reword_blocker(index, cx).is_some() {
            return;
        }
        let Some(commit) = self.graph_data.commits.get(index) else {
            return;
        };
        let sha = commit.data.sha;
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let messages = self.load_commit_messages(vec![sha], cx);

        cx.spawn_in(window, async move |this, cx| {
            let message = messages.await?.join("\n\n");
            this.update_in(cx, |this, window, cx| {
                let on_confirm: CommitMessageConfirm = Box::new(move |message, window, cx| {
                    let task = cx.spawn(async move |cx| {
                        let askpass = AskPassDelegate::new(cx, |_, _, _| {});
                        repository
                            .update(cx, |repository, cx| {
                                repository.commit(
                                    message.into(),
                                    None,
                                    CommitOptions {
                                        amend: true,
                                        ..CommitOptions::default()
                                    },
                                    askpass,
                                    cx,
                                )
                            })
                            .await?
                    });
                    task.detach_and_prompt_err(
                        "Failed to reword commit",
                        window,
                        cx,
                        |error, _, _| Some(format!("{error:#}")),
                    );
                });
                this.open_commit_message_modal(
                    "Reword Commit".to_string(),
                    "Reword",
                    message,
                    on_confirm,
                    window,
                    cx,
                );
            })
        })
        .detach_and_prompt_err(
            "Failed to load the commit message",
            window,
            cx,
            |error, _, _| Some(format!("{error:#}")),
        );
    }

    /// Runs a git command that changes the repository. In a local project it
    /// runs in the background, without a terminal, see `run_git_in_background`.
    /// The host runs it for a shared or remote project, in a terminal task
    /// there, since a git command can't be sent over as is.
    fn run_git(&mut self, args: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let label = format!("git {}", args.join(" "));
        if self.runs_git_in_background(cx) {
            self.run_git_in_background(label, args, HashMap::default(), window, cx);
        } else {
            self.run_git_script(label, r#"git "$@""#, args, HashMap::default(), window, cx);
        }
    }

    /// Runs a shell script through git, for operations that take more than
    /// one git command or a pipe. The script is handed to git as an alias set
    /// through the environment, so git's own `sh` runs it on every platform,
    /// from the top of the work tree. `args` become `$1`, `$2`, ….
    ///
    /// The arguments are passed in the environment, and the command line is
    /// only `git <alias>`: a terminal joins a task's arguments into one
    /// command line for the user's shell without quoting them, so PowerShell
    /// would take `HEAD@{1}`, a message with spaces or a `$` apart.
    fn run_git_script(
        &mut self,
        label: String,
        script: &str,
        args: Vec<String>,
        env: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let env = git_script_env(script, args, env);
        let args = vec![GIT_SCRIPT_ALIAS.to_string()];
        if self.runs_git_in_background(cx) {
            self.run_git_in_background(label, args, env, window, cx);
        } else {
            self.run_git_task(label, args, env, window, cx);
        }
    }

    fn runs_git_in_background(&self, cx: &App) -> bool {
        self.git_store.read(cx).is_local()
    }

    /// Runs `git <args>` through the repository's job queue, with no terminal
    /// or console window: editors and prompts are turned off, and a push asks
    /// for credentials in a modal. The repository is scanned when it is done
    /// and the graph reloaded once. While it runs, the strip under the search
    /// bar says so, clicking it again does nothing, and the chips it deletes
    /// or moves already show the result. A failure shows git's output in a
    /// toast, except a merge, rebase, cherry-pick or revert that stopped on
    /// conflicts, which shows the banner for continuing or aborting it.
    fn run_git_in_background(
        &mut self,
        label: String,
        args: Vec<String>,
        env: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let key = git_action_key(&args);
        let overlay = self.ref_overlay_for(&args);
        let Some(overlay_id) =
            self.begin_git_action(key.clone(), label.clone().into(), overlay, cx)
        else {
            return;
        };
        let askpass = (git_subcommand(&args) == Some("push"))
            .then(|| self.askpass_delegate(label.clone(), window, cx));
        let receiver = repository.update(cx, |repository, _| {
            repository.run_graph_command(label.clone().into(), args, env, askpass)
        });
        let git_dir = repository.read(cx).repository_dir_abs_path.clone();
        let fs = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).project().read(cx).fs().clone());
        let operation_before = self.operation_in_progress;
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err(anyhow!("the git job was canceled")))
                .map(|_| ());
            // A merge, rebase, cherry-pick or revert that stops on conflicts
            // exits with an error, but it is waiting for the user rather than
            // failed.
            let stopped_on_conflicts = match (&result, &fs) {
                (Err(_), Some(fs)) if key == HISTORY_GIT_ACTION => {
                    let operation = OperationInProgress::detect(fs.as_ref(), &git_dir).await;
                    operation.filter(|_| operation_before.is_none())
                }
                _ => None,
            };
            this.update(cx, |this, cx| {
                let result = match stopped_on_conflicts {
                    Some(operation) => {
                        this.operation_in_progress = Some(operation);
                        Ok(())
                    }
                    None => result,
                };
                this.end_git_action(&key, overlay_id, result, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Marks the git action `key` as running and shows `overlay` ahead of it.
    /// Returns the overlay's id, or `None` when the same action is already
    /// running, in which case nothing should run.
    fn begin_git_action(
        &mut self,
        key: String,
        label: SharedString,
        overlay: RefOverlay,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.running_git_actions.contains_key(&key) {
            return None;
        }
        self.running_git_actions.insert(key, label);
        let id = self.next_ref_overlay_id;
        self.next_ref_overlay_id += 1;
        if !overlay.is_empty() {
            self.ref_overlays.push(RefOverlay { id, ..overlay });
        }
        cx.notify();
        Some(id)
    }

    /// Ends the git action `key` begun by `begin_git_action`. Its overlay
    /// stays until the reload after a success and is taken back after a
    /// failure, which is shown in a toast.
    fn end_git_action(
        &mut self,
        key: &str,
        overlay_id: usize,
        result: anyhow::Result<()>,
        cx: &mut Context<Self>,
    ) {
        let label = self.running_git_actions.remove(key);
        match result {
            Ok(()) => {
                for overlay in &mut self.ref_overlays {
                    if overlay.id == overlay_id {
                        overlay.done = true;
                    }
                }
            }
            Err(error) => {
                self.ref_overlays.retain(|overlay| overlay.id != overlay_id);
                let label = label.unwrap_or_else(|| key.to_string().into());
                let action = label.strip_prefix("git ").unwrap_or(&label).to_string();
                match self.workspace.upgrade() {
                    Some(workspace) => show_error_toast(workspace, action, error, cx),
                    None => log::error!("{label} failed: {error:#}"),
                }
            }
        }
        cx.notify();
    }

    fn history_action_blocker(&self) -> Option<&'static str> {
        self.running_git_actions
            .contains_key(HISTORY_GIT_ACTION)
            .then_some(HISTORY_ACTION_RUNNING)
    }

    /// A snapshot of the running git actions, for a menu built later.
    fn running_git_action_keys(&self) -> Rc<HashSet<String>> {
        Rc::new(self.running_git_actions.keys().cloned().collect())
    }

    fn askpass_delegate(
        &self,
        operation: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AskPassDelegate {
        let workspace = self.workspace.clone();
        let operation = operation.into();
        let window = window.window_handle();
        AskPassDelegate::new_with_cancellation(
            &mut cx.to_async(),
            move |prompt, tx, cancellation, cx| {
                window
                    .update(cx, |_, window, cx| {
                        workspace.update(cx, |workspace, cx| {
                            workspace.toggle_modal(window, cx, |window, cx| {
                                AskPassModal::new(
                                    operation.clone(),
                                    prompt.into(),
                                    tx,
                                    cancellation,
                                    window,
                                    cx,
                                )
                            });
                        })
                    })
                    .ok();
            },
        )
    }

    /// The commit a decoration is on in the loaded graph.
    fn commit_with_decoration(&self, decoration: &str) -> Option<Oid> {
        self.graph_data
            .commits
            .iter()
            .find(|commit| commit.data.ref_names.iter().any(|name| name == decoration))
            .map(|commit| commit.data.sha)
    }

    /// The checked-out branch's decoration and the commit it is on.
    fn checked_out_decoration(&self) -> Option<(Oid, SharedString)> {
        self.graph_data.commits.iter().find_map(|commit| {
            commit
                .data
                .ref_names
                .iter()
                .find(|name| name.starts_with("HEAD -> "))
                .map(|name| (commit.data.sha, name.clone()))
        })
    }

    /// What the chips show while `git <args>` runs: deleted tags and branches
    /// go, a moved branch shows on its new commit and a checkout moves the
    /// checked-out mark. Other commands, history rewrites among them, only
    /// show the running strip.
    fn ref_overlay_for(&self, args: &[String]) -> RefOverlay {
        let mut overlay = RefOverlay::default();
        let Some(command) = git_subcommand(args) else {
            return overlay;
        };
        let rest: Vec<&str> = args
            .iter()
            .map(String::as_str)
            .skip_while(|arg| *arg != command)
            .skip(1)
            .collect();
        let move_head_to = |overlay: &mut RefOverlay, target: Option<(Oid, SharedString)>| {
            if let Some((sha, decoration)) = self.checked_out_decoration() {
                let branch = decoration.trim_start_matches("HEAD -> ").to_string();
                overlay.hidden.push(decoration);
                overlay.added.push((sha, branch.into()));
            }
            if let Some(target) = target {
                overlay.added.push(target);
            }
        };
        match (command, rest.as_slice()) {
            ("tag", ["-d", tags @ ..]) => {
                for tag in tags {
                    overlay.hidden.push(format!("tag: {tag}").into());
                }
            }
            ("push", [remote, "--delete", name]) if !name.starts_with("refs/tags/") => {
                overlay.hidden.push(format!("{remote}/{name}").into());
            }
            ("branch", ["-f", name, sha]) => {
                if let Ok(sha) = sha.parse::<Oid>() {
                    overlay.hidden.push(SharedString::from(name.to_string()));
                    overlay.added.push((sha, name.to_string().into()));
                }
            }
            ("switch", ["--detach", sha]) => {
                let target = sha
                    .parse::<Oid>()
                    .ok()
                    .map(|sha| (sha, SharedString::from("HEAD")));
                move_head_to(&mut overlay, target);
            }
            ("switch", [branch]) => {
                if let Some(sha) = self.commit_with_decoration(branch) {
                    overlay.hidden.push(SharedString::from(branch.to_string()));
                    move_head_to(
                        &mut overlay,
                        Some((sha, format!("HEAD -> {branch}").into())),
                    );
                }
            }
            _ => {}
        }
        overlay
    }

    /// `ref_names` of the commit `sha` as the chips show them, with what the
    /// running commands delete, move or check out already applied.
    fn shown_ref_names(&self, sha: Oid, ref_names: &[SharedString]) -> Vec<SharedString> {
        if self.ref_overlays.is_empty() {
            return ref_names.to_vec();
        }
        let mut shown: Vec<SharedString> = ref_names
            .iter()
            .filter(|name| {
                !self
                    .ref_overlays
                    .iter()
                    .any(|overlay| overlay.hidden.contains(name))
            })
            .cloned()
            .collect();
        for overlay in &self.ref_overlays {
            for (added_sha, name) in &overlay.added {
                if *added_sha == sha && !shown.contains(name) {
                    // The checked-out branch comes first, as git lists it.
                    if name.starts_with("HEAD") {
                        shown.insert(0, name.clone());
                    } else {
                        shown.push(name.clone());
                    }
                }
            }
        }
        shown
    }

    /// The strip under the search bar while git commands run.
    fn render_running_git_actions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.running_git_actions.is_empty() {
            return None;
        }
        let labels = self
            .running_git_actions
            .values()
            .map(|label| label.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        Some(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    Icon::new(IconName::ArrowCircle)
                        .size(IconSize::Small)
                        .color(Color::Muted)
                        .with_rotate_animation(2),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Label::new(format!("Running {labels}…"))
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                )
                .into_any_element(),
        )
    }

    /// Runs a git command in a terminal task, for a project whose repository
    /// is on another machine.
    fn run_git_task(
        &mut self,
        label: String,
        args: Vec<String>,
        env: HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let work_directory = repository
            .read(cx)
            .work_directory_abs_path
            .to_string_lossy()
            .into_owned();
        let template = TaskTemplate {
            label,
            command: "git".to_string(),
            args,
            env,
            cwd: Some(work_directory),
            reveal: RevealStrategy::NoFocus,
            hide: HideStrategy::OnSuccess,
            show_summary: true,
            show_command: true,
            ..TaskTemplate::default()
        };
        let Some(resolved_task) = template.resolve_task("git-graph", &TaskContext::default())
        else {
            return;
        };
        self.schedule_git_task(TaskSourceKind::UserInput, resolved_task, window, cx);
    }

    fn confirm_and_run_git(
        &mut self,
        message: String,
        detail: &'static str,
        confirm_label: &'static str,
        args: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(detail),
            &[confirm_label, "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                this.run_git(args, window, cx);
            })
            .log_err();
        })
        .detach();
    }

    /// Why history can't be rewritten right now, if it can't.
    fn rewrite_blocker(&self) -> Option<&'static str> {
        self.operation_in_progress
            .map(|_| "Finish or abort the operation in progress first")
    }

    /// The commits from HEAD back to `target`, newest first, and the commit
    /// before `target` (`None` when it is the first commit), when they form
    /// one straight line of history. Rewriting goes through `git rebase -i`,
    /// which flattens merges, so anything else is refused rather than rebased
    /// into a different history.
    fn linear_history_to(
        &self,
        target: Oid,
        cx: &App,
    ) -> Result<(Vec<Oid>, Option<Oid>), &'static str> {
        if let Some(blocker) = self.rewrite_blocker() {
            return Err(blocker);
        }
        // A file's history links each commit to the previous one that touched
        // the file, so walking it would leave the commits in between out of
        // the todo list, and the rebase would drop them.
        if matches!(self.log_source, LogSource::Path(_)) {
            return Err("Rewrite history from the full graph, not a file's history");
        }
        let repository = self.get_repository(cx).ok_or("No repository")?;
        let repository = repository.read(cx);
        let head = Self::head_sha(repository)
            .and_then(|sha| sha.parse::<Oid>().ok())
            .ok_or("The repository has no checked-out commit")?;
        let graph = repository
            .get_graph_data(self.log_source.clone(), self.log_order)
            .ok_or("The graph is still loading")?;
        let mut commits = Vec::new();
        let mut current = head;
        loop {
            let commit = graph
                .commit_oid_to_index
                .get(&current)
                .and_then(|index| graph.commit_data.get(*index))
                .ok_or("The commit isn't in the history of the checked-out commit")?;
            commits.push(current);
            let parents = commit.parents.as_slice();
            if current == target {
                return match parents {
                    [] => Ok((commits, None)),
                    [parent] => Ok((commits, Some(*parent))),
                    _ => Err("Merge commits can't be rewritten this way"),
                };
            }
            match parents {
                [parent] => current = *parent,
                [] => return Err("The commit isn't in the history of the checked-out commit"),
                _ => {
                    return Err(
                        "There is a merge between this commit and HEAD, which a rebase would flatten",
                    );
                }
            }
        }
    }

    /// Runs `git rebase -i` onto `base` (from the first commit when `None`)
    /// with `todo` as its todo list, then `then_script` if the rebase didn't
    /// fail. Squashes keep git's combined message rather than waiting on an
    /// editor inside the terminal.
    fn run_rebase_with_todo(
        &mut self,
        label: String,
        base: Option<Oid>,
        todo: String,
        then_script: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut script = r#"git rebase -i --autostash "$@""#.to_string();
        if let Some(then_script) = then_script {
            script.push_str(" && ");
            script.push_str(then_script);
        }
        let base = base.map_or_else(|| "--root".to_string(), |base| base.to_string());
        let env = HashMap::from_iter([
            ("GRAPH_REBASE_TODO".to_string(), todo),
            (
                "GIT_SEQUENCE_EDITOR".to_string(),
                REBASE_SEQUENCE_EDITOR.to_string(),
            ),
            ("GIT_EDITOR".to_string(), "true".to_string()),
        ]);
        self.run_git_script(label, &script, vec![base], env, window, cx);
    }

    fn confirm_then(
        &mut self,
        message: String,
        detail: &'static str,
        confirm_label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_confirm: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(detail),
            &[confirm_label, "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| on_confirm(this, window, cx))
                .log_err();
        })
        .detach();
    }

    fn drop_commit(&mut self, sha: Oid, window: &mut Window, cx: &mut Context<Self>) {
        let Ok((commits, base)) = self.linear_history_to(sha, cx) else {
            return;
        };
        let mut todo = commits
            .iter()
            .rev()
            .filter(|commit| **commit != sha)
            .map(|commit| format!("pick {commit}"))
            .collect::<Vec<_>>()
            .join("\n");
        // An empty todo list makes git abort the rebase as having nothing to do.
        if todo.is_empty() {
            todo = "noop".to_string();
        }
        let short_sha = sha.display_short();
        self.confirm_then(
            format!("Drop commit {short_sha}?"),
            REWRITE_DETAIL,
            "Drop Commit",
            window,
            cx,
            move |this, window, cx| {
                this.run_rebase_with_todo(
                    format!("Drop commit {short_sha}"),
                    base,
                    todo,
                    None,
                    window,
                    cx,
                );
            },
        );
    }

    /// Why the commit at `sha` can't be split, if it can't.
    fn split_blocker(&self, sha: Oid, cx: &App) -> Option<&'static str> {
        match self.linear_history_to(sha, cx) {
            Ok((_, None)) => Some("The first commit of the repository can't be split this way"),
            Ok(_) => None,
            Err(blocker) => Some(blocker),
        }
    }

    /// Stops a rebase at the commit with its changes unstaged, so they can be
    /// committed again in several pieces before continuing.
    fn split_commit(&mut self, sha: Oid, window: &mut Window, cx: &mut Context<Self>) {
        let Ok((commits, Some(base))) = self.linear_history_to(sha, cx) else {
            return;
        };
        let todo = commits
            .iter()
            .rev()
            .map(|commit| {
                let action = if *commit == sha { "edit" } else { "pick" };
                format!("{action} {commit}")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let short_sha = sha.display_short();
        self.confirm_then(
            format!("Split commit {short_sha}?"),
            "The rebase stops at this commit with its changes unstaged. Commit them in as many pieces as you like, then continue the rebase from the banner above the graph.",
            "Split Commit",
            window,
            cx,
            move |this, window, cx| {
                this.run_rebase_with_todo(
                    format!("Split commit {short_sha}"),
                    Some(base),
                    todo,
                    Some("git reset -q HEAD^"),
                    window,
                    cx,
                );
            },
        );
    }

    /// Why the staged changes can't be folded into the commit at `sha`, if
    /// they can't.
    fn fixup_blocker(&self, sha: Oid, cx: &App) -> Option<&'static str> {
        let repository = self.get_repository(cx)?;
        if !Self::has_staged_changes(repository.read(cx)) {
            return Some("Stage the changes to add to this commit first");
        }
        self.linear_history_to(sha, cx).err()
    }

    /// Commits the staged changes as a fixup of the commit at `sha` and
    /// squashes them into it.
    fn fixup_commit(&mut self, sha: Oid, window: &mut Window, cx: &mut Context<Self>) {
        if self.fixup_blocker(sha, cx).is_some() {
            return;
        }
        let Ok((commits, base)) = self.linear_history_to(sha, cx) else {
            return;
        };
        if commits.len() == 1 {
            self.run_git(
                vec![
                    "commit".to_string(),
                    "--amend".to_string(),
                    "--no-edit".to_string(),
                ],
                window,
                cx,
            );
            return;
        }
        let short_sha = sha.display_short();
        let base = base.map_or_else(|| "--root".to_string(), |base| base.to_string());
        self.confirm_then(
            format!("Add the staged changes to commit {short_sha}?"),
            REWRITE_DETAIL,
            "Add to Commit",
            window,
            cx,
            move |this, window, cx| {
                this.run_git_script(
                    format!("Fixup commit {short_sha}"),
                    r#"git commit -q --fixup="$1" && GIT_SEQUENCE_EDITOR=true git rebase -i --autostash --autosquash "$2""#,
                    vec![sha.to_string(), base],
                    HashMap::default(),
                    window,
                    cx,
                );
            },
        );
    }

    fn open_interactive_rebase(&mut self, sha: Oid, window: &mut Window, cx: &mut Context<Self>) {
        let Ok((commits, base)) = self.linear_history_to(sha, cx) else {
            return;
        };
        let messages = self.load_commit_messages(commits.clone(), cx);
        let git_graph = cx.weak_entity();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let messages = messages.await?;
            let commits = commits
                .into_iter()
                .zip(messages)
                .map(|(sha, message)| {
                    let subject = message.lines().next().unwrap_or_default().to_string();
                    (sha, SharedString::from(subject))
                })
                .collect::<Vec<_>>();
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    InteractiveRebaseModal::new(
                        commits,
                        Box::new(move |todo, window, cx| {
                            git_graph
                                .update(cx, |this, cx| {
                                    this.run_rebase_with_todo(
                                        "Interactive rebase".to_string(),
                                        base,
                                        todo,
                                        None,
                                        window,
                                        cx,
                                    );
                                })
                                .log_err();
                        }),
                        window,
                        cx,
                    )
                });
            })
        })
        .detach_and_prompt_err(
            "Failed to load the commit messages",
            window,
            cx,
            |error, _, _| Some(format!("{error:#}")),
        );
    }

    /// Moves the current branch, or HEAD when detached, back to where its
    /// reflog says it was before its last change. `--keep` refuses rather
    /// than overwrite uncommitted changes to the files that differ.
    fn undo_last_ref_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let branch = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string());
        let (message, target) = match branch {
            Some(branch) => (
                format!("Move {branch} back to where it was before its last change?"),
                format!("{branch}@{{1}}"),
            ),
            None => (
                "Move HEAD back to where it was before its last change?".to_string(),
                "HEAD@{1}".to_string(),
            ),
        };
        self.confirm_and_run_git(
            message,
            "This undoes the last commit, amend, reset, rebase, merge or pull, using the reflog. Uncommitted changes are kept; if they touch files that would change, git refuses and nothing moves.",
            "Undo",
            vec!["reset".to_string(), "--keep".to_string(), target],
            window,
            cx,
        );
    }

    fn file_has_uncommitted_changes(&self, repo_path: &RepoPath, cx: &App) -> bool {
        self.get_repository(cx)
            .is_some_and(|repository| repository.read(cx).status_for_path(repo_path).is_some())
    }

    /// Puts the file in the work tree back to how it was at `revision`,
    /// deleting it when it didn't exist then, and leaves the result unstaged.
    fn restore_file_at(
        &mut self,
        repo_path: RepoPath,
        revision: String,
        revision_label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_name = repo_path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_default();
        let label = format!("Restore {file_name} to {revision_label}");
        let args = vec![repo_path.as_unix_str().to_string(), revision];
        if !self.file_has_uncommitted_changes(&repo_path, cx) {
            self.run_git_script(
                label,
                RESTORE_FILE_SCRIPT,
                args,
                HashMap::default(),
                window,
                cx,
            );
            return;
        }
        self.confirm_then(
            format!("Restore {file_name} to {revision_label}?"),
            "The file has uncommitted changes, which will be lost.",
            "Restore",
            window,
            cx,
            move |this, window, cx| {
                this.run_git_script(
                    label,
                    RESTORE_FILE_SCRIPT,
                    args,
                    HashMap::default(),
                    window,
                    cx,
                );
            },
        );
    }

    /// Applies the reverse of what the commit at `sha` did to the file, on
    /// top of the file as it is now, leaving the result unstaged.
    fn undo_file_changes_of_commit(
        &mut self,
        repo_path: RepoPath,
        sha: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_name = repo_path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_default();
        self.run_git_script(
            format!("Undo {} changes to {file_name}", sha.display_short()),
            UNDO_FILE_CHANGES_SCRIPT,
            vec![repo_path.as_unix_str().to_string(), sha.to_string()],
            HashMap::default(),
            window,
            cx,
        );
    }

    /// Why the file can't be taken out of the commit at `sha`, if it can't.
    /// Only HEAD is amended this way; older commits would need the change
    /// carried through a rebase.
    fn remove_file_from_commit_blocker(&self, sha: Oid, cx: &App) -> Option<&'static str> {
        if let Some(blocker) = self.rewrite_blocker() {
            return Some(blocker);
        }
        let repository = self.get_repository(cx)?;
        let repository = repository.read(cx);
        if Self::head_sha(repository).as_deref() != Some(sha.to_string().as_str()) {
            return Some("Only the checked-out commit (HEAD) can have files taken out");
        }
        if Self::has_staged_changes(repository) {
            return Some("Unstage your changes first, or they would be added to the commit");
        }
        None
    }

    fn remove_file_from_head_commit(
        &mut self,
        repo_path: RepoPath,
        sha: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.remove_file_from_commit_blocker(sha, cx).is_some() {
            return;
        }
        let file_name = repo_path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_default();
        self.run_git_script(
            format!("Remove {file_name} from the last commit"),
            REMOVE_FILE_FROM_HEAD_SCRIPT,
            vec![repo_path.as_unix_str().to_string()],
            HashMap::default(),
            window,
            cx,
        );
    }

    fn open_file_history(&self, repo_path: RepoPath, window: &mut Window, cx: &mut App) {
        let workspace = self.workspace.clone();
        let git_store = self.git_store.clone();
        let repo_id = self.repo_id;
        // Opening another graph tab updates this one, and callers are inside
        // an update of it.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    open_or_reuse_graph(
                        workspace,
                        repo_id,
                        git_store,
                        LogSource::Path(repo_path),
                        None,
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }

    fn open_project_file(&self, repo_path: &RepoPath, window: &mut Window, cx: &mut App) {
        let Some(project_path) = self
            .get_repository(cx)
            .and_then(|repository| repository.read(cx).repo_path_to_project_path(repo_path, cx))
        else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .open_path(project_path, None, true, window, cx)
                        .detach_and_log_err(cx);
                })
                .log_err();
        });
    }

    fn changed_file_context_menu(
        &self,
        entry: ChangedFileEntry,
        sha: Oid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let git_graph = cx.entity();
        let repository = self.get_repository(cx);
        let workspace = self.workspace.clone();
        let short_sha = sha.display_short();
        let repo_path = entry.repo_path.clone();
        let added_in_commit = entry.status.is_created();
        let deleted_in_commit = entry.status.is_deleted();
        let remove_blocker = self.remove_file_from_commit_blocker(sha, cx);
        let absolute_path = repository.as_ref().map(|repository| {
            repository
                .read(cx)
                .work_directory_abs_path
                .join(repo_path.as_std_path())
        });

        ContextMenu::build(window, cx, move |menu, window, _| {
            let restore = |revision: String, revision_label: String| {
                let repo_path = repo_path.clone();
                window.handler_for(&git_graph, move |this, window, cx| {
                    this.restore_file_at(
                        repo_path.clone(),
                        revision.clone(),
                        revision_label.clone(),
                        window,
                        cx,
                    );
                })
            };

            menu.entry("View Changes", None, {
                let entry = entry.clone();
                let git_graph = git_graph.downgrade();
                let repository = repository.as_ref().map(|repository| repository.downgrade());
                let workspace = workspace.clone();
                let sha = SharedString::from(sha.to_string());
                move |window, cx| {
                    if let Some(repository) = &repository {
                        entry.open_in_commit_view(
                            &sha, &git_graph, repository, &workspace, window, cx,
                        );
                    }
                }
            })
            .item(
                ContextMenuEntry::new("Open File")
                    .disabled(deleted_in_commit)
                    .handler({
                        let repo_path = repo_path.clone();
                        window.handler_for(&git_graph, move |this, window, cx| {
                            this.open_project_file(&repo_path, window, cx);
                        })
                    }),
            )
            .entry("File History", None, {
                let repo_path = repo_path.clone();
                window.handler_for(&git_graph, move |this, window, cx| {
                    this.open_file_history(repo_path.clone(), window, cx);
                })
            })
            .item(
                ContextMenuEntry::new("Blame at This Commit")
                    .disabled(deleted_in_commit || repository.is_none())
                    .handler({
                        let repository = repository.clone();
                        let workspace = workspace.clone();
                        let repo_path = repo_path.clone();
                        move |window, cx| {
                            if let Some(repository) = repository.clone() {
                                crate::blame_ui::open_buffer_blame_at_revision(
                                    repository,
                                    workspace.clone(),
                                    repo_path.clone(),
                                    sha,
                                    window,
                                    cx,
                                );
                            }
                        }
                    }),
            )
            .separator()
            .entry(
                if deleted_in_commit {
                    "Delete File, as in This Commit…"
                } else {
                    "Restore File to This Commit…"
                },
                None,
                restore(sha.to_string(), short_sha.to_string()),
            )
            .entry(
                if added_in_commit {
                    "Delete File, as Before This Commit…"
                } else {
                    "Restore File to Before This Commit…"
                },
                None,
                restore(format!("{sha}^"), format!("before {short_sha}")),
            )
            .entry("Undo This Commit's Changes to File", None, {
                let repo_path = repo_path.clone();
                window.handler_for(&git_graph, move |this, window, cx| {
                    this.undo_file_changes_of_commit(repo_path.clone(), sha, window, cx);
                })
            })
            .item(blockable_entry(
                "Remove File from This Commit",
                remove_blocker,
                {
                    let repo_path = repo_path.clone();
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.remove_file_from_head_commit(repo_path.clone(), sha, window, cx);
                    })
                },
            ))
            .separator()
            .entry("Copy Relative Path", None, {
                let repo_path = repo_path.as_unix_str().to_string();
                move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(repo_path.clone()))
            })
            .when_some(absolute_path.clone(), |menu, absolute_path| {
                menu.entry("Copy Path", None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        absolute_path.to_string_lossy().into_owned(),
                    ))
                })
            })
        })
    }

    /// Builds the commit menu's git operations for the commit at `index`.
    /// `clicked_ref` is the ref chip the menu was opened from, if any, and is
    /// preferred as the merge and rebase target over the commit's other refs.
    fn git_operation_menu_entries(
        &self,
        index: usize,
        clicked_ref: Option<SharedString>,
        cx: &Context<Self>,
    ) -> Option<CommitMenuEntries> {
        let commit = self.graph_data.commits.get(index)?;
        let repository = self.get_repository(cx)?;
        let can_reword = self.reword_blocker(index, cx).is_none();
        let snapshot = repository.read(cx).snapshot();
        let sha = commit.data.sha;
        let sha_string = sha.to_string();
        let short_sha = sha.display_short();
        let current_branch: Option<SharedString> = snapshot
            .branch
            .as_ref()
            .map(|branch| SharedString::from(branch.name().to_string()));
        let is_head_commit = snapshot
            .head_commit
            .as_ref()
            .is_some_and(|head| head.sha.as_ref() == sha_string);

        // Branch decorations on this commit, each paired with the local branch
        // name `git switch` should be given: a remote branch is switched to by
        // its name without the remote, which git turns into a tracking branch.
        let branches: Vec<(SharedString, SharedString)> = commit
            .data
            .ref_names
            .iter()
            .filter(|decoration| !decoration.starts_with("tag: "))
            .filter_map(|decoration| Self::ref_name_from_decoration(decoration))
            .map(|name| {
                let local_name = snapshot
                    .branch_list
                    .iter()
                    .find(|branch| branch.name() == name.as_ref())
                    .filter(|branch| branch.is_remote())
                    .and_then(|branch| {
                        let remote = branch.remote_name()?;
                        name.strip_prefix(remote)?.strip_prefix('/')
                    })
                    .map(|local_name| SharedString::from(local_name.to_string()))
                    .unwrap_or_else(|| name.clone());
                (name, local_name)
            })
            .collect();

        let target: SharedString = clicked_ref
            .filter(|name| branches.iter().any(|(branch, _)| branch == name))
            .or_else(|| {
                branches
                    .iter()
                    .map(|(branch, _)| branch.clone())
                    .find(|branch| Some(branch) != current_branch.as_ref())
            })
            .unwrap_or_else(|| short_sha.clone().into());

        let checkout_targets: Vec<SharedString> = branches
            .iter()
            .map(|(_, local_name)| local_name.clone())
            .filter(|local_name| Some(local_name) != current_branch.as_ref())
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect();

        // Every entry here moves HEAD or rewrites history, and only one such
        // command runs at a time.
        let history_blocker = self.history_action_blocker();
        let can_reword = can_reword && history_blocker.is_none();
        let rewrite_blocker = history_blocker.or(self.linear_history_to(sha, cx).err());
        let fixup_blocker = history_blocker.or(self.fixup_blocker(sha, cx));
        let split_blocker = history_blocker.or(self.split_blocker(sha, cx));
        let undo_commit_blocker = history_blocker.or(self.rewrite_blocker()).or_else(|| {
            commit
                .data
                .parents
                .is_empty()
                .then_some("The first commit of the repository can't be undone this way")
        });
        let bisecting = self.operation_in_progress == Some(OperationInProgress::Bisect);
        let weak_git_graph = cx.weak_entity();
        let workspace = self.workspace.clone();

        Some(Box::new(
            move |mut menu: ContextMenu, window: &mut Window| {
                let Some(git_graph) = weak_git_graph.upgrade() else {
                    return menu;
                };
                let run_handler = |args: Vec<&str>| {
                    let args = args.into_iter().map(str::to_string).collect::<Vec<_>>();
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.run_git(args.clone(), window, cx);
                    })
                };
                let run = |label: SharedString, args: Vec<&str>| {
                    blockable_entry(label, history_blocker, run_handler(args))
                };

                for local_name in &checkout_targets {
                    menu = menu.item(run(
                        format!("Checkout {local_name}").into(),
                        vec!["switch", local_name],
                    ));
                }
                menu = menu
                    .item(run(
                        "Checkout Commit (Detached HEAD)".into(),
                        vec!["switch", "--detach", &sha_string],
                    ))
                    .entry("Create Branch Here…", None, {
                        let repository = repository.clone();
                        move |window, cx| {
                            workspace
                                .update(cx, |workspace, cx| {
                                    create_branch_at_commit(
                                        sha,
                                        repository.clone(),
                                        workspace,
                                        window,
                                        cx,
                                    );
                                })
                                .log_err();
                        }
                    });

                if !is_head_commit {
                    menu = menu.separator();
                    if let Some(current_branch) = &current_branch {
                        menu = menu
                            .item(run(
                                format!("Merge {target} into {current_branch}").into(),
                                vec!["merge", "--no-edit", &target],
                            ))
                            .item(run(
                                format!("Rebase {current_branch} onto {target}").into(),
                                vec!["rebase", &target],
                            ));
                    }
                    menu = menu
                        .item(run(
                            "Cherry-pick Commit".into(),
                            vec!["cherry-pick", &sha_string],
                        ))
                        .item(run(
                            "Revert Commit".into(),
                            vec!["revert", "--no-edit", &sha_string],
                        ));
                } else {
                    menu = menu
                        .separator()
                        .item(
                            ContextMenuEntry::new("Reword Commit…")
                                .disabled(!can_reword)
                                .handler(window.handler_for(
                                    &git_graph,
                                    move |this, window, cx| {
                                        this.reword_commit(index, window, cx);
                                    },
                                )),
                        )
                        .item(run(
                            "Revert Commit".into(),
                            vec!["revert", "--no-edit", &sha_string],
                        ));
                }

                let handler = |f: fn(&mut GitGraph, Oid, &mut Window, &mut Context<GitGraph>)| {
                    window.handler_for(&git_graph, move |this, window, cx| f(this, sha, window, cx))
                };
                menu = menu
                    .separator()
                    .item(blockable_entry(
                        "Interactive Rebase from Here…",
                        rewrite_blocker,
                        handler(GitGraph::open_interactive_rebase),
                    ))
                    .item(blockable_entry(
                        "Add Staged Changes to This Commit",
                        fixup_blocker,
                        handler(GitGraph::fixup_commit),
                    ))
                    .item(blockable_entry(
                        "Split Commit…",
                        split_blocker,
                        handler(GitGraph::split_commit),
                    ))
                    .item(blockable_entry(
                        "Drop Commit…",
                        rewrite_blocker,
                        handler(GitGraph::drop_commit),
                    ));
                if is_head_commit {
                    menu = menu
                        .item(blockable_entry(
                            "Undo Commit (Keep Changes)",
                            undo_commit_blocker,
                            run_handler(vec!["reset", "--soft", "HEAD^"]),
                        ))
                        .entry(
                            match &current_branch {
                                Some(branch) => format!("Undo Last Change to {branch}…"),
                                None => "Undo Last Change to HEAD…".to_string(),
                            },
                            None,
                            window.handler_for(&git_graph, |this, window, cx| {
                                this.undo_last_ref_change(window, cx);
                            }),
                        );
                }

                if bisecting {
                    menu = menu.separator();
                    for (label, verb) in [
                        ("Bisect: Mark as Good", "good"),
                        ("Bisect: Mark as Bad", "bad"),
                        ("Bisect: Skip", "skip"),
                    ] {
                        menu = menu.item(run(label.into(), vec!["bisect", verb, &sha_string]));
                    }
                } else if !is_head_commit {
                    menu = menu.separator().item(run(
                        "Bisect from Here (This Good, HEAD Bad)".into(),
                        vec!["bisect", "start", "HEAD", &sha_string],
                    ));
                }

                if let Some(current_branch) = current_branch.clone() {
                    let git_graph = git_graph.clone();
                    let sha_string = sha_string.clone();
                    menu = menu.submenu(
                        format!("Reset {current_branch} to Here"),
                        move |mut submenu, window, _| {
                            for (label, mode) in [
                                ("Soft (keep changes staged)", "--soft"),
                                ("Mixed (keep changes unstaged)", "--mixed"),
                            ] {
                                let args =
                                    vec!["reset".to_string(), mode.to_string(), sha_string.clone()];
                                submenu = submenu.item(blockable_entry(
                                    label,
                                    history_blocker,
                                    window.handler_for(&git_graph, move |this, window, cx| {
                                        this.run_git(args.clone(), window, cx);
                                    }),
                                ));
                            }
                            let args = vec![
                                "reset".to_string(),
                                "--hard".to_string(),
                                sha_string.clone(),
                            ];
                            let message = format!("Hard reset {current_branch} to {short_sha}?");
                            submenu.item(blockable_entry(
                                "Hard (discard all changes)…",
                                history_blocker,
                                window.handler_for(&git_graph, move |this, window, cx| {
                                    this.confirm_and_run_git(
                                        message.clone(),
                                        HARD_RESET_WARNING,
                                        "Hard Reset",
                                        args.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                            ))
                        },
                    );
                }

                menu
            },
        ))
    }

    fn branch_deletion(&self, name: &str, cx: &App) -> Option<BranchDeletion> {
        let snapshot = self.get_repository(cx)?.read(cx).snapshot();
        let is_current = snapshot
            .branch
            .as_ref()
            .is_some_and(|branch| branch.name() == name);
        let name_anchor_path = snapshot.main_worktree_abs_path();
        let worktree = snapshot
            .linked_worktrees()
            .iter()
            .find(|worktree| !worktree.is_main && worktree.branch_name() == Some(name))
            .map(|worktree| GraphWorktree {
                name: worktree
                    .directory_name(name_anchor_path, snapshot.path_style)
                    .into(),
                branch_name: Some(SharedString::from(name.to_string())),
                path: worktree.path.clone(),
            });
        Some(BranchDeletion {
            name: name.to_string(),
            is_current,
            worktree,
        })
    }

    /// The local branches pointing at the commit at `index`, so the commit's
    /// own menu can delete them without going through their ref chips.
    fn branch_deletions_at(&self, index: usize, cx: &App) -> Vec<BranchDeletion> {
        let Some(commit) = self.graph_data.commits.get(index) else {
            return Vec::new();
        };
        let Some(repository) = self.get_repository(cx) else {
            return Vec::new();
        };
        let snapshot = repository.read(cx).snapshot();
        commit
            .data
            .ref_names
            .iter()
            .filter(|decoration| !decoration.starts_with("tag: "))
            .filter_map(|decoration| Self::ref_name_from_decoration(decoration))
            .filter(|name| {
                !snapshot
                    .branch_list
                    .iter()
                    .any(|branch| branch.is_remote() && branch.name() == name.as_ref())
            })
            .filter_map(|name| self.branch_deletion(&name, cx))
            .collect()
    }

    /// Adds the entries that delete `deletion`'s branch. `include_name` puts the
    /// branch name in the labels, for menus that aren't about a single branch.
    fn add_branch_deletion_entries(
        menu: ContextMenu,
        deletion: BranchDeletion,
        include_name: bool,
        git_graph: &Entity<GitGraph>,
        window: &mut Window,
    ) -> ContextMenu {
        let BranchDeletion {
            name,
            is_current,
            worktree,
        } = deletion;
        let label = |label: &str| -> String {
            if include_name {
                format!("{label} {name}")
            } else {
                label.to_string()
            }
        };
        let delete_label = label("Delete Branch");
        let force_delete_label = format!("{}…", label("Force Delete Branch"));
        let remove_worktree_label = format!("{}…", label("Remove Worktree and Delete Branch"));

        // Git refuses to delete the checked-out branch, or one checked out in
        // another worktree, so offer those disabled rather than let the
        // command fail in a terminal.
        let is_blocked = is_current || worktree.is_some();
        let delete_name = name.clone();
        let force_delete_name = name.clone();
        let force_delete_message = format!("Force delete branch {name}?");
        let menu = menu
            .item(
                ContextMenuEntry::new(delete_label)
                    .disabled(is_blocked)
                    .handler(window.handler_for(git_graph, move |this, window, cx| {
                        this.delete_branch(delete_name.clone(), false, window, cx);
                    })),
            )
            .item(
                ContextMenuEntry::new(force_delete_label)
                    .disabled(is_blocked)
                    .handler(window.handler_for(git_graph, move |_, window, cx| {
                        let answer = window.prompt(
                            PromptLevel::Warning,
                            &force_delete_message,
                            Some(FORCE_DELETE_BRANCH_DETAIL),
                            &["Delete", "Cancel"],
                            cx,
                        );
                        let branch_name = force_delete_name.clone();
                        cx.spawn_in(window, async move |this, cx| {
                            if answer.await != Ok(0) {
                                return;
                            }
                            this.update_in(cx, |this, window, cx| {
                                this.delete_branch(branch_name, true, window, cx);
                            })
                            .log_err();
                        })
                        .detach();
                    })),
            );
        let Some(worktree) = worktree.filter(|_| !is_current) else {
            return menu;
        };
        // Menus that name the branch list the commit's worktrees separately.
        let menu = if include_name {
            menu
        } else {
            Self::add_worktree_removal_entry(menu, worktree.clone(), false, git_graph, window)
        };
        menu.entry(
            remove_worktree_label,
            None,
            window.handler_for(git_graph, move |this, window, cx| {
                this.remove_worktree_and_delete_branch(
                    name.clone(),
                    worktree.path.clone(),
                    window,
                    cx,
                );
            }),
        )
    }

    fn switch_to_worktree(worktree: &GraphWorktree, window: &mut Window, cx: &mut App) {
        window.dispatch_action(
            Box::new(zed_actions::SwitchWorktree {
                path: worktree.path.clone(),
                display_name: worktree.name.to_string(),
            }),
            cx,
        );
    }

    fn deploy_worktree_context_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        worktrees: Vec<GraphWorktree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let git_graph = cx.entity();
        let context_menu = ContextMenu::build(window, cx, move |mut menu, window, _| {
            if let [worktree] = worktrees.as_slice() {
                menu = menu.header(format!("Worktree {}", worktree.name));
                return Self::add_worktree_entries(menu, worktree.clone(), &git_graph, window);
            }
            menu = menu.header("Worktrees");
            for worktree in worktrees.iter().cloned() {
                let git_graph = git_graph.clone();
                menu = menu.submenu(worktree.name.clone(), move |submenu, window, _| {
                    Self::add_worktree_entries(submenu, worktree.clone(), &git_graph, window)
                });
            }
            menu
        });
        self.set_context_menu(context_menu, position, Some(index), window, cx);
    }

    /// The menu of an "Uncommitted Changes" row. Only a linked worktree can be
    /// removed, so neither the graph's own row nor the main checkout's offers it.
    fn deploy_uncommitted_row_context_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.graph_data.uncommitted_rows.get(index).cloned() else {
            return;
        };
        let worktree = row.worktree.as_ref().and_then(|path| {
            let repository = self.get_repository(cx)?.read(cx);
            let worktree = repository
                .linked_worktrees()
                .iter()
                .find(|worktree| &worktree.path == path)?;
            let graph_worktree = GraphWorktree {
                name: worktree
                    .directory_name(repository.main_worktree_abs_path(), repository.path_style)
                    .into(),
                branch_name: worktree
                    .branch_name()
                    .map(|branch| SharedString::from(branch.to_string())),
                path: worktree.path.clone(),
            };
            Some((
                graph_worktree,
                worktree.is_main,
                self.worktree_row_label(path, cx),
            ))
        });
        let git_graph = cx.entity();
        let context_menu = ContextMenu::build(window, cx, move |menu, window, _| {
            let menu = menu
                .when_some(worktree.as_ref(), |menu, (_, _, label)| {
                    menu.header(format!("Worktree {label}"))
                })
                .entry("Open Changes", None, {
                    let worktree = row.worktree.clone();
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.with_uncommitted_repository(
                            worktree.clone(),
                            window,
                            cx,
                            |this, repository, window, cx| {
                                this.open_uncommitted_diff(Some(repository), window, cx)
                            },
                        );
                    })
                })
                .entry("Stash All", None, {
                    let worktree = row.worktree.clone();
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.with_uncommitted_repository(
                            worktree.clone(),
                            window,
                            cx,
                            |this, repository, window, cx| {
                                with_git_panel(
                                    &this.workspace,
                                    Some(repository),
                                    window,
                                    cx,
                                    |panel, repository, window, cx| {
                                        panel.stash_all_in(repository, window, cx)
                                    },
                                )
                            },
                        );
                    })
                });
            let Some((worktree, is_main, _)) = worktree else {
                return menu;
            };
            let menu = menu.separator().entry("Copy Path", None, {
                let path = worktree.path.to_string_lossy().into_owned();
                move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
            });
            if is_main {
                return menu.entry("Switch to Worktree", None, move |window, cx| {
                    Self::switch_to_worktree(&worktree, window, cx);
                });
            }
            let menu = Self::add_worktree_entries(menu, worktree.clone(), &git_graph, window);
            let Some(branch_name) = worktree.branch_name else {
                return menu;
            };
            menu.entry(
                "Remove Worktree and Delete Branch…",
                None,
                window.handler_for(&git_graph, move |this, window, cx| {
                    this.remove_worktree_and_delete_branch(
                        branch_name.to_string(),
                        worktree.path.clone(),
                        window,
                        cx,
                    );
                }),
            )
        });
        self.set_context_menu(context_menu, position, Some(index), window, cx);
    }

    fn add_worktree_entries(
        menu: ContextMenu,
        worktree: GraphWorktree,
        git_graph: &Entity<GitGraph>,
        window: &mut Window,
    ) -> ContextMenu {
        let switch_worktree = worktree.clone();
        let menu = menu.entry("Switch to Worktree", None, move |window, cx| {
            Self::switch_to_worktree(&switch_worktree, window, cx);
        });
        Self::add_worktree_removal_entry(menu, worktree, false, git_graph, window)
    }

    /// Adds the entry that removes `worktree`. `include_name` puts the
    /// worktree's name in the label, for menus that aren't about a single
    /// worktree.
    fn add_worktree_removal_entry(
        menu: ContextMenu,
        worktree: GraphWorktree,
        include_name: bool,
        git_graph: &Entity<GitGraph>,
        window: &mut Window,
    ) -> ContextMenu {
        let label = if include_name {
            format!("Remove Worktree {}…", worktree.name)
        } else {
            "Remove Worktree…".to_string()
        };
        menu.entry(
            label,
            None,
            window.handler_for(git_graph, move |this, window, cx| {
                this.remove_worktree(worktree.clone(), window, cx);
            }),
        )
    }

    /// What the confirmation of a worktree's removal says: what is lost, then
    /// `consequence`, then whether the worktree is locked, since the removal
    /// overrides the lock.
    fn worktree_removal_detail(&self, path: &Path, consequence: &str, cx: &App) -> String {
        let losses = match self.worktree_changed_file_count(path, cx) {
            0 => "any uncommitted changes in it".to_string(),
            1 => "1 uncommitted file in it".to_string(),
            count => format!("{count} uncommitted files in it"),
        };
        let mut detail = format!(
            "The worktree at {} is deleted along with {losses}{consequence}",
            path.display()
        );
        let locked = self.get_repository(cx).and_then(|repository| {
            repository
                .read(cx)
                .linked_worktrees()
                .iter()
                .find(|worktree| worktree.path == path)
                .and_then(|worktree| worktree.locked.clone())
        });
        if let Some(reason) = locked {
            detail.push_str("\n\nThis worktree is locked");
            if !reason.is_empty() {
                detail.push_str(&format!(" ({reason})"));
            }
            detail.push_str(". An agent may still be working in it.");
        }
        detail
    }

    fn remove_worktree(
        &mut self,
        worktree: GraphWorktree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let consequence = match &worktree.branch_name {
            Some(branch_name) => format!(". Its branch {branch_name} is kept."),
            None => ".".to_string(),
        };
        let detail = self.worktree_removal_detail(&worktree.path, &consequence, cx);
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove worktree {}?", worktree.name),
            Some(&detail),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let key = format!("worktree remove {}", worktree.path.display());
            let Some((overlay_id, removal)) = this
                .update(cx, |this, cx| {
                    let overlay = RefOverlay {
                        hidden_worktrees: vec![worktree.path.clone()],
                        ..RefOverlay::default()
                    };
                    let label = format!("git worktree remove {}", worktree.name).into();
                    let overlay_id = this.begin_git_action(key.clone(), label, overlay, cx)?;
                    let removal = repository.update(cx, |repository, _| {
                        repository.remove_worktree(worktree.path.clone(), true)
                    });
                    Some((overlay_id, removal))
                })
                .ok()
                .flatten()
            else {
                return;
            };
            let result = removal
                .await
                .unwrap_or_else(|_| Err(anyhow!("the git job was canceled")));
            this.update(cx, |this, cx| {
                this.end_git_action(&key, overlay_id, result, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Deletes a local branch through the repository rather than a terminal
    /// task, which would first have to start a shell. Git's refusal to delete
    /// an unmerged branch without `force` is shown as the error.
    fn delete_branch(
        &mut self,
        branch_name: String,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let key = format!("branch delete {branch_name}");
        let overlay = RefOverlay {
            hidden: vec![branch_name.clone().into()],
            ..RefOverlay::default()
        };
        let label = format!("git branch -d {branch_name}").into();
        let Some(overlay_id) = self.begin_git_action(key.clone(), label, overlay, cx) else {
            return;
        };
        let delete = repository.update(cx, |repository, _| {
            repository.delete_branch(false, branch_name, force)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = delete
                .await
                .unwrap_or_else(|_| Err(anyhow!("the git job was canceled")));
            this.update(cx, |this, cx| {
                this.end_git_action(&key, overlay_id, result, cx);
            })
            .ok();
        })
        .detach();
    }

    fn remove_worktree_and_delete_branch(
        &mut self,
        branch_name: String,
        worktree_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let detail = self.worktree_removal_detail(
            &worktree_path,
            ", and the branch is deleted even if it hasn't been merged.",
            cx,
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove the worktree and delete branch {branch_name}?"),
            Some(&detail),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let key = format!("worktree remove {}", worktree_path.display());
            let Some(overlay_id) = this
                .update(cx, |this, cx| {
                    let overlay = RefOverlay {
                        hidden: vec![branch_name.clone().into()],
                        hidden_worktrees: vec![worktree_path.clone()],
                        ..RefOverlay::default()
                    };
                    let label = format!("git worktree remove and git branch -D {branch_name}");
                    this.begin_git_action(key.clone(), label.into(), overlay, cx)
                })
                .ok()
                .flatten()
            else {
                return;
            };
            let result = async {
                repository
                    .update(cx, |repository, _| {
                        repository.remove_worktree(worktree_path, true)
                    })
                    .await??;
                repository
                    .update(cx, |repository, _| {
                        repository.delete_branch(false, branch_name, true)
                    })
                    .await??;
                anyhow::Ok(())
            }
            .await;
            this.update(cx, |this, cx| {
                this.end_git_action(&key, overlay_id, result, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Branch and tag management for the ref chip `decoration`: rename, delete,
    /// push and set the upstream of a branch, and push or delete a tag. Remote
    /// branches can only be deleted on their remote.
    fn ref_management_menu_entries(
        &self,
        decoration: &str,
        cx: &Context<Self>,
    ) -> Option<CommitMenuEntries> {
        let repository = self.get_repository(cx)?;
        let snapshot = repository.read(cx).snapshot();
        let remotes: Vec<String> = self
            .remote_names
            .iter()
            .cloned()
            .chain(
                snapshot
                    .branch_list
                    .iter()
                    .filter_map(|branch| branch.remote_name())
                    .map(str::to_string),
            )
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect();

        let kind = if let Some(tag) = decoration.strip_prefix("tag: ") {
            RefKind::Tag(tag.to_string())
        } else {
            let name = Self::ref_name_from_decoration(decoration)?;
            match snapshot
                .branch_list
                .iter()
                .find(|branch| branch.name() == name.as_ref())
            {
                Some(branch) if branch.is_remote() => {
                    let remote = branch.remote_name()?;
                    RefKind::RemoteBranch {
                        remote: remote.to_string(),
                        name: name.strip_prefix(remote)?.strip_prefix('/')?.to_string(),
                    }
                }
                Some(branch) => RefKind::LocalBranch {
                    name: name.to_string(),
                    upstream: branch
                        .upstream
                        .as_ref()
                        .map(|upstream| upstream.ref_name.to_string()),
                },
                None => RefKind::LocalBranch {
                    name: name.to_string(),
                    upstream: None,
                },
            }
        };
        let remote_branch_names: Vec<String> = snapshot
            .branch_list
            .iter()
            .filter(|branch| branch.is_remote())
            .map(|branch| branch.name().to_string())
            .collect();

        let branch_deletion = match &kind {
            RefKind::LocalBranch { name, .. } => self.branch_deletion(name, cx),
            RefKind::Tag(_) | RefKind::RemoteBranch { .. } => None,
        };
        let weak_git_graph = cx.weak_entity();
        let workspace = self.workspace.clone();
        let running = self.running_git_action_keys();

        Some(Box::new(
            move |mut menu: ContextMenu, window: &mut Window| {
                let Some(git_graph) = weak_git_graph.upgrade() else {
                    return menu;
                };
                let blocker = |args: &[String]| {
                    running
                        .contains(&git_action_key(args))
                        .then_some(GIT_ACTION_RUNNING)
                };
                let run = |label: SharedString, args: Vec<String>| {
                    blockable_entry(
                        label,
                        blocker(&args),
                        window.handler_for(&git_graph, move |this, window, cx| {
                            this.run_git(args.clone(), window, cx);
                        }),
                    )
                };
                let confirm = |label: SharedString,
                               message: String,
                               detail: &'static str,
                               args: Vec<String>| {
                    blockable_entry(
                        label,
                        blocker(&args),
                        window.handler_for(&git_graph, move |this, window, cx| {
                            this.confirm_and_run_git(
                                message.clone(),
                                detail,
                                "Delete",
                                args.clone(),
                                window,
                                cx,
                            );
                        }),
                    )
                };
                let strings = |args: &[&str]| -> Vec<String> {
                    args.iter().map(|arg| arg.to_string()).collect()
                };

                match kind {
                    RefKind::Tag(tag) => {
                        let tag_ref = format!("refs/tags/{tag}");
                        for remote in &remotes {
                            menu = menu.item(run(
                                format!("Push Tag to {remote}").into(),
                                strings(&["push", remote, &tag_ref]),
                            ));
                        }
                        menu = menu.item(confirm(
                            "Delete Tag…".into(),
                            format!("Delete tag {tag}?"),
                            LOCAL_TAG_DELETE_DETAIL,
                            strings(&["tag", "-d", &tag]),
                        ));
                        for remote in &remotes {
                            menu = menu.item(confirm(
                                format!("Delete Tag from {remote}…").into(),
                                format!("Delete tag {tag} from {remote}?"),
                                REMOTE_DELETE_DETAIL,
                                strings(&["push", remote, "--delete", &tag_ref]),
                            ));
                        }
                    }
                    RefKind::LocalBranch { name, upstream } => {
                        menu = menu.entry("Rename Branch…", None, {
                            let name = name.clone();
                            move |window, cx| {
                                workspace
                                    .update(cx, |workspace, cx| {
                                        rename_branch_modal(
                                            name.clone(),
                                            repository.clone(),
                                            workspace,
                                            window,
                                            cx,
                                        );
                                    })
                                    .log_err();
                            }
                        });
                        for remote in &remotes {
                            menu = menu.item(run(
                                format!("Push to {remote}").into(),
                                strings(&["push", "-u", remote, &name]),
                            ));
                        }
                        for remote in &remotes {
                            let remote_branch = format!("{remote}/{name}");
                            let already_tracking = upstream.as_deref()
                                == Some(format!("refs/remotes/{remote_branch}").as_str());
                            if already_tracking || !remote_branch_names.contains(&remote_branch) {
                                continue;
                            }
                            menu = menu.item(run(
                                format!("Set Upstream to {remote_branch}").into(),
                                strings(&[
                                    "branch",
                                    &format!("--set-upstream-to={remote_branch}"),
                                    &name,
                                ]),
                            ));
                        }
                        if let Some(deletion) = branch_deletion {
                            menu = Self::add_branch_deletion_entries(
                                menu, deletion, false, &git_graph, window,
                            );
                        }
                    }
                    RefKind::RemoteBranch { remote, name } => {
                        menu = menu.item(confirm(
                            format!("Delete {name} from {remote}…").into(),
                            format!("Delete branch {name} from {remote}?"),
                            REMOTE_DELETE_DETAIL,
                            strings(&["push", &remote, "--delete", &name]),
                        ));
                    }
                }
                menu
            },
        ))
    }

    /// Opens the menu for a branch chip dropped on the commit at `target_idx`:
    /// merge it into the current branch when dropped on HEAD, rebase it onto the
    /// commit, or move it there.
    fn deploy_ref_drop_menu(
        &mut self,
        position: Point<Pixels>,
        target_idx: usize,
        decoration: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dragged) = Self::ref_name_from_decoration(&decoration) else {
            return;
        };
        if self.is_uncommitted_row(target_idx) {
            return;
        }
        let Some(target) = self.graph_data.commits.get(target_idx) else {
            return;
        };
        if target
            .data
            .ref_names
            .iter()
            .any(|name| Self::ref_name_from_decoration(name).as_ref() == Some(&dragged))
        {
            return;
        }
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let snapshot = repository.read(cx).snapshot();
        let sha = target.data.sha.to_string();
        let short_sha = target.data.sha.display_short();
        let current_branch = snapshot
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string());
        let dragged_is_remote = snapshot
            .branch_list
            .iter()
            .any(|branch| branch.is_remote() && branch.name() == dragged.as_ref());
        let target_is_head = snapshot
            .head_commit
            .as_ref()
            .is_some_and(|head| head.sha.as_ref() == sha);
        let target_label: String = target
            .data
            .ref_names
            .iter()
            .filter(|name| !name.starts_with("tag: "))
            .find_map(|name| Self::ref_name_from_decoration(name))
            .map(|name| name.to_string())
            .unwrap_or_else(|| short_sha.clone());
        let dragged = dragged.to_string();
        let is_current = current_branch.as_deref() == Some(dragged.as_str());

        let git_graph = cx.entity();
        let running = self.running_git_action_keys();
        let context_menu = ContextMenu::build(window, cx, move |mut menu, window, _| {
            let blocker = |args: &[String]| {
                running.contains(&git_action_key(args)).then(|| {
                    if git_action_key(args) == HISTORY_GIT_ACTION {
                        HISTORY_ACTION_RUNNING
                    } else {
                        GIT_ACTION_RUNNING
                    }
                })
            };
            let run = |label: SharedString, args: Vec<String>| {
                blockable_entry(
                    label,
                    blocker(&args),
                    window.handler_for(&git_graph, move |this, window, cx| {
                        this.run_git(args.clone(), window, cx);
                    }),
                )
            };
            let strings =
                |args: &[&str]| -> Vec<String> { args.iter().map(|arg| arg.to_string()).collect() };

            menu = menu.header(format!("Drop {dragged} on {target_label}"));
            if let Some(current_branch) = current_branch.as_deref()
                && target_is_head
                && !is_current
            {
                menu = menu.item(run(
                    format!("Merge {dragged} into {current_branch}").into(),
                    strings(&["merge", "--no-edit", &dragged]),
                ));
            }
            if !dragged_is_remote {
                menu = menu.item(run(
                    format!("Rebase {dragged} onto {target_label}").into(),
                    strings(&["rebase", &sha, &dragged]),
                ));
                if is_current {
                    let message = format!("Hard reset {dragged} to {short_sha}?");
                    let args = strings(&["reset", "--hard", &sha]);
                    menu = menu.item(blockable_entry(
                        format!("Reset {dragged} to Here…"),
                        blocker(&args),
                        window.handler_for(&git_graph, move |this, window, cx| {
                            this.confirm_and_run_git(
                                message.clone(),
                                HARD_RESET_WARNING,
                                "Hard Reset",
                                args.clone(),
                                window,
                                cx,
                            );
                        }),
                    ));
                } else {
                    menu = menu.item(run(
                        format!("Move {dragged} Here").into(),
                        strings(&["branch", "-f", &dragged, &sha]),
                    ));
                }
            }
            menu
        });
        self.set_context_menu(context_menu, position, Some(target_idx), window, cx);
    }
    fn deploy_multi_selection_context_menu(
        &mut self,
        position: Point<Pixels>,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commit_count = self.selected_commit_count();
        let can_compare = self.selected_comparison().is_some();
        let can_squash = self.squash_base(cx).is_ok();
        let git_graph = cx.entity();
        let context_menu = ContextMenu::build(window, cx, move |menu, window, _| {
            menu.header(format!("{commit_count} Commits"))
                .when(can_compare, |menu| {
                    menu.entry(
                        "Compare Commits",
                        None,
                        window.handler_for(&git_graph, |this, window, cx| {
                            this.compare_selected_commits(window, cx);
                        }),
                    )
                    .separator()
                })
                .item(
                    ContextMenuEntry::new(format!("Squash {commit_count} Commits…"))
                        .disabled(!can_squash)
                        .handler(window.handler_for(&git_graph, |this, window, cx| {
                            this.squash_selection(window, cx);
                        })),
                )
                .entry(
                    format!("Cherry-pick {commit_count} Commits"),
                    None,
                    window.handler_for(&git_graph, |this, window, cx| {
                        this.cherry_pick_selection(window, cx);
                    }),
                )
                .entry(
                    format!("Revert {commit_count} Commits"),
                    None,
                    window.handler_for(&git_graph, |this, window, cx| {
                        this.revert_selection(window, cx);
                    }),
                )
                .separator()
                .entry(
                    "Copy SHAs",
                    None,
                    window.handler_for(&git_graph, |this, _, cx| {
                        this.copy_selected_commit_shas(cx);
                    }),
                )
        });
        self.set_context_menu(context_menu, position, Some(index), window, cx);
    }

    fn render_commit_detail_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.uncommitted_selected {
            return self.render_uncommitted_panel(window, cx);
        }
        if self.selected_commit_count() > 1 {
            return self.render_multi_selection_panel(window, cx);
        }

        let Some(selected_idx) = self.selected_entry_idx else {
            return self.render_uncommitted_panel(window, cx);
        };

        let Some(commit_entry) = self.graph_data.commits.get(selected_idx) else {
            return Empty.into_any_element();
        };

        let Some(repository) = self.get_repository(cx) else {
            return Empty.into_any_element();
        };

        let data = repository.update(cx, |repository, cx| {
            repository
                .fetch_commit_data(commit_entry.data.sha, false, cx)
                .clone()
        });

        let full_sha: SharedString = commit_entry.data.sha.to_string().into();
        let short_sha: SharedString = full_sha.chars().take(7).collect::<String>().into();
        let ref_names = self.shown_ref_names(commit_entry.data.sha, &commit_entry.data.ref_names);
        let commit_worktrees = self
            .worktrees_by_commit(cx)
            .remove(&commit_entry.data.sha)
            .unwrap_or_default();
        let unmatched_worktrees = commit_worktrees
            .iter()
            .filter(|worktree| {
                !ref_names.iter().any(|name| {
                    Self::worktree_for_ref(name, std::slice::from_ref(*worktree)).is_some()
                })
            })
            .cloned()
            .collect::<Vec<_>>();

        let head_branch_name: Option<SharedString> = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| SharedString::from(branch.name().to_string()));
        let ref_badges = Self::ref_badges(&ref_names, &self.known_remotes(cx));

        let accent_colors = cx.theme().accents();
        let accent_color = accent_colors
            .0
            .get(commit_entry.color_idx)
            .copied()
            .unwrap_or_else(|| accent_colors.0.first().copied().unwrap_or_default());

        let (author_name, author_email, commit_timestamp) = match &data {
            CommitDataState::Loaded(data) => (
                data.author_name.clone(),
                data.author_email.clone(),
                Some(data.commit_timestamp),
            ),
            CommitDataState::Loading(_) => ("Loading…".into(), "".into(), None),
        };

        let date_string = commit_timestamp
            .map(|timestamp| format_timestamp(timestamp, GitDateStyle::Absolute, cx))
            .unwrap_or_default();

        let remote = self.git_remote(cx);

        let avatar = {
            let author_email_for_avatar = if author_email.is_empty() {
                None
            } else {
                Some(author_email.clone())
            };

            CommitAvatar::new(&full_sha, author_email_for_avatar, remote.as_ref())
                .size(px(32.))
                .render(window, cx)
        };

        let changes = self.selected_commit_changes.as_ref();
        let changed_files_count = changes.map_or(0, |changes| changes.diff.files.len());
        let (total_lines_added, total_lines_removed) = changes.map_or((0, 0), |changes| {
            (changes.lines_added, changes.lines_removed)
        });
        let changed_file_entries =
            changes.map_or_else(Rc::default, |changes| changes.files_by_status.clone());
        let tree_entries: Rc<Vec<ChangedFileTreeEntry>> = match changes {
            Some(changes) if self.changed_files_view_mode.is_tree() => {
                changes.tree_entries(&self.changed_files_expanded_dirs)
            }
            _ => Rc::default(),
        };

        let is_tree_view = self.changed_files_view_mode.is_tree();
        let view_toggle = IconButton::new("toggle-changed-files-view", IconName::ListTree)
            .icon_size(IconSize::Small)
            .toggle_state(self.changed_files_view_mode.is_tree())
            .tooltip({
                let tooltip = if is_tree_view {
                    "Show Flat View"
                } else {
                    "Show Tree View"
                };
                move |_, cx| Tooltip::for_action(tooltip, &ToggleChangedFilesView, cx)
            })
            .on_click(cx.listener(|this, _, _window, cx| {
                this.changed_files_view_mode = this.changed_files_view_mode.toggled();
                this.changed_files_scroll_handle
                    .scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }));

        let metadata_collapsed = self.commit_details_metadata_collapsed;

        let header = h_flex()
            .w_full()
            .gap_2()
            .child(
                Disclosure::new("toggle-commit-metadata", !metadata_collapsed)
                    .tooltip({
                        let label = if metadata_collapsed {
                            "Show Commit Details"
                        } else {
                            "Hide Commit Details"
                        };
                        move |_window, cx: &mut App| Tooltip::simple(label, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.commit_details_metadata_collapsed =
                            !this.commit_details_metadata_collapsed;
                        cx.notify();
                    })),
            )
            .map(|this| {
                if metadata_collapsed {
                    this.child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .overflow_hidden()
                            .child(
                                Label::new(author_name.clone())
                                    .size(LabelSize::Small)
                                    .truncate(),
                            )
                            .child(
                                Label::new(short_sha.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                } else {
                    this.child(avatar).child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(Label::new(author_name.clone()).truncate())
                            .child(
                                Label::new(date_string)
                                    .color(Color::Muted)
                                    .size(LabelSize::Small)
                                    .truncate(),
                            ),
                    )
                }
            })
            .child(self.render_detail_panel_controls(true, cx));

        let metadata =
            v_flex()
                .w_full()
                .p_2()
                .gap_2()
                .child(header)
                .when(!metadata_collapsed, |this| {
                    this.children(
                        (!ref_badges.is_empty() || !unmatched_worktrees.is_empty()).then(|| {
                            h_flex()
                                .gap_1()
                                .flex_wrap()
                                .children(ref_badges.iter().map(|badge| {
                                    let is_head = Self::is_head_ref(
                                        badge.decoration.as_ref(),
                                        &head_branch_name,
                                    );
                                    self.render_ref_chip(
                                        badge,
                                        accent_color,
                                        is_head,
                                        false,
                                        Self::worktree_for_ref(
                                            &badge.decoration,
                                            &commit_worktrees,
                                        ),
                                        selected_idx,
                                        cx.theme().colors().editor_background,
                                        cx,
                                    )
                                }))
                                .children(unmatched_worktrees.iter().filter_map(|worktree| {
                                    self.render_worktree_chip(
                                        vec![worktree.clone()],
                                        accent_color,
                                        cx.theme().colors().editor_background,
                                        selected_idx,
                                        cx,
                                    )
                                }))
                        }),
                    )
                    .child(
                        // A wrapping row rather than a column: each of these is a short
                        // button, and stacking them cost three rows of panel height.
                        h_flex()
                            .ml_neg_1()
                            .flex_wrap()
                            .gap_x_2()
                            .gap_y_0p5()
                            .when(!author_email.is_empty(), |this| {
                                let copied_state: Entity<CopiedState> = window.use_keyed_state(
                                    "author-email-copy",
                                    cx,
                                    CopiedState::new,
                                );
                                let is_copied = copied_state.read(cx).is_copied();

                                let (icon, icon_color, tooltip_label) = if is_copied {
                                    (IconName::Check, Color::Success, "Email Copied!")
                                } else {
                                    (IconName::Envelope, Color::Muted, "Copy Email")
                                };

                                let copy_email = author_email.clone();
                                let author_email_for_tooltip = author_email.clone();

                                this.child(
                                    Button::new("author-email-copy", author_email.clone())
                                        .start_icon(
                                            Icon::new(icon).size(IconSize::Small).color(icon_color),
                                        )
                                        .label_size(LabelSize::Small)
                                        .truncate(true)
                                        .color(Color::Muted)
                                        .tooltip(move |_, cx| {
                                            Tooltip::with_meta(
                                                tooltip_label,
                                                None,
                                                author_email_for_tooltip.clone(),
                                                cx,
                                            )
                                        })
                                        .on_click(move |_, _, cx| {
                                            copied_state.update(cx, |state, _cx| {
                                                state.mark_copied();
                                            });
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_email.to_string(),
                                            ));
                                            let state_id = copied_state.entity_id();
                                            cx.spawn(async move |cx| {
                                                cx.background_executor()
                                                    .timer(COPIED_STATE_DURATION)
                                                    .await;
                                                cx.update(|cx| {
                                                    cx.notify(state_id);
                                                })
                                            })
                                            .detach();
                                        }),
                                )
                            })
                            .child({
                                let copy_sha = full_sha.clone();
                                let copied_state: Entity<CopiedState> =
                                    window.use_keyed_state("sha-copy", cx, CopiedState::new);
                                let is_copied = copied_state.read(cx).is_copied();

                                let (icon, icon_color, tooltip_label) = if is_copied {
                                    (IconName::Check, Color::Success, "Commit SHA Copied!")
                                } else {
                                    (IconName::Hash, Color::Muted, "Copy Commit SHA")
                                };

                                // The short SHA keeps the button on the shared row; the full
                                // one is still what gets copied and what the tooltip shows.
                                Button::new("sha-button", short_sha.clone())
                                    .start_icon(
                                        Icon::new(icon).size(IconSize::Small).color(icon_color),
                                    )
                                    .label_size(LabelSize::Small)
                                    .truncate(true)
                                    .color(Color::Muted)
                                    .tooltip({
                                        let full_sha = full_sha.clone();
                                        move |_, cx| {
                                            Tooltip::with_meta(
                                                tooltip_label,
                                                None,
                                                full_sha.clone(),
                                                cx,
                                            )
                                        }
                                    })
                                    .on_click(move |_, _, cx| {
                                        copied_state.update(cx, |state, _cx| {
                                            state.mark_copied();
                                        });
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_sha.to_string(),
                                        ));
                                        let state_id = copied_state.entity_id();
                                        cx.spawn(async move |cx| {
                                            cx.background_executor()
                                                .timer(COPIED_STATE_DURATION)
                                                .await;
                                            cx.update(|cx| {
                                                cx.notify(state_id);
                                            })
                                        })
                                        .detach();
                                    })
                            })
                            .when_some(remote.clone(), |this, remote| {
                                let provider_name = remote.host.name();
                                let icon = ui::git_hosting_provider_icon(provider_name.as_str());
                                let parsed_remote = ParsedGitRemote {
                                    owner: remote.owner.as_ref().into(),
                                    repo: remote.repo.as_ref().into(),
                                };
                                let params = BuildCommitPermalinkParams {
                                    sha: full_sha.as_ref(),
                                };
                                let url = remote
                                    .host
                                    .build_commit_permalink(&parsed_remote, params)
                                    .to_string();

                                this.child(
                                    Button::new(
                                        "view-on-provider",
                                        format!("View on {}", provider_name),
                                    )
                                    .start_icon(
                                        Icon::new(icon).size(IconSize::Small).color(Color::Muted),
                                    )
                                    .label_size(LabelSize::Small)
                                    .truncate(true)
                                    .color(Color::Muted)
                                    .on_click(
                                        move |_, _, cx| {
                                            cx.open_url(&url);
                                        },
                                    ),
                                )
                            }),
                    )
                });

        let details = v_flex()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(metadata)
            .child(Divider::horizontal())
            .child(self.render_commit_message(window, cx));

        let changed_files = v_flex()
            .min_w_0()
            .flex_1()
            .min_h(px(120.))
            .overflow_hidden()
            .child(
                h_flex()
                    .p_2()
                    .pr_3()
                    .pb_1()
                    .gap_1()
                    .w_full()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Label::new(format!(
                                    "{} Changed {}",
                                    changed_files_count,
                                    if changed_files_count == 1 {
                                        "File"
                                    } else {
                                        "Files"
                                    }
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            )
                            .child(Divider::vertical())
                            .child(view_toggle),
                    )
                    .child(DiffStat::new(
                        "commit-diff-stat",
                        total_lines_added,
                        total_lines_removed,
                    )),
            )
            .child(
                div()
                    .id("changed-files-container")
                    .flex_1()
                    .min_h_0()
                    .child({
                        let flat_entries = changed_file_entries;

                        let entry_count = if is_tree_view {
                            tree_entries.len()
                        } else {
                            flat_entries.len()
                        };
                        let commit_sha = full_sha.clone();
                        let repository = repository.downgrade();
                        let workspace = self.workspace.clone();
                        let git_graph = cx.weak_entity();
                        let indent_tree_entries = tree_entries.clone();

                        uniform_list(
                            "changed-files-list",
                            entry_count,
                            move |range, _window, cx| {
                                range
                                    .map(|ix| {
                                        if is_tree_view {
                                            match &tree_entries[ix] {
                                                ChangedFileTreeEntry::Directory(entry) => {
                                                    entry.render(ix, git_graph.clone(), cx)
                                                }
                                                ChangedFileTreeEntry::File(entry) => {
                                                    entry.entry.render(
                                                        ix,
                                                        entry.depth,
                                                        None,
                                                        commit_sha.clone(),
                                                        git_graph.clone(),
                                                        repository.clone(),
                                                        workspace.clone(),
                                                        cx,
                                                    )
                                                }
                                            }
                                        } else {
                                            let directory_label =
                                                (!flat_entries[ix].dir_path.is_empty())
                                                    .then(|| flat_entries[ix].dir_path.clone());
                                            flat_entries[ix].render(
                                                ix,
                                                0,
                                                directory_label,
                                                commit_sha.clone(),
                                                git_graph.clone(),
                                                repository.clone(),
                                                workspace.clone(),
                                                cx,
                                            )
                                        }
                                    })
                                    .collect()
                            },
                        )
                        .when(is_tree_view, |list| {
                            list.with_decoration(
                                ui::indent_guides(px(TREE_INDENT), IndentGuideColors::panel(cx))
                                    .with_left_offset(
                                        ui::LIST_ITEM_INDENT_GUIDE_LEFT_OFFSET - px(2.),
                                    )
                                    .with_compute_indents_fn(
                                        cx.entity(),
                                        move |_, range, _window, _cx| {
                                            range
                                                .map(|ix| match indent_tree_entries.get(ix) {
                                                    Some(ChangedFileTreeEntry::Directory(
                                                        entry,
                                                    )) => entry.depth,
                                                    Some(ChangedFileTreeEntry::File(entry)) => {
                                                        entry.depth
                                                    }
                                                    None => 0,
                                                })
                                                .collect()
                                        },
                                    ),
                            )
                        })
                        .size_full()
                        .track_scroll(&self.changed_files_scroll_handle)
                    })
                    .vertical_scrollbar_for(&self.changed_files_scroll_handle, window, cx),
            );

        let view_commit = h_flex().p_1p5().w_full().child(
            Button::new("view-commit", "View Commit")
                .full_width()
                .start_icon(
                    Icon::new(IconName::GitCommit)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .style(ButtonStyle::OutlinedGhost)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_selected_commit_view(window, cx);
                })),
        );

        self.detail_panel_container(cx)
            .map(|this| match self.commit_details_position {
                DetailPanelPosition::Right => this
                    .child(details)
                    .child(Divider::horizontal())
                    .child(changed_files)
                    .child(Divider::horizontal())
                    .child(view_commit),
                // A bottom panel is short and wide, so stacking metadata, message and
                // files left most of its width empty while the file list got squeezed
                // to a couple of rows. Side by side, each gets the full panel height.
                DetailPanelPosition::Bottom => this.child(
                    h_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .items_start()
                        .child(
                            details
                                .h_full()
                                .flex_basis(DefiniteLength::Fraction(0.45))
                                .flex_shrink_0(),
                        )
                        .child(Divider::vertical())
                        .child(
                            v_flex()
                                .h_full()
                                .flex_1()
                                .min_w_0()
                                .child(changed_files)
                                .child(Divider::horizontal())
                                .child(view_commit),
                        ),
                ),
            })
            .into_any_element()
    }

    /// The marker at the autoscroll anchor, plus the window-wide mouse
    /// listeners that end the autoscroll, wherever the pointer has gone.
    fn render_autoscroll_overlay(
        &self,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.weak_entity();
        let listeners = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.set_window_cursor_style(CursorStyle::ResizeUpDown);
                window.on_mouse_event({
                    let weak = weak.clone();
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        // The press only ends the autoscroll; it doesn't also
                        // select a commit or open a menu. A middle double-click,
                        // whose first press started the autoscroll, selects the
                        // author's commits from that day.
                        cx.stop_propagation();
                        weak.update(cx, |this, cx| {
                            this.stop_autoscroll(cx);
                            if event.button == MouseButton::Middle
                                && event.click_count >= 2
                                && let Some(row) =
                                    this.row_at_position(event.position.y, window, cx)
                            {
                                this.select_author_day(row, cx);
                            }
                        })
                        .ok();
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || event.button != MouseButton::Middle {
                        return;
                    }
                    weak.update(cx, |this, cx| {
                        if this
                            .autoscroll
                            .as_ref()
                            .is_some_and(|autoscroll| autoscroll.moved)
                        {
                            this.stop_autoscroll(cx);
                        }
                    })
                    .ok();
                });
            },
        )
        .absolute()
        .size_full();

        let size = px(24.);
        let marker = div()
            .size(size)
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().elevated_surface_background)
            .shadow_sm()
            .child(
                Icon::new(IconName::ChevronUpDown)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            );

        div().absolute().child(listeners).child(deferred(
            anchored()
                .position(anchor - point(size / 2., size / 2.))
                .child(marker),
        ))
    }

    fn render_graph_canvas(&self, window: &Window, cx: &mut Context<GitGraph>) -> impl IntoElement {
        let row_height = Self::row_height(window, cx);
        let visible_row_count = self.visible_row_count(window, cx);
        let table_state = self.table_interaction_state.read(cx);
        let viewport_height = table_state
            .scroll_handle
            .0
            .borrow()
            .last_item_size
            .map(|size| size.item.height)
            .unwrap_or(window.viewport_size().height);
        let loaded_commit_count = self.graph_data.commits.len();

        let content_height = row_height * loaded_commit_count;
        let max_scroll = (content_height - viewport_height).max(px(0.));
        let scroll_offset_y = (-table_state.scroll_offset().y).clamp(px(0.), max_scroll);

        let first_visible_row = (scroll_offset_y / row_height).floor() as usize;
        let vertical_scroll_offset = scroll_offset_y - (first_visible_row as f32 * row_height);

        let graph_content_width = self.graph_canvas_content_width();
        let last_visible_row = first_visible_row + visible_row_count + 1;

        let viewport_range = first_visible_row.min(loaded_commit_count.saturating_sub(1))
            ..(last_visible_row).min(loaded_commit_count);
        let rows = self.graph_data.commits[viewport_range.clone()].to_vec();
        let worktree_commits: HashSet<Oid> = self.worktrees_by_commit(cx).into_keys().collect();
        let uncommitted_chip_rows: HashSet<usize> = (0..self.graph_data.uncommitted_row_count)
            .filter(|row| self.uncommitted_row_chip(*row, cx).is_some())
            .collect();
        let commit_lines = self.graph_data.lines_crossing(&viewport_range);

        let mut lines: BTreeMap<usize, Vec<_>> = BTreeMap::new();

        let hovered_entry_idx = self.hovered_entry_idx;
        let selected_rows = self.selected_rows();
        let context_menu_target_index = self
            .context_menu
            .as_ref()
            .and_then(|menu| menu.target_entry_index);
        let is_focused =
            self.focus_handle.is_focused(window) || table_state.focus_handle.is_focused(window);
        let graph_canvas_bounds = self.graph_canvas_bounds.clone();
        let paint_ref_connectors = self.is_refs_column_visible();

        gpui::canvas(
            move |_bounds, _window, _cx| {},
            move |bounds: Bounds<Pixels>, _: (), window: &mut Window, cx: &mut App| {
                graph_canvas_bounds.set(Some(bounds));

                window.paint_layer(|window| {
                    let theme = cx.theme();
                    let accent_colors = theme.accents();
                    let background = theme.colors().editor_background;

                    let hover_bg = theme.colors().element_hover.opacity(0.6);
                    let selected_bg = if is_focused {
                        theme.colors().element_selected
                    } else {
                        theme.colors().element_hover
                    };

                    for visible_row_idx in 0..rows.len() {
                        let absolute_row_idx = first_visible_row + visible_row_idx;
                        let is_hovered = hovered_entry_idx == Some(absolute_row_idx);
                        let is_selected = selected_rows.contains(absolute_row_idx);
                        let is_context_menu_target =
                            context_menu_target_index == Some(absolute_row_idx);

                        if is_hovered || is_selected || is_context_menu_target {
                            let row_y = bounds.origin.y + visible_row_idx as f32 * row_height
                                - vertical_scroll_offset;
                            let row_bounds = Bounds::new(
                                point(bounds.origin.x, row_y),
                                gpui::Size {
                                    width: bounds.size.width,
                                    height: row_height,
                                },
                            );

                            let bg_color = if is_selected || is_context_menu_target {
                                selected_bg
                            } else {
                                hover_bg
                            };
                            window.paint_quad(gpui::fill(row_bounds, bg_color));
                        }
                    }

                    // Commit nodes are painted before the lines, which are drawn
                    // over the nodes' halos to meet their rings.
                    for (row_idx, row) in rows.into_iter().enumerate() {
                        let absolute_row_idx = first_visible_row + row_idx;
                        let row_color = accent_colors.color_for_index(row.color_idx as u32);
                        let row_y_center =
                            bounds.origin.y + row_idx as f32 * row_height + row_height / 2.0
                                - vertical_scroll_offset;

                        let commit_x = lane_center_x(bounds, row.lane as f32);

                        let has_badge = row
                            .data
                            .ref_names
                            .iter()
                            .any(|name| !Self::is_hidden_decoration(name));
                        if paint_ref_connectors
                            && (has_badge
                                || worktree_commits.contains(&row.data.sha)
                                || uncommitted_chip_rows.contains(&absolute_row_idx))
                        {
                            paint_dashed_connector(
                                bounds.origin.x,
                                commit_x - COMMIT_CIRCLE_RADIUS,
                                row_y_center,
                                row_color.opacity(0.5),
                                window,
                            );
                        }

                        // Match the node halo to the row's effective background so
                        // the ring blends seamlessly on hovered/selected rows.
                        let node_background = if selected_rows.contains(absolute_row_idx)
                            || context_menu_target_index == Some(absolute_row_idx)
                        {
                            background.blend(selected_bg)
                        } else if hovered_entry_idx == Some(absolute_row_idx) {
                            background.blend(hover_bg)
                        } else {
                            background
                        };

                        draw_commit_circle(
                            commit_x,
                            row_y_center,
                            row_color,
                            node_background,
                            window,
                        );
                    }

                    for line in commit_lines.iter() {
                        let Some((start_segment_idx, start_column)) =
                            line.get_first_visible_segment_idx(first_visible_row)
                        else {
                            continue;
                        };

                        let line_x = lane_center_x(bounds, start_column as f32);

                        let start_row = line.full_interval.start as i32 - first_visible_row as i32;

                        let from_y =
                            bounds.origin.y + start_row as f32 * row_height + row_height / 2.0
                                - vertical_scroll_offset
                                + COMMIT_CIRCLE_RADIUS;

                        let mut current_row = from_y;
                        let mut current_column = line_x;

                        let mut builder = PathBuilder::stroke(LINE_WIDTH);
                        builder.move_to(point(line_x, from_y));

                        let segments = &line.segments[start_segment_idx..];
                        let desired_curve_height = row_height / 3.0;
                        let desired_curve_width = LANE_WIDTH / 3.0;

                        for (segment_idx, segment) in segments.iter().enumerate() {
                            let is_last = segment_idx + 1 == segments.len();

                            match segment {
                                CommitLineSegment::Straight { to_row } => {
                                    let mut dest_row = to_row_center(
                                        to_row - first_visible_row,
                                        row_height,
                                        vertical_scroll_offset,
                                        bounds,
                                    );
                                    if is_last {
                                        dest_row -= COMMIT_CIRCLE_RADIUS;
                                    }

                                    let dest_point = point(current_column, dest_row);

                                    current_row = dest_point.y;
                                    builder.line_to(dest_point);
                                    builder.move_to(dest_point);
                                }
                                CommitLineSegment::Curve {
                                    to_column,
                                    on_row,
                                    curve_kind,
                                } => {
                                    let mut to_column = lane_center_x(bounds, *to_column as f32);

                                    let mut to_row = to_row_center(
                                        *on_row - first_visible_row,
                                        row_height,
                                        vertical_scroll_offset,
                                        bounds,
                                    );

                                    // This means that this branch was a checkout
                                    let going_right = to_column > current_column;
                                    let column_shift = if going_right {
                                        COMMIT_CIRCLE_RADIUS + COMMIT_CIRCLE_STROKE_WIDTH
                                    } else {
                                        -COMMIT_CIRCLE_RADIUS - COMMIT_CIRCLE_STROKE_WIDTH
                                    };

                                    match curve_kind {
                                        CurveKind::Checkout => {
                                            if is_last {
                                                to_column -= column_shift;
                                            }

                                            let available_curve_width =
                                                (to_column - current_column).abs();
                                            let available_curve_height =
                                                (to_row - current_row).abs();
                                            let curve_width =
                                                desired_curve_width.min(available_curve_width);
                                            let curve_height =
                                                desired_curve_height.min(available_curve_height);
                                            let signed_curve_width = if going_right {
                                                curve_width
                                            } else {
                                                -curve_width
                                            };
                                            let curve_start =
                                                point(current_column, to_row - curve_height);
                                            let curve_end =
                                                point(current_column + signed_curve_width, to_row);
                                            let curve_control = point(current_column, to_row);

                                            builder.move_to(point(current_column, current_row));
                                            builder.line_to(curve_start);
                                            builder.move_to(curve_start);
                                            builder.curve_to(curve_end, curve_control);
                                            builder.move_to(curve_end);
                                            builder.line_to(point(to_column, to_row));
                                        }
                                        CurveKind::Merge => {
                                            if is_last {
                                                to_row -= COMMIT_CIRCLE_RADIUS;
                                            }

                                            let merge_start = point(
                                                current_column + column_shift,
                                                current_row - COMMIT_CIRCLE_RADIUS,
                                            );
                                            let available_curve_width =
                                                (to_column - merge_start.x).abs();
                                            let available_curve_height =
                                                (to_row - merge_start.y).abs();
                                            let curve_width =
                                                desired_curve_width.min(available_curve_width);
                                            let curve_height =
                                                desired_curve_height.min(available_curve_height);
                                            let signed_curve_width = if going_right {
                                                curve_width
                                            } else {
                                                -curve_width
                                            };
                                            let curve_start = point(
                                                to_column - signed_curve_width,
                                                merge_start.y,
                                            );
                                            let curve_end =
                                                point(to_column, merge_start.y + curve_height);
                                            let curve_control = point(to_column, merge_start.y);

                                            builder.move_to(merge_start);
                                            builder.line_to(curve_start);
                                            builder.move_to(curve_start);
                                            builder.curve_to(curve_end, curve_control);
                                            builder.move_to(curve_end);
                                            builder.line_to(point(to_column, to_row));
                                        }
                                    }
                                    current_row = to_row;
                                    current_column = to_column;
                                    builder.move_to(point(current_column, current_row));
                                }
                            }
                        }

                        builder.close();
                        lines.entry(line.color_idx).or_default().push(builder);
                    }

                    for (color_idx, builders) in lines {
                        let line_color = accent_colors.color_for_index(color_idx as u32);

                        for builder in builders {
                            if let Ok(path) = builder.build() {
                                window.paint_path(path, line_color);
                            }
                        }
                    }
                })
            },
        )
        .w_full()
        .min_w(graph_content_width)
        .h_full()
    }

    /// Renders the branch/tag ref labels for the refs column, positioned at the
    /// row of the commit each ref points to. This mirrors the scroll math used
    /// by `render_graph_canvas` so the labels stay in sync as the graph scrolls.
    fn render_graph_ref_labels(
        &self,
        window: &Window,
        cx: &mut Context<GitGraph>,
    ) -> impl IntoElement {
        let row_height = Self::row_height(window, cx);
        let visible_row_count = self.visible_row_count(window, cx);
        let table_state = self.table_interaction_state.read(cx);
        let viewport_height = table_state
            .scroll_handle
            .0
            .borrow()
            .last_item_size
            .map(|size| size.item.height)
            .unwrap_or(window.viewport_size().height);
        let loaded_commit_count = self.graph_data.commits.len();

        let content_height = row_height * loaded_commit_count;
        let max_scroll = (content_height - viewport_height).max(px(0.));
        let scroll_offset_y = (-table_state.scroll_offset().y).clamp(px(0.), max_scroll);

        let first_visible_row = (scroll_offset_y / row_height).floor() as usize;
        let vertical_scroll_offset = scroll_offset_y - (first_visible_row as f32 * row_height);
        let last_visible_row = first_visible_row + visible_row_count + 1;
        let viewport_range = first_visible_row.min(loaded_commit_count.saturating_sub(1))
            ..last_visible_row.min(loaded_commit_count);

        let head_branch = self
            .get_repository(cx)
            .and_then(|repo| repo.read(cx).branch.clone());
        let head_branch_name: Option<SharedString> = head_branch
            .as_ref()
            .map(|branch| SharedString::from(branch.name().to_string()));
        // The remote ref the checked-out branch tracks, as `%D` names it (`origin/main`).
        let head_upstream_name: Option<SharedString> = head_branch.as_ref().and_then(|branch| {
            branch
                .upstream
                .as_ref()?
                .ref_name
                .strip_prefix("refs/remotes/")
                .map(|name| SharedString::from(name.to_string()))
        });

        let show_connector = self.is_graph_column_visible();
        let theme = cx.theme();
        let accent_colors = theme.accents().clone();
        let background = theme.colors().editor_background;

        // Hover/selected highlight colors, matching `render_graph_canvas` so the
        // band painted behind the labels in the gutter lines up with the rest of
        // the row.
        let hovered_entry_idx = self.hovered_entry_idx;
        let selected_rows = self.selected_rows();
        let context_menu_entry_idx = self
            .context_menu
            .as_ref()
            .and_then(|menu| menu.target_entry_index);
        let is_focused =
            self.focus_handle.is_focused(window) || table_state.focus_handle.is_focused(window);
        let hover_bg = theme.colors().element_hover.opacity(0.6);
        let selected_bg = if is_focused {
            theme.colors().element_selected
        } else {
            theme.colors().element_hover
        };

        // Background highlight bands for hovered/selected rows, painted first so
        // the labels render on top of them.
        let mut elements = Vec::with_capacity(viewport_range.len());
        for absolute_idx in viewport_range.clone() {
            let is_selected = selected_rows.contains(absolute_idx)
                || context_menu_entry_idx == Some(absolute_idx);
            let is_hovered = hovered_entry_idx == Some(absolute_idx);
            if !is_selected && !is_hovered {
                continue;
            }

            let visible_row_idx = absolute_idx - first_visible_row;
            let top = visible_row_idx as f32 * row_height - vertical_scroll_offset;
            let bg_color = if is_selected { selected_bg } else { hover_bg };

            elements.push(
                div()
                    .absolute()
                    .top(top)
                    .left_0()
                    .w_full()
                    .h(row_height)
                    .bg(bg_color)
                    .into_any_element(),
            );
        }

        let known_remotes = self.known_remotes(cx);

        let mut worktrees_by_commit = self.worktrees_by_commit(cx);
        let mut stashes_by_commit = self.stashes_by_commit(cx);
        let head_on_uncommitted_row = self.checked_out_branch_on_uncommitted_row(cx);
        for absolute_idx in viewport_range {
            let Some(commit) = self.graph_data.commits.get(absolute_idx) else {
                continue;
            };
            let visible_row_idx = absolute_idx - first_visible_row;
            let top = visible_row_idx as f32 * row_height - vertical_scroll_offset;
            let accent_color = accent_colors.color_for_index(commit.color_idx as u32);
            if let Some((label, is_current)) = self.uncommitted_row_chip(absolute_idx, cx) {
                elements.push(
                    div()
                        .absolute()
                        .top(top)
                        .left_0()
                        .w_full()
                        .h(row_height)
                        .child(
                            h_flex()
                                .h_full()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_start()
                                .gap_1()
                                .pl_1p5()
                                .child(Self::render_uncommitted_row_chip(
                                    label,
                                    is_current,
                                    accent_color,
                                    background,
                                    absolute_idx,
                                ))
                                .when(show_connector, |this| {
                                    this.child(Self::render_dashed_connector(
                                        accent_color.opacity(0.5),
                                    ))
                                }),
                        )
                        .into_any_element(),
                );
                continue;
            }
            let worktrees = worktrees_by_commit
                .remove(&commit.data.sha)
                .unwrap_or_default();
            let stash = stashes_by_commit.remove(&commit.data.sha);
            let ref_names = self.shown_ref_names(commit.data.sha, &commit.data.ref_names);
            let mut ref_badges = Self::ref_badges(&ref_names, &known_remotes);
            // With the checked-out branch's chip on the uncommitted row, HEAD's
            // commit shows the remote it matches, or nothing for the branch
            // when no remote is on that commit.
            let mut head_as_remote = false;
            if head_on_uncommitted_row
                && let Some(index) = ref_badges.iter().position(|badge| {
                    Self::is_head_ref(badge.decoration.as_ref(), &head_branch_name)
                })
            {
                if ref_badges[index].remotes.is_empty() {
                    ref_badges.remove(index);
                } else {
                    head_as_remote = true;
                }
            }
            if ref_badges.is_empty() && worktrees.is_empty() && stash.is_none() {
                continue;
            }

            // A row shows a single chip plus a "+N" counter for its other refs
            // and worktrees, so the chip keeps the column's width instead of
            // sharing it with others and being truncated to nothing.
            let primary_ref =
                Self::primary_ref_badge(&ref_badges, &head_branch_name, &head_upstream_name)
                    .and_then(|(index, is_head)| Some((ref_badges.get(index)?.clone(), is_head)));

            let primary_worktree = primary_ref
                .as_ref()
                .and_then(|(badge, _)| Self::worktree_for_ref(&badge.decoration, &worktrees));
            let primary_chip = primary_ref.as_ref().map(|(badge, is_head)| {
                self.render_ref_chip(
                    badge,
                    accent_color,
                    *is_head && !head_as_remote,
                    *is_head && head_as_remote,
                    primary_worktree,
                    absolute_idx,
                    background,
                    cx,
                )
            });

            let hidden_refs = ref_badges
                .iter()
                .filter(|badge| {
                    primary_ref
                        .as_ref()
                        .is_none_or(|(primary, _)| *badge != primary)
                })
                .cloned()
                .collect::<Vec<_>>();
            let primary_worktree_path = primary_worktree.map(|worktree| worktree.path.clone());
            let other_worktrees = worktrees
                .into_iter()
                .filter(|worktree| primary_worktree_path.as_ref() != Some(&worktree.path))
                .collect::<Vec<_>>();
            // Without a ref, the worktrees are the row's chip; with one, they
            // are counted behind "+N" like the other refs.
            let (worktree_chip, hidden_worktrees) = if primary_chip.is_some() {
                (None, other_worktrees)
            } else {
                (
                    self.render_worktree_chip(
                        other_worktrees,
                        accent_color,
                        background,
                        absolute_idx,
                        cx,
                    ),
                    Vec::new(),
                )
            };
            let count_chip = (!hidden_refs.is_empty() || !hidden_worktrees.is_empty()).then(|| {
                self.render_ref_count_chip(
                    hidden_refs,
                    hidden_worktrees,
                    accent_color,
                    absolute_idx,
                    cx,
                )
            });
            let stash_chip = stash.map(|stash| {
                self.render_stash_chip(stash, accent_color, background, absolute_idx, cx)
            });

            elements.push(
                div()
                    .absolute()
                    .top(top)
                    .left_0()
                    .w_full()
                    .h(row_height)
                    .child(
                        h_flex()
                            .h_full()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .justify_start()
                            .gap_1()
                            .pl_1p5()
                            .children(stash_chip)
                            .children(primary_chip)
                            .children(count_chip)
                            .children(worktree_chip)
                            .when(show_connector, |this| {
                                this.child(Self::render_dashed_connector(accent_color.opacity(0.5)))
                            }),
                    )
                    .into_any_element(),
            );
        }

        let ref_labels_bounds = self.ref_labels_bounds.clone();
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(
                gpui::canvas(
                    move |bounds, _window, _cx| ref_labels_bounds.set(Some(bounds)),
                    |_bounds, _, _window, _cx| {},
                )
                .absolute()
                .inset_0(),
            )
            .children(elements)
    }

    fn row_at_position(
        &self,
        position_y: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<usize> {
        let canvas_bounds = if self.is_graph_column_visible() {
            self.graph_canvas_bounds.get()?
        } else {
            self.ref_labels_bounds.get()?
        };
        let table_state = self.table_interaction_state.read(cx);
        let scroll_offset_y = -table_state.scroll_offset().y;

        let local_y = position_y - canvas_bounds.origin.y;

        if local_y >= px(0.) && local_y < canvas_bounds.size.height {
            let absolute_y = local_y + scroll_offset_y;
            let row_height = Self::row_height(window, cx);
            let absolute_row = (absolute_y / row_height).floor() as usize;

            if absolute_row < self.graph_data.commits.len() {
                return Some(absolute_row);
            }
        }

        None
    }

    fn handle_graph_mouse_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.row_at_position(event.position.y, window, cx) {
            if self.hovered_entry_idx != Some(row) {
                self.hovered_entry_idx = Some(row);
                cx.notify();
            }
        } else if self.hovered_entry_idx.is_some() {
            self.hovered_entry_idx = None;
            cx.notify();
        }
    }

    fn handle_entry_click(
        &mut self,
        entry_idx: usize,
        event: &ClickEvent,
        scroll_strategy: ScrollStrategy,
        focus_handle: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Right-clicks open the context menu, not the details panel.
        if event.is_right_click() {
            return;
        }

        if let Some(focus_handle) = focus_handle {
            focus_handle.focus(window, cx);
        }

        if self.is_uncommitted_row(entry_idx) {
            self.select_uncommitted_row(entry_idx, cx);
            if event.click_count() >= 2 {
                self.open_uncommitted_diff(self.panel_repository(cx), window, cx);
            }
            return;
        }

        if event.modifiers().shift {
            self.extend_selection(entry_idx, scroll_strategy, cx);
            return;
        }
        if event.modifiers().secondary(cx) {
            self.toggle_selection(entry_idx, scroll_strategy, cx);
            return;
        }

        self.select_entry(entry_idx, scroll_strategy, cx);

        if event.click_count() >= 2 {
            self.open_commit_view(entry_idx, window, cx);
        }
    }

    fn handle_graph_click(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.row_at_position(event.position().y, window, cx) {
            self.handle_entry_click(row, event, ScrollStrategy::Nearest, None, window, cx);
        }
    }

    fn handle_entry_secondary_mouse_down(
        &mut self,
        entry_idx: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_uncommitted_row(entry_idx) {
            self.deploy_uncommitted_row_context_menu(event.position, entry_idx, window, cx);
        } else {
            self.deploy_entry_context_menu(event.position, entry_idx, None, window, cx);
        }
        cx.stop_propagation();
    }

    fn handle_graph_secondary_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.row_at_position(event.position.y, window, cx) else {
            return;
        };

        self.handle_entry_secondary_mouse_down(row, event, window, cx);
    }

    fn with_graph_row_interactions(
        &self,
        column: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        column
            .cursor_pointer()
            .on_scroll(cx.listener(Self::handle_graph_scroll))
            .on_mouse_move(cx.listener(Self::handle_graph_mouse_move))
            .on_click(cx.listener(Self::handle_graph_click))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(Self::handle_graph_secondary_mouse_down),
            )
            .on_hover(cx.listener(|this, &is_hovered: &bool, _, cx| {
                if !is_hovered && this.hovered_entry_idx.is_some() {
                    this.hovered_entry_idx = None;
                    cx.notify();
                }
            }))
    }

    fn handle_graph_scroll(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line_height = window.line_height();
        let delta = event.delta.pixel_delta(line_height);
        self.scroll_graph_by(delta.y, window, cx);
    }

    /// Moves the graph and the table together; a positive `delta_y` scrolls
    /// towards the newest commits.
    fn scroll_graph_by(&mut self, delta_y: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let table_state = self.table_interaction_state.read(cx);
        let current_offset = table_state.scroll_offset();

        let viewport_height = table_state.scroll_handle.viewport().size.height;

        let commit_count = match self.graph_data.max_commit_count {
            AllCommitCount::Loading(count) => count,
            AllCommitCount::FullyLoaded(count) => count,
            AllCommitCount::NotLoaded => self.graph_data.commits.len(),
        };
        let content_height = Self::row_height(window, cx) * commit_count;
        let max_vertical_scroll = (viewport_height - content_height).min(px(0.));

        let new_y = (current_offset.y + delta_y).clamp(max_vertical_scroll, px(0.));
        let new_offset = Point::new(current_offset.x, new_y);

        if new_offset != current_offset {
            table_state.set_scroll_offset(new_offset);
            cx.notify();
        }
    }

    fn commit_count_and_loading_state(&mut self, cx: &mut Context<Self>) -> (usize, bool) {
        match self.graph_data.max_commit_count {
            AllCommitCount::FullyLoaded(count) => (count, false),
            AllCommitCount::Loading(count) => {
                let is_loading = self
                    .get_repository(cx)
                    .map(|repository| {
                        repository.update(cx, |repository, cx| {
                            repository
                                .graph_data(self.log_source.clone(), self.log_order, 0..0, cx)
                                .is_loading
                        })
                    })
                    .unwrap_or(false);

                (count, is_loading)
            }
            AllCommitCount::NotLoaded => {
                let (commit_count, is_loading) = if let Some(repository) = self.get_repository(cx) {
                    repository.update(cx, |repository, cx| {
                        // Start loading the graph data if we haven't started already
                        let GraphDataResponse {
                            commits,
                            is_loading,
                            error: _,
                        } = repository.graph_data(
                            self.log_source.clone(),
                            self.log_order,
                            0..usize::MAX,
                            cx,
                        );
                        self.graph_data.add_commits(commits);
                        (commits.len(), is_loading)
                    })
                } else {
                    (0, false)
                };

                (commit_count, is_loading)
            }
        }
    }

    fn render_commit_view_resize_handle(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let position = self.commit_details_position;
        div()
            .id("commit-view-split-resize-container")
            .relative()
            .flex_shrink_0()
            .map(|this| match position {
                // The divider is a one-pixel line across the full span of the shared edge.
                DetailPanelPosition::Right => this.h_full().w(px(1.)),
                DetailPanelPosition::Bottom => this.w_full().h(px(1.)),
            })
            .bg(cx.theme().colors().border_variant)
            .child(
                div()
                    .id("commit-view-split-resize-handle")
                    .absolute()
                    // The grab area straddles the line so it stays easy to hit from both sides.
                    .map(|this| match position {
                        DetailPanelPosition::Right => this
                            .left(px(-RESIZE_HANDLE_WIDTH / 2.0))
                            .w(px(RESIZE_HANDLE_WIDTH))
                            .h_full()
                            .cursor_col_resize(),
                        DetailPanelPosition::Bottom => this
                            .top(px(-RESIZE_HANDLE_WIDTH / 2.0))
                            .h(px(RESIZE_HANDLE_WIDTH))
                            .w_full()
                            .cursor_row_resize(),
                    })
                    .block_mouse_except_scroll()
                    .on_click(cx.listener(|this, event: &ClickEvent, _window, cx| {
                        if event.click_count() >= 2 {
                            this.commit_details_split_state.update(cx, |state, _| {
                                state.on_double_click();
                            });
                            this.persist_split_ratio(cx);
                        }
                        cx.stop_propagation();
                    }))
                    .on_drag(DraggedSplitHandle, |_, _, _, cx| cx.new(|_| gpui::Empty)),
            )
            .into_any_element()
    }

    fn render_commit_message(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(DetailPanelCommitMessage {
            message,
            scroll_handle,
            ..
        }) = self.selected_commit_message.as_ref()
        else {
            return Empty.into_any_element();
        };

        let message_style = editor::hover_markdown_style(window, cx);
        let rem_size = window.rem_size();
        let line_height = message_style
            .base_text_style
            .line_height_in_pixels(rem_size);

        let collapsed = self.commit_details_message_collapsed;

        // A flex column rather than a grid so the message can give up height to
        // the changed files list: grid rows never shrink below their content,
        // which let a long message push the file list out of the panel.
        v_flex()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .py_2()
            .pl_2()
            .gap_1()
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .child(
                        Disclosure::new("toggle-commit-message", !collapsed)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.commit_details_message_collapsed =
                                    !this.commit_details_message_collapsed;
                                cx.notify();
                            }))
                            .tooltip({
                                let label = if !collapsed {
                                    "Hide Commit Message"
                                } else {
                                    "Show Commit Message"
                                };

                                move |_window, cx: &mut App| Tooltip::simple(label, cx)
                            }),
                    )
                    .child(
                        Label::new("Message")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .when(!collapsed, |this| {
                this.child(
                    v_flex()
                        .relative()
                        .w_full()
                        .min_h_0()
                        .child(
                            div()
                                .id("commit-message")
                                .text_sm()
                                .w_full()
                                .min_h_0()
                                .max_h(line_height * 12.)
                                .overflow_y_scroll()
                                .track_scroll(scroll_handle)
                                .child(
                                    // Grid over flexbox because the structure of this side
                                    // panel prevents taffy from calculating a concrete width
                                    // correctly, which causes problems with text reflow when
                                    // using flexbox. Grid doesn't give taffy the same problems.
                                    div()
                                        .w_full()
                                        .grid()
                                        .grid_cols(1)
                                        .child(MarkdownElement::new(
                                            message.clone(),
                                            message_style,
                                        )),
                                ),
                        )
                        .vertical_scrollbar_for(scroll_handle, window, cx),
                )
            })
            .into_any_element()
    }
}

impl Render for GitGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // This happens when we changed branches, we should refresh our search as well
        if let QueryState::Pending(query) = &mut self.search_state.state {
            let query = std::mem::take(query);
            self.search_state.state = QueryState::Empty;
            self.search(query, cx);
        }
        let (commit_count, is_loading) = self.commit_count_and_loading_state(cx);

        let error = self.get_repository(cx).and_then(|repo| {
            repo.read(cx)
                .get_graph_data(self.log_source.clone(), self.log_order)
                .and_then(|data| data.error.clone())
        });

        let content = if commit_count == 0 {
            let message = if let Some(error) = &error {
                format!("Error loading: {}", error)
            } else if is_loading {
                "Loading".to_string()
            } else {
                "No commits found".to_string()
            };
            let label = Label::new(message)
                .color(Color::Muted)
                .size(LabelSize::Large);

            h_flex()
                .size_full()
                .gap_1()
                .justify_center()
                .child(label)
                .when(is_loading && error.is_none(), |this| {
                    this.child(self.render_loading_spinner(cx))
                })
        } else {
            let is_path_history = self.is_path_history();
            let header_resize_info =
                HeaderResizeInfo::from_redistributable(&self.column_widths, cx);

            let column_filter = self.column_visibility.clone();

            // The refs and graph columns only exist in the non-path-history layout and are
            // rendered outside the table, in sync with its scroll position.
            let refs_visible = self.is_refs_column_visible();
            let graph_visible = self.is_graph_column_visible();

            let table_offset = self.table_column_offset();
            let table_filter = column_filter
                .as_slice()
                .get(table_offset..table_offset + TABLE_COLUMN_COUNT)
                .map(|slice| TableRow::from_vec(slice.to_vec(), TABLE_COLUMN_COUNT))
                .unwrap_or_else(|| TableRow::from_element(false, TABLE_COLUMN_COUNT));
            let header_widths = redistribute_hidden_widths(
                &self.column_widths.read(cx).widths_to_render(),
                Some(&column_filter),
            );
            let header_context = TableRenderContext::for_column_widths(Some(header_widths), true)
                .with_column_filter(Some(column_filter));

            let [
                refs_fraction,
                graph_fraction,
                description_fraction,
                date_fraction,
                author_fraction,
                commit_fraction,
            ] = self.preview_column_fractions(window, cx);
            let table_fraction =
                description_fraction + date_fraction + author_fraction + commit_fraction;
            let table_width_config = self.table_column_width_config(window, cx);

            let table_collapsed = table_fraction <= f32::EPSILON;
            let graph_content_width = self.graph_canvas_content_width();

            div()
                .flex()
                .map(|this| match self.commit_details_position {
                    DetailPanelPosition::Right => this.flex_row(),
                    DetailPanelPosition::Bottom => this.flex_col(),
                })
                .size_full()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .size_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                        this.deploy_header_context_menu(event.position, window, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(render_table_header(
                                    if !is_path_history {
                                        TableRow::from_vec(
                                            vec![
                                                Label::new("Refs")
                                                    .color(Color::Muted)
                                                    .truncate()
                                                    .into_any_element(),
                                                Label::new("Graph")
                                                    .color(Color::Muted)
                                                    .truncate()
                                                    .into_any_element(),
                                                Label::new("Description")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                                Label::new("Date")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                                Label::new("Author")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                                Label::new("Commit")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                            ],
                                            GRAPH_LAYOUT_TABLE_OFFSET + TABLE_COLUMN_COUNT,
                                        )
                                    } else {
                                        TableRow::from_vec(
                                            vec![
                                                Label::new("Description")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                                Label::new("Date")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                                Label::new("Author")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                                Label::new("Commit")
                                                    .color(Color::Muted)
                                                    .into_any_element(),
                                            ],
                                            4,
                                        )
                                    },
                                    header_context,
                                    Some(header_resize_info),
                                    Some(self.column_widths.entity_id()),
                                    cx,
                                )),
                        )
                        .child({
                            let row_height = Self::row_height(window, cx);
                            let selected_rows = self.selected_rows();
                            let hovered_entry_idx = self.hovered_entry_idx;
                            let context_menu_target_index = self
                                .context_menu
                                .as_ref()
                                .and_then(|menu| menu.target_entry_index);
                            let weak_self = cx.weak_entity();
                            let focus_handle = self.focus_handle.clone();
                            let table_focus_handle =
                                self.table_interaction_state.read(cx).focus_handle.clone();

                            let graph_canvas = div()
                                .id("graph-canvas")
                                .size_full()
                                .overflow_hidden()
                                .on_drop(cx.listener(
                                    |this, dragged: &DraggedRef, window, cx| {
                                        let position = window.mouse_position();
                                        if let Some(row) = this.row_at_position(position.y, window, cx) {
                                            this.deploy_ref_drop_menu(
                                                position,
                                                row,
                                                dragged.name.clone(),
                                                window,
                                                cx,
                                            );
                                        }
                                    },
                                ))
                                .child(
                                    div()
                                        .size_full()
                                        .child(self.render_graph_canvas(window, cx)),
                                );

                            let commits_table = Table::new(4)
                                .interactable(&self.table_interaction_state)
                                .hide_row_borders()
                                .hide_row_hover()
                                .width_config(table_width_config)
                                .column_filter(table_filter)
                                .map_row(move |(index, row), window, cx| {
                                    let is_selected = selected_rows.contains(index);
                                    let is_hovered = hovered_entry_idx == Some(index);
                                    let is_context_menu_target =
                                        context_menu_target_index == Some(index);
                                    let table_focus_handle = table_focus_handle.clone();
                                    let is_focused = focus_handle.is_focused(window)
                                        || table_focus_handle.is_focused(window);
                                    let weak = weak_self.clone();
                                    let weak_for_hover = weak.clone();
                                    let weak_for_context_menu = weak.clone();
                                    let weak_for_drop = weak.clone();

                                    let hover_bg = cx.theme().colors().element_hover.opacity(0.6);
                                    let selected_bg = if is_focused {
                                        cx.theme().colors().element_selected
                                    } else {
                                        cx.theme().colors().element_hover
                                    };

                                    row.h(row_height)
                                        .cursor_pointer()
                                        .when(is_selected || is_context_menu_target, |row| {
                                            row.bg(selected_bg)
                                        })
                                        .when(
                                            is_hovered && !is_selected && !is_context_menu_target,
                                            |row| row.bg(hover_bg),
                                        )
                                        .on_hover(move |&is_hovered, _, cx| {
                                            weak_for_hover
                                                .update(cx, |this, cx| {
                                                    if is_hovered {
                                                        if this.hovered_entry_idx != Some(index) {
                                                            this.hovered_entry_idx = Some(index);
                                                            cx.notify();
                                                        }
                                                    } else if this.hovered_entry_idx == Some(index)
                                                    {
                                                        this.hovered_entry_idx = None;
                                                        cx.notify();
                                                    }
                                                })
                                                .ok();
                                        })
                                        .on_click(move |event, window, cx| {
                                            weak.update(cx, |this, cx| {
                                                this.handle_entry_click(
                                                    index,
                                                    event,
                                                    ScrollStrategy::Center,
                                                    Some(&table_focus_handle),
                                                    window,
                                                    cx,
                                                );
                                            })
                                            .ok();
                                        })
                                        .on_mouse_down(
                                            MouseButton::Right,
                                            move |event: &MouseDownEvent, window, cx| {
                                                weak_for_context_menu
                                                    .update(cx, |this, cx| {
                                                        this.handle_entry_secondary_mouse_down(
                                                            index, event, window, cx,
                                                        );
                                                    })
                                                    .ok();
                                            },
                                        )
                                        .drag_over::<DraggedRef>(|style, _, _, cx| {
                                            style.bg(cx.theme().colors().drop_target_background)
                                        })
                                        .on_drop(move |dragged: &DraggedRef, window, cx| {
                                            weak_for_drop
                                                .update(cx, |this, cx| {
                                                    this.deploy_ref_drop_menu(
                                                        window.mouse_position(),
                                                        index,
                                                        dragged.name.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                })
                                                .ok();
                                        })
                                        .into_any_element()
                                })
                                .uniform_list(
                                    "git-graph-commits",
                                    commit_count,
                                    cx.processor(Self::render_table_rows),
                                );

                            let autoscroll_anchor =
                                self.autoscroll.as_ref().map(|autoscroll| autoscroll.anchor);
                            bind_redistributable_columns(
                                div()
                                    .relative()
                                    .flex_1()
                                    .w_full()
                                    .overflow_hidden()
                                    .on_mouse_down(
                                        MouseButton::Middle,
                                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                            if this.autoscroll.is_none() {
                                                this.start_autoscroll(event.position, window, cx);
                                            }
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .when_some(autoscroll_anchor, |this, anchor| {
                                        this.child(self.render_autoscroll_overlay(anchor, cx))
                                    })
                                    .child(
                                        h_flex()
                                            .size_full()
                                            .when(refs_visible, |this| {
                                                this.child(
                                                    self.with_graph_row_interactions(
                                                        div().id("refs-column"),
                                                        cx,
                                                    )
                                                    .relative()
                                                    .w(DefiniteLength::Fraction(refs_fraction))
                                                    .h_full()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .child(self.render_graph_ref_labels(window, cx)),
                                                )
                                            })
                                            .when(graph_visible, |this| {
                                                this.child(
                                                    self.with_graph_row_interactions(
                                                        div().id("graph-column"),
                                                        cx,
                                                    )
                                                    .map(|this| {
                                                        if table_collapsed {
                                                            this.w(graph_content_width)
                                                        } else {
                                                            this.w(DefiniteLength::Fraction(
                                                                graph_fraction,
                                                            ))
                                                        }
                                                    })
                                                    .relative()
                                                    .h_full()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .child(graph_canvas),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .tab_index(2)
                                                    .tab_group()
                                                    .tab_stop(false)
                                                    .map(|this| {
                                                        if table_collapsed {
                                                            this.flex_1()
                                                        } else {
                                                            this.w(DefiniteLength::Fraction(
                                                                table_fraction,
                                                            ))
                                                        }
                                                    })
                                                    .h_full()
                                                    .min_w_0()
                                                    .child(commits_table),
                                            ),
                                    )
                                    .child(render_redistributable_columns_resize_handles(
                                        &self.column_widths,
                                        Some(&self.column_visibility),
                                        window,
                                        cx,
                                    )),
                                self.column_widths.clone(),
                                Some(self.column_visibility.clone()),
                            )
                        }),
                )
                .on_drag_move::<DraggedSplitHandle>(cx.listener(|this, event, window, cx| {
                    let position = this.commit_details_position;
                    this.commit_details_split_state.update(cx, |state, cx| {
                        state.on_drag_move(event, position, window, cx);
                    });
                }))
                .on_drop::<DraggedSplitHandle>(cx.listener(|this, _event, _window, cx| {
                    this.commit_details_split_state.update(cx, |state, _cx| {
                        state.commit_ratio();
                    });
                    this.persist_split_ratio(cx);
                }))
                // The panel is always open: with no commit selected it shows the
                // uncommitted changes and their commit form.
                .child(self.render_commit_view_resize_handle(window, cx))
                .child(self.render_commit_detail_panel(window, cx))
        };

        div()
            .key_context("GitGraph")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(|this, _: &OpenCommitView, window, cx| {
                this.open_selected_commit_view(window, cx);
            }))
            .on_action(cx.listener(Self::toggle_detail_panel_position))
            .on_action(cx.listener(Self::copy_selected_commit_sha))
            .on_action(cx.listener(Self::copy_selected_commit_tag))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.search_state
                    .editor
                    .update(cx, |editor, cx| editor.focus_handle(cx).focus(window, cx));
                this.activate_search_editor_if_focused(window, cx);
            }))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_prev))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::extend_selection_up))
            .on_action(cx.listener(Self::extend_selection_down))
            .on_action(cx.listener(Self::scroll_up))
            .on_action(cx.listener(Self::scroll_down))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::toggle_changed_files_view))
            .on_action(cx.listener(Self::focus_next_tab_stop))
            .on_action(cx.listener(Self::focus_previous_tab_stop))
            .on_action(cx.listener(|this, _: &SelectNextMatch, _window, cx| {
                this.select_next_match(cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPreviousMatch, _window, cx| {
                this.select_previous_match(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCaseSensitive, _window, cx| {
                this.search_state.case_sensitive = !this.search_state.case_sensitive;
                this.search_state.state.next_state();
                cx.emit(ItemEvent::Edit);
                cx.notify();
            }))
            .child(
                v_flex()
                    .size_full()
                    .child(self.render_search_bar(cx))
                    .children(self.render_running_git_actions(cx))
                    .children(self.render_operation_in_progress_banner(cx))
                    // Without a minimum of zero a flex item is at least as tall as its content, so
                    // a long list of uncommitted changes grew the graph past the window and left
                    // the detail panel below its bottom edge.
                    .child(div().flex_1().min_h_0().overflow_hidden().child(content)),
            )
            .children(self.context_menu.as_ref().map(|context_menu| {
                deferred(
                    anchored()
                        .position(context_menu.position)
                        .anchor(Anchor::TopLeft)
                        .child(context_menu.menu.clone()),
                )
                .with_priority(1)
            }))
            .on_action(cx.listener(|_, _: &buffer_search::Deploy, window, cx| {
                window.dispatch_action(Box::new(FocusSearch), cx);
                cx.stop_propagation();
            }))
    }
}

impl EventEmitter<ItemEvent> for GitGraph {}

impl Focusable for GitGraph {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_state.editor.read(cx).focus_handle(cx)
    }
}

impl Item for GitGraph {
    type Event = ItemEvent;

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitGraph))
    }

    fn tab_tooltip_content(&self, cx: &App) -> Option<TabTooltipContent> {
        let repo_name = self.get_repository(cx).and_then(|repo| {
            repo.read(cx)
                .work_directory_abs_path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
        });
        let path_history_path = match &self.log_source {
            LogSource::Path(path) => Some(path.as_unix_str().to_string()),
            _ => None,
        };

        Some(TabTooltipContent::Custom(Box::new(Tooltip::element({
            move |_, _| {
                v_flex()
                    .child(Label::new(if path_history_path.is_some() {
                        "Path History"
                    } else {
                        "Git Graph"
                    }))
                    .when_some(path_history_path.clone(), |this, path| {
                        this.child(Label::new(path).color(Color::Muted).size(LabelSize::Small))
                    })
                    .when_some(repo_name.clone(), |this, name| {
                        this.child(Label::new(name).color(Color::Muted).size(LabelSize::Small))
                    })
                    .into_any_element()
            }
        }))))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        if let LogSource::Path(path) = &self.log_source {
            return path
                .as_ref()
                .file_name()
                .map(|name| SharedString::from(name.to_string()))
                .unwrap_or_else(|| SharedString::from(path.as_unix_str().to_string()));
        }

        "Git".into()
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn deactivated(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(nav_history) = self.nav_history.as_mut() {
            nav_history.push::<()>(None, None, cx);
        }
        // A drag released outside the window never delivers its drop, so the size the user left
        // behind would otherwise be lost on quit. Leaving the tab is enough to save it.
        self.persist_split_ratio(cx);
    }

    fn set_nav_history(
        &mut self,
        nav_history: ItemNavHistory,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.nav_history = Some(nav_history);
    }
}

impl workspace::SerializableItem for GitGraph {
    fn serialized_item_kind() -> &'static str {
        "GitGraph"
    }

    fn cleanup(
        workspace_id: workspace::WorkspaceId,
        alive_items: Vec<workspace::ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<()>> {
        workspace::delete_unloaded_items(
            alive_items,
            workspace_id,
            "git_graphs",
            &persistence::GitGraphsDb::global(cx),
            cx,
        )
    }

    fn deserialize(
        project: Entity<project::Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: workspace::WorkspaceId,
        item_id: workspace::ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<Entity<Self>>> {
        let db = persistence::GitGraphsDb::global(cx);
        let Some((
            repo_work_path,
            log_source_type,
            log_source_value,
            log_order,
            selected_sha,
            search_query,
            search_case_sensitive,
            hidden_columns,
        )) = db.get_git_graph(item_id, workspace_id).ok().flatten()
        else {
            return Task::ready(Err(anyhow::anyhow!("No git graph to deserialize")));
        };

        let state = persistence::SerializedGitGraphState {
            log_source_type,
            log_source_value,
            log_order,
            selected_sha,
            search_query,
            search_case_sensitive,
            hidden_columns,
        };

        let window_handle = window.window_handle();
        let project = project.read(cx);
        let git_store = project.git_store().clone();
        let wait = project.wait_for_initial_scan(cx);

        cx.spawn(async move |cx| {
            wait.await;

            cx.update_window(window_handle, |_, window, cx| {
                let path = repo_work_path.as_path();

                let repositories = git_store.read(cx).repositories();
                let repo_id = repositories.iter().find_map(|(&repo_id, repo)| {
                    if repo.read(cx).snapshot().work_directory_abs_path.as_ref() == path {
                        Some(repo_id)
                    } else {
                        None
                    }
                });

                let Some(repo_id) = repo_id else {
                    return Err(anyhow::anyhow!("Repository not found for path: {:?}", path));
                };

                let log_source = persistence::deserialize_log_source(&state);
                let log_order = persistence::deserialize_log_order(&state);

                let git_graph = cx.new(|cx| {
                    let mut graph =
                        GitGraph::new(repo_id, git_store, workspace, Some(log_source), window, cx);
                    graph.log_order = log_order;

                    if let Some(sha) = &state.selected_sha {
                        graph.select_commit_by_sha(sha.as_str(), cx);
                    }

                    graph
                });

                git_graph.update(cx, |graph, cx| {
                    if let Some(bits) = state.hidden_columns {
                        let cols = graph.column_visibility.cols();
                        let mask = persistence::deserialize_hidden_columns(
                            bits,
                            persistence::hidden_column_bits(&graph.log_source),
                        );
                        // Never restore an all-hidden mask (e.g. from corrupt data); the UI
                        // guarantees at least one column stays visible.
                        if mask.iter().any(|is_hidden| !is_hidden) {
                            graph.column_visibility = TableRow::from_vec(mask, cols);
                        }
                    }

                    graph.search_state.case_sensitive =
                        state.search_case_sensitive.unwrap_or(false);

                    if let Some(query) = &state.search_query
                        && !query.is_empty()
                    {
                        graph
                            .search_state
                            .editor
                            .update(cx, |editor, cx| editor.set_text(query.as_str(), window, cx));
                        graph.search(query.clone().into(), cx);
                    }
                });

                Ok(git_graph)
            })?
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: workspace::ItemId,
        _closing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<gpui::Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let repo = self.get_repository(cx)?;
        let repo_working_path = repo
            .read(cx)
            .snapshot()
            .work_directory_abs_path
            .to_string_lossy()
            .to_string();

        let selected_sha = self
            .selected_entry_idx
            .and_then(|idx| self.graph_data.commits.get(idx))
            .map(|commit| commit.data.sha.to_string());

        let search_query = self.search_state.editor.read(cx).text(cx);
        let search_query = if search_query.is_empty() {
            None
        } else {
            Some(search_query)
        };

        let log_source_type = Some(persistence::serialize_log_source_type(&self.log_source));
        let log_source_value = persistence::serialize_log_source_value(&self.log_source);
        let log_order = Some(persistence::serialize_log_order(&self.log_order));
        let search_case_sensitive = Some(self.search_state.case_sensitive);
        let hidden_columns = Some(persistence::serialize_hidden_columns(
            self.column_visibility.as_slice(),
            persistence::hidden_column_bits(&self.log_source),
        ));

        let db = persistence::GitGraphsDb::global(cx);
        Some(cx.background_spawn(async move {
            db.save_git_graph(
                item_id,
                workspace_id,
                repo_working_path,
                log_source_type,
                log_source_value,
                log_order,
                selected_sha,
                search_query,
                search_case_sensitive,
                hidden_columns,
            )
            .await
        }))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        match event {
            ItemEvent::UpdateTab | ItemEvent::Edit => true,
            _ => false,
        }
    }
}

mod persistence {
    use std::{path::PathBuf, str::FromStr};

    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };
    use git::{
        Oid,
        repository::{LogOrder, LogSource, RepoPath},
    };
    use workspace::WorkspaceDb;

    pub struct GitGraphsDb(ThreadSafeConnection);

    impl Domain for GitGraphsDb {
        const NAME: &str = stringify!(GitGraphsDb);

        const MIGRATIONS: &[&str] = &[
            sql!(
                CREATE TABLE git_graphs (
                    workspace_id INTEGER,
                    item_id INTEGER UNIQUE,
                    is_open INTEGER DEFAULT FALSE,

                    PRIMARY KEY(workspace_id, item_id),
                    FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                    ON DELETE CASCADE
                ) STRICT;
            ),
            sql!(
                ALTER TABLE git_graphs ADD COLUMN repo_working_path TEXT;
            ),
            sql!(
                ALTER TABLE git_graphs ADD COLUMN log_source_type TEXT;
                ALTER TABLE git_graphs ADD COLUMN log_source_value TEXT;
                ALTER TABLE git_graphs ADD COLUMN log_order TEXT;
                ALTER TABLE git_graphs ADD COLUMN selected_sha TEXT;
                ALTER TABLE git_graphs ADD COLUMN search_query TEXT;
                ALTER TABLE git_graphs ADD COLUMN search_case_sensitive INTEGER;
            ),
            sql!(
                ALTER TABLE git_graphs ADD COLUMN hidden_columns INTEGER;
            ),
        ];
    }

    db::static_connection!(GitGraphsDb, [WorkspaceDb]);

    pub const LOG_SOURCE_ALL: i32 = 0;
    pub const LOG_SOURCE_BRANCH: i32 = 1;
    pub const LOG_SOURCE_SHA: i32 = 2;
    pub const LOG_SOURCE_PATH: i32 = 3;

    pub const LOG_ORDER_DATE: i32 = 0;
    pub const LOG_ORDER_TOPO: i32 = 1;
    pub const LOG_ORDER_AUTHOR_DATE: i32 = 2;
    pub const LOG_ORDER_REVERSE: i32 = 3;

    pub fn serialize_log_source_type(log_source: &LogSource) -> i32 {
        match log_source {
            LogSource::All => LOG_SOURCE_ALL,
            LogSource::Branch(_) => LOG_SOURCE_BRANCH,
            LogSource::Sha(_) => LOG_SOURCE_SHA,
            LogSource::Path(_) => LOG_SOURCE_PATH,
        }
    }

    pub fn serialize_log_source_value(log_source: &LogSource) -> Option<String> {
        match log_source {
            LogSource::All => None,
            LogSource::Branch(branch) => Some(branch.to_string()),
            LogSource::Sha(oid) => Some(oid.to_string()),
            LogSource::Path(path) => Some(path.as_unix_str().to_string()),
        }
    }

    pub fn serialize_log_order(log_order: &LogOrder) -> i32 {
        match log_order {
            LogOrder::DateOrder => LOG_ORDER_DATE,
            LogOrder::TopoOrder => LOG_ORDER_TOPO,
            LogOrder::AuthorDateOrder => LOG_ORDER_AUTHOR_DATE,
            LogOrder::ReverseChronological => LOG_ORDER_REVERSE,
        }
    }

    pub fn deserialize_log_source(state: &SerializedGitGraphState) -> LogSource {
        match state.log_source_type {
            Some(LOG_SOURCE_ALL) => LogSource::All,
            Some(LOG_SOURCE_BRANCH) => state
                .log_source_value
                .as_ref()
                .map(|v| LogSource::Branch(v.clone().into()))
                .unwrap_or_default(),
            Some(LOG_SOURCE_SHA) => state
                .log_source_value
                .as_ref()
                .and_then(|v| Oid::from_str(v).ok())
                .map(LogSource::Sha)
                .unwrap_or_default(),
            Some(LOG_SOURCE_PATH) => state
                .log_source_value
                .as_ref()
                .and_then(|v| RepoPath::new(v).ok())
                .map(LogSource::Path)
                .unwrap_or_default(),
            None | Some(_) => LogSource::default(),
        }
    }

    pub fn deserialize_log_order(state: &SerializedGitGraphState) -> LogOrder {
        match state.log_order {
            Some(LOG_ORDER_DATE) => LogOrder::DateOrder,
            Some(LOG_ORDER_TOPO) => LogOrder::TopoOrder,
            Some(LOG_ORDER_AUTHOR_DATE) => LogOrder::AuthorDateOrder,
            Some(LOG_ORDER_REVERSE) => LogOrder::ReverseChronological,
            _ => LogOrder::default(),
        }
    }

    /// The bit each display column's hidden flag is stored in, indexed by display column.
    /// The refs column uses bit 5 for backward compatibility with previously saved masks.
    pub fn hidden_column_bits(log_source: &LogSource) -> &'static [usize] {
        match log_source {
            LogSource::Path(_) => &[0, 1, 2, 3],
            _ => &[5, 0, 1, 2, 3, 4],
        }
    }

    /// Packs the per-column visibility mask (in display order) into a bitmask using
    /// `column_bits` from [`hidden_column_bits`], so it fits in a single integer database
    /// column regardless of column count.
    pub fn serialize_hidden_columns(hidden: &[bool], column_bits: &[usize]) -> i32 {
        hidden.iter().zip(column_bits).fold(
            0,
            |bits, (&is_hidden, &bit)| {
                if is_hidden { bits | (1 << bit) } else { bits }
            },
        )
    }

    /// Inverse of [`serialize_hidden_columns`]. Bits not listed in `column_bits` are ignored,
    /// and unset bits default to visible, so a mask saved before a column existed shows it.
    pub fn deserialize_hidden_columns(bits: i32, column_bits: &[usize]) -> Vec<bool> {
        column_bits
            .iter()
            .map(|&bit| bits & (1 << bit) != 0)
            .collect()
    }

    #[derive(Debug, Default, Clone)]
    pub struct SerializedGitGraphState {
        pub log_source_type: Option<i32>,
        pub log_source_value: Option<String>,
        pub log_order: Option<i32>,
        pub selected_sha: Option<String>,
        pub search_query: Option<String>,
        pub search_case_sensitive: Option<bool>,
        pub hidden_columns: Option<i32>,
    }

    impl GitGraphsDb {
        query! {
            pub async fn save_git_graph(
                item_id: workspace::ItemId,
                workspace_id: workspace::WorkspaceId,
                repo_working_path: String,
                log_source_type: Option<i32>,
                log_source_value: Option<String>,
                log_order: Option<i32>,
                selected_sha: Option<String>,
                search_query: Option<String>,
                search_case_sensitive: Option<bool>,
                hidden_columns: Option<i32>
            ) -> Result<()> {
                INSERT OR REPLACE INTO git_graphs(
                    item_id, workspace_id, repo_working_path,
                    log_source_type, log_source_value, log_order,
                    selected_sha, search_query, search_case_sensitive,
                    hidden_columns
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            }
        }

        query! {
            pub fn get_git_graph(
                item_id: workspace::ItemId,
                workspace_id: workspace::WorkspaceId
            ) -> Result<Option<(
                PathBuf,
                Option<i32>,
                Option<String>,
                Option<i32>,
                Option<String>,
                Option<String>,
                Option<bool>,
                Option<i32>
            )>> {
                SELECT
                    repo_working_path,
                    log_source_type,
                    log_source_value,
                    log_order,
                    selected_sha,
                    search_query,
                    search_case_sensitive,
                    hidden_columns
                FROM git_graphs
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl GitGraph {
    pub fn search_for_test(&mut self, query: SharedString, cx: &mut Context<Self>) {
        self.search(query, cx);
    }

    pub fn selected_commit_sha_for_test(&self) -> Option<Oid> {
        let idx = self.selected_entry_idx?;
        Some(self.graph_data.commits.get(idx)?.data.sha)
    }

    pub fn search_matches_for_test(&self) -> Vec<Oid> {
        self.search_state.matches.iter().copied().collect()
    }

    pub fn initial_commit_data_for_test(&self) -> Vec<Arc<InitialGraphCommitData>> {
        self.graph_data
            .commits
            .iter()
            .map(|commit| commit.data.clone())
            .collect()
    }

    pub fn commit_count_and_loading_state_for_test(
        &mut self,
        cx: &mut Context<Self>,
    ) -> (usize, bool) {
        self.commit_count_and_loading_state(cx)
    }

    pub fn log_source_for_test(&self) -> &LogSource {
        &self.log_source
    }
}

/// Generates a random commit DAG suitable for testing git graph rendering.
///
/// The commits are ordered newest-first (like git log output), so:
/// - Index 0 = most recent commit (HEAD)
/// - Last index = oldest commit (root, has no parents)
/// - Parents of commit at index I must have index > I
///
/// When `adversarial` is true, generates complex topologies with many branches
/// and octopus merges. Otherwise generates more realistic linear histories
/// with occasional branches.
#[cfg(any(test, feature = "test-support"))]
pub fn generate_random_commit_dag(
    rng: &mut rand::rngs::StdRng,
    num_commits: usize,
    adversarial: bool,
) -> Vec<Arc<InitialGraphCommitData>> {
    use rand::Rng as _;

    if num_commits == 0 {
        return Vec::new();
    }

    let mut commits: Vec<Arc<InitialGraphCommitData>> = Vec::with_capacity(num_commits);
    let oids: Vec<Oid> = (0..num_commits).map(|_| Oid::random(rng)).collect();

    for i in 0..num_commits {
        let sha = oids[i];

        let parents = if i == num_commits - 1 {
            smallvec![]
        } else {
            generate_parents_from_oids(rng, &oids, i, num_commits, adversarial)
        };

        let ref_names = if i == 0 {
            vec!["HEAD".into(), "main".into()]
        } else if adversarial && rng.random_bool(0.1) {
            vec![format!("branch-{i}").into()]
        } else {
            Vec::new()
        };

        commits.push(Arc::new(InitialGraphCommitData {
            sha,
            parents,
            ref_names,
        }));
    }

    commits
}

#[cfg(any(test, feature = "test-support"))]
fn generate_parents_from_oids(
    rng: &mut rand::rngs::StdRng,
    oids: &[Oid],
    current_idx: usize,
    num_commits: usize,
    adversarial: bool,
) -> SmallVec<[Oid; 1]> {
    use rand::{Rng as _, seq::SliceRandom as _};

    let remaining = num_commits - current_idx - 1;
    if remaining == 0 {
        return smallvec![];
    }

    if adversarial {
        let merge_chance = 0.4;
        let octopus_chance = 0.15;

        if remaining >= 3 && rng.random_bool(octopus_chance) {
            let num_parents = rng.random_range(3..=remaining.min(5));
            let mut parent_indices: Vec<usize> = (current_idx + 1..num_commits).collect();
            parent_indices.shuffle(rng);
            parent_indices
                .into_iter()
                .take(num_parents)
                .map(|idx| oids[idx])
                .collect()
        } else if remaining >= 2 && rng.random_bool(merge_chance) {
            let mut parent_indices: Vec<usize> = (current_idx + 1..num_commits).collect();
            parent_indices.shuffle(rng);
            parent_indices
                .into_iter()
                .take(2)
                .map(|idx| oids[idx])
                .collect()
        } else {
            let parent_idx = rng.random_range(current_idx + 1..num_commits);
            smallvec![oids[parent_idx]]
        }
    } else {
        let merge_chance = 0.15;
        let skip_chance = 0.1;

        if remaining >= 2 && rng.random_bool(merge_chance) {
            let first_parent = current_idx + 1;
            let second_parent = rng.random_range(current_idx + 2..num_commits);
            smallvec![oids[first_parent], oids[second_parent]]
        } else if rng.random_bool(skip_chance) && remaining >= 2 {
            let skip = rng.random_range(1..remaining.min(3));
            smallvec![oids[current_idx + 1 + skip]]
        } else {
            smallvec![oids[current_idx + 1]]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result, bail};
    use collections::{HashMap, HashSet};
    use fs::FakeFs;
    use git::Oid;
    use git::repository::{CommitData, InitialGraphCommitData};
    use gpui::{TestAppContext, UpdateGlobal};
    use project::git_store::{GitStoreEvent, RepositoryEvent};
    use project::{
        GIT_COMMAND_TASK_TAG, Project, TaskSourceKind, task_store::TaskSettingsLocation,
    };
    use rand::prelude::*;
    use serde_json::json;
    use settings::{SettingsStore, ThemeSettingsContent};
    use smallvec::{SmallVec, smallvec};
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    #[gpui::test]
    fn test_graph_dates_use_date_format(cx: &mut App) {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        ProjectSettings::register(cx);
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.git.get_or_insert_default().date_format = Some("%Y".into());
            });
        });
        let timestamp = time::macros::datetime!(2024-06-08 12:34 UTC).unix_timestamp();
        assert!(format_timestamp(timestamp, GitDateStyle::Relative, cx).ends_with(" ago"));
        assert_eq!(
            format_timestamp(timestamp, GitDateStyle::Absolute, cx),
            "2024"
        );
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            language_model::init(cx);
            crate::init(cx);
        });
    }

    fn build_oid_to_row_map(graph: &GraphData) -> HashMap<Oid, usize> {
        graph
            .commits
            .iter()
            .enumerate()
            .map(|(idx, entry)| (entry.data.sha, idx))
            .collect()
    }

    fn verify_commit_order(
        graph: &GraphData,
        commits: &[Arc<InitialGraphCommitData>],
    ) -> Result<()> {
        if graph.commits.len() != commits.len() {
            bail!(
                "Commit count mismatch: graph has {} commits, expected {}",
                graph.commits.len(),
                commits.len()
            );
        }

        for (idx, (graph_commit, expected_commit)) in
            graph.commits.iter().zip(commits.iter()).enumerate()
        {
            if graph_commit.data.sha != expected_commit.sha {
                bail!(
                    "Commit order mismatch at index {}: graph has {:?}, expected {:?}",
                    idx,
                    graph_commit.data.sha,
                    expected_commit.sha
                );
            }
        }

        Ok(())
    }

    fn verify_line_endpoints(graph: &GraphData, oid_to_row: &HashMap<Oid, usize>) -> Result<()> {
        for line in &graph.lines {
            let child_row = *oid_to_row
                .get(&line.child)
                .context("Line references non-existent child commit")?;

            let parent_row = *oid_to_row
                .get(&line.parent)
                .context("Line references non-existent parent commit")?;

            if child_row >= parent_row {
                bail!(
                    "child_row ({}) must be < parent_row ({})",
                    child_row,
                    parent_row
                );
            }

            if line.full_interval.start != child_row {
                bail!(
                    "full_interval.start ({}) != child_row ({})",
                    line.full_interval.start,
                    child_row
                );
            }

            if line.full_interval.end != parent_row {
                bail!(
                    "full_interval.end ({}) != parent_row ({})",
                    line.full_interval.end,
                    parent_row
                );
            }

            if let Some(last_segment) = line.segments.last() {
                let segment_end_row = match last_segment {
                    CommitLineSegment::Straight { to_row } => *to_row,
                    CommitLineSegment::Curve { on_row, .. } => *on_row,
                };

                if segment_end_row != line.full_interval.end {
                    bail!(
                        "last segment ends at row {} but full_interval.end is {}",
                        segment_end_row,
                        line.full_interval.end
                    );
                }
            }
        }

        Ok(())
    }

    fn verify_column_correctness(
        graph: &GraphData,
        oid_to_row: &HashMap<Oid, usize>,
    ) -> Result<()> {
        for line in &graph.lines {
            let child_row = *oid_to_row
                .get(&line.child)
                .context("Line references non-existent child commit")?;

            let parent_row = *oid_to_row
                .get(&line.parent)
                .context("Line references non-existent parent commit")?;

            let child_lane = graph.commits[child_row].lane;
            if line.child_column != child_lane {
                bail!(
                    "child_column ({}) != child's lane ({})",
                    line.child_column,
                    child_lane
                );
            }

            let mut current_column = line.child_column;
            for segment in &line.segments {
                if let CommitLineSegment::Curve { to_column, .. } = segment {
                    current_column = *to_column;
                }
            }

            let parent_lane = graph.commits[parent_row].lane;
            if current_column != parent_lane {
                bail!(
                    "ending column ({}) != parent's lane ({})",
                    current_column,
                    parent_lane
                );
            }
        }

        Ok(())
    }

    fn verify_segment_continuity(graph: &GraphData) -> Result<()> {
        for line in &graph.lines {
            if line.segments.is_empty() {
                bail!("Line has no segments");
            }

            let mut current_row = line.full_interval.start;

            for (idx, segment) in line.segments.iter().enumerate() {
                let segment_end_row = match segment {
                    CommitLineSegment::Straight { to_row } => *to_row,
                    CommitLineSegment::Curve { on_row, .. } => *on_row,
                };

                if segment_end_row < current_row {
                    bail!(
                        "segment {} ends at row {} which is before current row {}",
                        idx,
                        segment_end_row,
                        current_row
                    );
                }

                current_row = segment_end_row;
            }
        }

        Ok(())
    }

    fn verify_line_overlaps(graph: &GraphData) -> Result<()> {
        for line in &graph.lines {
            let child_row = line.full_interval.start;

            let mut current_column = line.child_column;
            let mut current_row = child_row;

            for segment in &line.segments {
                match segment {
                    CommitLineSegment::Straight { to_row } => {
                        for row in (current_row + 1)..*to_row {
                            if row < graph.commits.len() {
                                let commit_at_row = &graph.commits[row];
                                if commit_at_row.lane == current_column {
                                    bail!(
                                        "straight segment from row {} to {} in column {} passes through commit {:?} at row {}",
                                        current_row,
                                        to_row,
                                        current_column,
                                        commit_at_row.data.sha,
                                        row
                                    );
                                }
                            }
                        }
                        current_row = *to_row;
                    }
                    CommitLineSegment::Curve {
                        to_column, on_row, ..
                    } => {
                        current_column = *to_column;
                        current_row = *on_row;
                    }
                }
            }
        }

        Ok(())
    }

    fn verify_keep_shared_parents_on_leftmost_lane(graph: &GraphData) -> Result<()> {
        let mut active_lane_parents: Vec<Option<Oid>> = Vec::new();
        let mut parent_to_lanes: HashMap<Oid, SmallVec<[usize; 1]>> = HashMap::default();

        for (row, entry) in graph.commits.iter().enumerate() {
            let pending_lanes = parent_to_lanes.remove(&entry.data.sha).unwrap_or_default();

            if pending_lanes.len() > 1
                && let Some(expected_lane) = pending_lanes.iter().copied().min()
                && entry.lane != expected_lane
            {
                bail!(
                    "commit {:?} at row {} uses lane {}, but shared parent should use leftmost pending lane {} from {:?}",
                    entry.data.sha,
                    row,
                    entry.lane,
                    expected_lane,
                    pending_lanes
                );
            }

            for lane in pending_lanes {
                let Some(active_lane_parent) = active_lane_parents.get_mut(lane) else {
                    bail!(
                        "commit {:?} at row {} was pending on missing lane {}",
                        entry.data.sha,
                        row,
                        lane
                    );
                };

                if *active_lane_parent != Some(entry.data.sha) {
                    bail!(
                        "commit {:?} at row {} was pending on lane {}, but that lane points to {:?}",
                        entry.data.sha,
                        row,
                        lane,
                        active_lane_parent
                    );
                }

                *active_lane_parent = None;
            }

            for (parent_index, parent) in entry.data.parents.iter().enumerate() {
                let lane = if parent_index == 0 {
                    entry.lane
                } else if let Some(empty_lane) =
                    active_lane_parents.iter().position(Option::is_none)
                {
                    empty_lane
                } else {
                    active_lane_parents.push(None);
                    active_lane_parents.len() - 1
                };

                if lane >= active_lane_parents.len() {
                    active_lane_parents.resize(lane + 1, None);
                }

                active_lane_parents[lane] = Some(*parent);
                parent_to_lanes.entry(*parent).or_default().push(lane);
            }
        }

        Ok(())
    }

    fn verify_coverage(graph: &GraphData) -> Result<()> {
        let mut expected_edges: HashSet<(Oid, Oid)> = HashSet::default();
        for entry in &graph.commits {
            for parent in &entry.data.parents {
                expected_edges.insert((entry.data.sha, *parent));
            }
        }

        let mut found_edges: HashSet<(Oid, Oid)> = HashSet::default();
        for line in &graph.lines {
            let edge = (line.child, line.parent);

            if !found_edges.insert(edge) {
                bail!(
                    "Duplicate line found for edge {:?} -> {:?}",
                    line.child,
                    line.parent
                );
            }

            if !expected_edges.contains(&edge) {
                bail!(
                    "Orphan line found: {:?} -> {:?} is not in the commit graph",
                    line.child,
                    line.parent
                );
            }
        }

        for (child, parent) in &expected_edges {
            if !found_edges.contains(&(*child, *parent)) {
                bail!("Missing line for edge {:?} -> {:?}", child, parent);
            }
        }

        assert_eq!(
            expected_edges.symmetric_difference(&found_edges).count(),
            0,
            "The symmetric difference should be zero"
        );

        Ok(())
    }

    fn verify_merge_line_optimality(
        graph: &GraphData,
        oid_to_row: &HashMap<Oid, usize>,
    ) -> Result<()> {
        for line in &graph.lines {
            let first_segment = line.segments.first();
            let is_merge_line = matches!(
                first_segment,
                Some(CommitLineSegment::Curve {
                    curve_kind: CurveKind::Merge,
                    ..
                })
            );

            if !is_merge_line {
                continue;
            }

            let child_row = *oid_to_row
                .get(&line.child)
                .context("Line references non-existent child commit")?;

            let parent_row = *oid_to_row
                .get(&line.parent)
                .context("Line references non-existent parent commit")?;

            let parent_lane = graph.commits[parent_row].lane;

            let Some(CommitLineSegment::Curve { to_column, .. }) = first_segment else {
                continue;
            };

            let curves_directly_to_parent = *to_column == parent_lane;

            if !curves_directly_to_parent {
                continue;
            }

            let curve_row = child_row + 1;
            let has_commits_in_path = graph.commits[curve_row..parent_row]
                .iter()
                .any(|c| c.lane == parent_lane);

            if has_commits_in_path {
                bail!(
                    "Merge line from {:?} to {:?} curves directly to parent lane {} but there are commits in that lane between rows {} and {}",
                    line.child,
                    line.parent,
                    parent_lane,
                    curve_row,
                    parent_row
                );
            }

            let curve_ends_at_parent = curve_row == parent_row;

            if curve_ends_at_parent {
                if line.segments.len() != 1 {
                    bail!(
                        "Merge line from {:?} to {:?} curves directly to parent (curve_row == parent_row), but has {} segments instead of 1 [MergeCurve]",
                        line.child,
                        line.parent,
                        line.segments.len()
                    );
                }
            } else {
                if line.segments.len() != 2 {
                    bail!(
                        "Merge line from {:?} to {:?} curves directly to parent lane without overlap, but has {} segments instead of 2 [MergeCurve, Straight]",
                        line.child,
                        line.parent,
                        line.segments.len()
                    );
                }

                let is_straight_segment = matches!(
                    line.segments.get(1),
                    Some(CommitLineSegment::Straight { .. })
                );

                if !is_straight_segment {
                    bail!(
                        "Merge line from {:?} to {:?} curves directly to parent lane without overlap, but second segment is not a Straight segment",
                        line.child,
                        line.parent
                    );
                }
            }
        }

        Ok(())
    }

    fn verify_all_invariants(
        graph: &GraphData,
        commits: &[Arc<InitialGraphCommitData>],
    ) -> Result<()> {
        let oid_to_row = build_oid_to_row_map(graph);

        verify_commit_order(graph, commits).context("commit order")?;
        verify_line_endpoints(graph, &oid_to_row).context("line endpoints")?;
        verify_column_correctness(graph, &oid_to_row).context("column correctness")?;
        verify_segment_continuity(graph).context("segment continuity")?;
        verify_merge_line_optimality(graph, &oid_to_row).context("merge line optimality")?;
        verify_keep_shared_parents_on_leftmost_lane(graph)
            .context("keep shared parents on leftmost lane")?;
        verify_coverage(graph).context("coverage")?;
        verify_line_overlaps(graph).context("line overlaps")?;
        Ok(())
    }

    #[test]
    fn primary_ref_badge_prefers_the_checked_out_branch() {
        let badge = |decoration: &str, is_remote_only: bool| RefBadge {
            decoration: SharedString::from(decoration.to_string()),
            remotes: Vec::new(),
            is_remote_only,
        };
        let head = Some(SharedString::from("main"));
        let upstream = Some(SharedString::from("origin/main"));

        let badges = vec![
            badge("agent-branch", false),
            badge("origin/main", true),
            badge("HEAD -> main", false),
        ];
        assert_eq!(
            GitGraph::primary_ref_badge(&badges, &head, &upstream),
            Some((2, true))
        );

        // The upstream is preferred when the branch is elsewhere, but only the
        // checked-out branch carries the check.
        let badges = vec![badge("feature", false), badge("origin/main", true)];
        assert_eq!(
            GitGraph::primary_ref_badge(&badges, &head, &upstream),
            Some((1, false))
        );

        let badges = vec![
            badge("tag: v1.0", false),
            badge("origin/feature", true),
            badge("feature", false),
        ];
        assert_eq!(
            GitGraph::primary_ref_badge(&badges, &head, &upstream),
            Some((2, false))
        );

        let badges = vec![badge("tag: v1.0", false), badge("origin/feature", true)];
        assert_eq!(
            GitGraph::primary_ref_badge(&badges, &head, &upstream),
            Some((1, false))
        );

        assert_eq!(GitGraph::primary_ref_badge(&[], &head, &upstream), None);
    }

    fn ref_badges_for(ref_names: &[&str], remotes: &[&str]) -> Vec<RefBadge> {
        let ref_names = ref_names
            .iter()
            .map(|name| SharedString::from(name.to_string()))
            .collect::<Vec<_>>();
        let remotes = remotes
            .iter()
            .map(|remote| remote.to_string())
            .collect::<Vec<_>>();
        GitGraph::ref_badges(&ref_names, &remotes)
    }

    #[test]
    fn ref_badges_fold_remotes_and_hide_head() {
        let badges = |ref_names: &[&str], remotes: &[&str]| {
            ref_badges_for(ref_names, remotes)
                .into_iter()
                .map(|badge| {
                    (
                        badge.label().to_string(),
                        badge.remotes_tooltip().map(|tooltip| tooltip.to_string()),
                        badge.is_remote_only,
                    )
                })
                .collect::<Vec<_>>()
        };
        let also_on = |remotes: &str| Some(format!("Also on {remotes}"));

        assert_eq!(
            badges(
                &["HEAD -> master", "origin/master", "origin/HEAD"],
                &["origin"]
            ),
            vec![("master".to_string(), also_on("origin"), false)]
        );
        assert_eq!(
            badges(
                &["master", "upstream/master", "origin/master", "tag: v1.0"],
                &["origin", "upstream"]
            ),
            vec![
                ("master".to_string(), also_on("upstream, origin"), false),
                ("tag: v1.0".to_string(), None, false),
            ]
        );
        assert_eq!(
            badges(&["origin/feature", "HEAD -> master"], &["origin"]),
            vec![
                ("origin/feature".to_string(), None, true),
                ("master".to_string(), None, false),
            ]
        );
        assert_eq!(badges(&["HEAD"], &["origin"]), Vec::new());
        assert_eq!(
            badges(&["feature/login", "origin/feature/login"], &["origin"]),
            vec![("feature/login".to_string(), also_on("origin"), false)]
        );
        assert_eq!(
            badges(
                &["HEAD -> main", "team/origin/main"],
                &["origin", "team/origin"]
            ),
            vec![("main".to_string(), also_on("team/origin"), false)]
        );
    }

    /// Which chip the refs column shows for a row, and whether it has the check.
    fn primary_chip(ref_names: &[&str]) -> Option<(String, Option<String>, bool, bool)> {
        let head = Some(SharedString::from("master"));
        let upstream = Some(SharedString::from("origin/master"));
        let badges = ref_badges_for(ref_names, &["origin"]);
        let (index, is_head) = GitGraph::primary_ref_badge(&badges, &head, &upstream)?;
        let badge = badges.get(index)?;
        Some((
            badge.label().to_string(),
            badge.remotes_tooltip().map(|tooltip| tooltip.to_string()),
            badge.is_remote_only,
            is_head,
        ))
    }

    #[test]
    fn only_the_checked_out_branch_chip_has_the_check() {
        // In sync with its remote: one chip, the remote folded in, with the check.
        assert_eq!(
            primary_chip(&["HEAD -> master", "origin/master", "origin/HEAD"]),
            Some((
                "master".to_string(),
                Some("Also on origin".to_string()),
                false,
                true
            ))
        );

        // Ahead of its remote: the branch keeps the check on its commit and the
        // remote keeps its own chip on the older one, without a check.
        assert_eq!(
            primary_chip(&["HEAD -> master"]),
            Some(("master".to_string(), None, false, true))
        );
        assert_eq!(
            primary_chip(&["origin/master", "origin/HEAD"]),
            Some(("origin/master".to_string(), None, true, false))
        );

        // A local branch that is not checked out never gets the check either.
        assert_eq!(
            primary_chip(&["feature", "origin/feature"]),
            Some((
                "feature".to_string(),
                Some("Also on origin".to_string()),
                false,
                false
            ))
        );

        // The detail panel checks every chip on its own.
        let head = Some(SharedString::from("master"));
        let checked = ref_badges_for(
            &[
                "HEAD -> master",
                "origin/master",
                "feature",
                "origin/feature-2",
            ],
            &["origin"],
        )
        .into_iter()
        .filter(|badge| GitGraph::is_head_ref(&badge.decoration, &head))
        .map(|badge| badge.label().to_string())
        .collect::<Vec<_>>();
        assert_eq!(checked, vec!["master".to_string()]);
        assert!(!GitGraph::is_head_ref("origin/master", &head));
    }

    #[test]
    fn the_uncommitted_row_leaves_the_branch_chip_on_its_commit() {
        let head = Oid::from_bytes(&[1; 20]).expect("20 bytes make an oid");
        let mut graph_data = GraphData::new(8);
        graph_data.uncommitted_rows = vec![UncommittedRow {
            worktree: None,
            parent: Some(head),
        }];
        graph_data.add_commits(&[Arc::new(InitialGraphCommitData {
            sha: head,
            parents: smallvec![],
            ref_names: vec!["HEAD -> master".into(), "origin/master".into()],
        })]);

        assert_eq!(graph_data.uncommitted_row_count, 1);
        let head_branch = Some(SharedString::from("master"));
        let upstream = Some(SharedString::from("origin/master"));
        // Each row's main chip: (label, remotes, has the check).
        let chips = graph_data
            .commits
            .iter()
            .map(|row| {
                let badges = GitGraph::ref_badges(&row.data.ref_names, &["origin".to_string()]);
                let (index, is_head) =
                    GitGraph::primary_ref_badge(&badges, &head_branch, &upstream)?;
                let badge = badges.get(index)?;
                Some((badge.label().to_string(), badge.remotes.clone(), is_head))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            chips,
            vec![
                None,
                Some((
                    "master".to_string(),
                    vec![SharedString::from("origin")],
                    true
                )),
            ],
            "the uncommitted row has no chip; HEAD's commit shows the one checked chip"
        );
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn test_git_script_env_passes_arguments_through_the_shell_verbatim() {
        let args = vec![
            "HEAD@{1}".to_string(),
            "a message with spaces".to_string(),
            "it's \"quoted\" $HOME `tick` ; & | @{x}".to_string(),
            String::new(),
        ];
        let env = git_script_env(
            r#"printf '%s\n' "$#" "$@""#,
            args.clone(),
            HashMap::default(),
        );

        // Tasks run through the user's shell, which is where arguments used to
        // be split and expanded.
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("powershell.exe");
            command.args(["-NoProfile", "-Command"]);
            command
        } else {
            let mut command = std::process::Command::new("sh");
            command.arg("-c");
            command
        };
        let output = command
            .arg(format!("git {GIT_SCRIPT_ALIAS}"))
            .current_dir(std::env::temp_dir())
            .envs(&env)
            .output()
            .expect("running git through the shell");
        assert!(output.status.success(), "{output:?}");

        let stdout = String::from_utf8(output.stdout).expect("utf-8 output");
        let mut expected = vec![args.len().to_string()];
        expected.extend(args);
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            expected.iter().map(String::as_str).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_git_graph_merge_commits() {
        let mut rng = StdRng::seed_from_u64(42);

        let oid1 = Oid::random(&mut rng);
        let oid2 = Oid::random(&mut rng);
        let oid3 = Oid::random(&mut rng);
        let oid4 = Oid::random(&mut rng);

        let commits = vec![
            Arc::new(InitialGraphCommitData {
                sha: oid1,
                parents: smallvec![oid2, oid3],
                ref_names: vec!["HEAD".into()],
            }),
            Arc::new(InitialGraphCommitData {
                sha: oid2,
                parents: smallvec![oid4],
                ref_names: vec![],
            }),
            Arc::new(InitialGraphCommitData {
                sha: oid3,
                parents: smallvec![oid4],
                ref_names: vec![],
            }),
            Arc::new(InitialGraphCommitData {
                sha: oid4,
                parents: smallvec![],
                ref_names: vec![],
            }),
        ];

        let mut graph_data = GraphData::new(8);
        graph_data.add_commits(&commits);

        if let Err(error) = verify_all_invariants(&graph_data, &commits) {
            panic!("Graph invariant violation for merge commits:\n{}", error);
        }
    }

    #[test]
    fn test_git_graph_linear_commits() {
        let mut rng = StdRng::seed_from_u64(42);

        let oid1 = Oid::random(&mut rng);
        let oid2 = Oid::random(&mut rng);
        let oid3 = Oid::random(&mut rng);

        let commits = vec![
            Arc::new(InitialGraphCommitData {
                sha: oid1,
                parents: smallvec![oid2],
                ref_names: vec!["HEAD".into()],
            }),
            Arc::new(InitialGraphCommitData {
                sha: oid2,
                parents: smallvec![oid3],
                ref_names: vec![],
            }),
            Arc::new(InitialGraphCommitData {
                sha: oid3,
                parents: smallvec![],
                ref_names: vec![],
            }),
        ];

        let mut graph_data = GraphData::new(8);
        graph_data.add_commits(&commits);

        if let Err(error) = verify_all_invariants(&graph_data, &commits) {
            panic!("Graph invariant violation for linear commits:\n{}", error);
        }
    }

    #[test]
    fn test_git_graph_random_commits() {
        for seed in 0..100 {
            let mut rng = StdRng::seed_from_u64(seed);

            let adversarial = rng.random_bool(0.2);
            let num_commits = if adversarial {
                rng.random_range(10..100)
            } else {
                rng.random_range(5..50)
            };

            let commits = generate_random_commit_dag(&mut rng, num_commits, adversarial);

            assert_eq!(
                num_commits,
                commits.len(),
                "seed={}: Generate random commit dag didn't generate the correct amount of commits",
                seed
            );

            let mut graph_data = GraphData::new(8);
            graph_data.add_commits(&commits);

            if let Err(error) = verify_all_invariants(&graph_data, &commits) {
                panic!(
                    "Graph invariant violation (seed={}, adversarial={}, num_commits={}):\n{:#}",
                    seed, adversarial, num_commits, error
                );
            }
        }
    }

    // The full integration test has less iterations because it's significantly slower
    // than the random commit test
    #[gpui::test(iterations = 10)]
    async fn test_git_graph_random_integration(mut rng: StdRng, cx: &mut TestAppContext) {
        init_test(cx);

        let adversarial = rng.random_bool(0.2);
        let num_commits = if adversarial {
            rng.random_range(10..100)
        } else {
            rng.random_range(5..50)
        };

        let commits = generate_random_commit_dag(&mut rng, num_commits, adversarial);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        fs.set_graph_commits(Path::new("/project/.git"), commits.clone());

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        repository.update(cx, |repo, cx| {
            repo.graph_data(LogSource::default(), LogOrder::default(), 0..usize::MAX, cx);
        });
        cx.run_until_parked();

        let graph_commits: Vec<Arc<InitialGraphCommitData>> = repository.update(cx, |repo, cx| {
            repo.graph_data(LogSource::default(), LogOrder::default(), 0..usize::MAX, cx)
                .commits
                .to_vec()
        });

        let mut graph_data = GraphData::new(8);
        graph_data.add_commits(&graph_commits);

        if let Err(error) = verify_all_invariants(&graph_data, &commits) {
            panic!(
                "Graph invariant violation (adversarial={}, num_commits={}):\n{:#}",
                adversarial, num_commits, error
            );
        }
    }

    #[gpui::test]
    async fn test_empty_nested_repository_graph_stops_loading(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                "repo_a": {
                    ".git": {},
                    "file_a.txt": "content",
                },
                "repo_b": {
                    ".git": {},
                    "file_b.txt": "content",
                },
            }),
        )
        .await;

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            assert_eq!(project.repositories(cx).len(), 2);
            project
                .active_repository(cx)
                .expect("should have an active repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let (commit_count, is_loading) = git_graph.update(cx, |graph, cx| {
            graph.commit_count_and_loading_state_for_test(cx)
        });

        assert_eq!(commit_count, 0);
        assert!(!is_loading, "empty graph data should stop loading");
    }

    #[gpui::test]
    async fn test_initial_graph_data_not_cleared_on_initial_loading(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let mut rng = StdRng::seed_from_u64(42);
        let commits = generate_random_commit_dag(&mut rng, 10, false);
        fs.set_graph_commits(Path::new("/project/.git"), commits.clone());

        let project = Project::test(fs.clone(), [], cx).await;
        let observed_repository_events = Arc::new(Mutex::new(Vec::new()));
        project.update(cx, |project, cx| {
            let observed_repository_events = observed_repository_events.clone();
            cx.subscribe(project.git_store(), move |_, _, event, _| {
                if let GitStoreEvent::RepositoryUpdated(_, repository_event, true) = event {
                    observed_repository_events
                        .lock()
                        .expect("repository event mutex should be available")
                        .push(repository_event.clone());
                }
            })
            .detach();
        });
        project
            .update(cx, |project, cx| {
                project.create_worktree("/project", true, cx)
            })
            .await
            .unwrap();
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        repository.update(cx, |repo, cx| {
            repo.graph_data(LogSource::default(), LogOrder::default(), 0..usize::MAX, cx);
        });

        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        cx.run_until_parked();

        let observed_repository_events = observed_repository_events
            .lock()
            .expect("repository event mutex should be available");
        assert!(
            observed_repository_events
                .iter()
                .any(|event| matches!(event, RepositoryEvent::HeadChanged)),
            "initial repository scan should emit HeadChanged"
        );
        let commit_count_after = repository.read_with(cx, |repo, _| {
            repo.get_graph_data(LogSource::default(), LogOrder::default())
                .map(|data| data.commit_data.len())
                .unwrap()
        });
        assert_eq!(
            commits.len(),
            commit_count_after,
            "initial_graph_data should remain populated after events emitted by initial repository scan"
        );
    }

    fn test_oid(byte: u8) -> Oid {
        Oid::from_bytes(&[byte; 20]).expect("test oid should be valid")
    }

    fn set_linear_history(fs: &FakeFs, newest_first: &[Oid]) {
        let dot_git = Path::new("/project/.git");
        let parents_of = |index: usize| -> SmallVec<[Oid; 1]> {
            newest_first.get(index + 1).copied().into_iter().collect()
        };
        fs.set_graph_commits(
            dot_git,
            newest_first
                .iter()
                .enumerate()
                .map(|(index, sha)| {
                    Arc::new(InitialGraphCommitData {
                        sha: *sha,
                        parents: parents_of(index),
                        ref_names: if index == 0 {
                            vec!["HEAD".into(), "refs/heads/main".into()]
                        } else {
                            Vec::new()
                        },
                    })
                })
                .collect(),
        );
        fs.set_commit_data(
            dot_git,
            newest_first.iter().enumerate().map(|(index, sha)| {
                (
                    CommitData {
                        sha: *sha,
                        parents: parents_of(index),
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 0,
                        subject: "Subject".into(),
                        message: "Message".into(),
                    },
                    false,
                )
            }),
        );
        if let Some(head) = newest_first.first() {
            fs.with_git_state(dot_git, true, |state| {
                state.refs.insert("HEAD".into(), head.to_string());
            })
            .expect("fake repository should exist");
        }
    }

    async fn open_git_graph_with_history<'a>(
        fs: &Arc<FakeFs>,
        newest_first: &[Oid],
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<Project>,
        Entity<GitGraph>,
        &'a mut gpui::VisualTestContext,
    ) {
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;
        set_linear_history(fs, newest_first);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have an active repository")
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        (project, git_graph, cx)
    }

    async fn reload_git_graph(
        project: &Entity<Project>,
        git_graph: &Entity<GitGraph>,
        cx: &mut gpui::VisualTestContext,
    ) {
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        cx.run_until_parked();
        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| git_graph.clone().into_any_element(),
        );
        cx.run_until_parked();
    }

    fn selected_row_sha(graph: &GitGraph) -> Option<Oid> {
        let index = graph.selected_entry_idx?;
        Some(graph.graph_data.commits.get(index)?.data.sha)
    }

    #[gpui::test]
    async fn test_selection_follows_commit_after_head_changes(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let [first, second, third, fourth] = [1, 2, 3, 4].map(test_oid);
        let (project, git_graph, cx) =
            open_git_graph_with_history(&fs, &[third, second, first], cx).await;

        git_graph.update(cx, |graph, cx| {
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            graph.hovered_entry_idx = Some(1);
        });
        cx.run_until_parked();

        set_linear_history(&fs, &[fourth, third, second, first]);
        reload_git_graph(&project, &git_graph, cx).await;

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(2));
            assert_eq!(selected_row_sha(graph), Some(second));
            assert_eq!(graph.hovered_entry_idx, None);
            assert_eq!(
                graph
                    .selected_commit_message
                    .as_ref()
                    .map(|message| message.sha),
                Some(second)
            );
        });
    }

    #[gpui::test]
    async fn test_commit_details_are_kept_when_selected_commit_moves(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let [first, second, third, fourth] = [1, 2, 3, 4].map(test_oid);
        let (project, git_graph, cx) =
            open_git_graph_with_history(&fs, &[third, second, first], cx).await;

        git_graph.update(cx, |graph, cx| {
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
        });
        cx.run_until_parked();

        let expanded_dir = RepoPath::new("src").expect("repository path should be valid");
        let message_before_reload = git_graph.update(cx, |graph, _| {
            graph
                .changed_files_expanded_dirs
                .insert(expanded_dir.clone(), true);
            graph
                .selected_commit_message
                .as_ref()
                .map(|message| message.message.entity_id())
        });
        assert!(message_before_reload.is_some());

        set_linear_history(&fs, &[fourth, third, second, first]);
        reload_git_graph(&project, &git_graph, cx).await;

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(selected_row_sha(graph), Some(second));
            assert_eq!(
                graph
                    .selected_commit_message
                    .as_ref()
                    .map(|message| message.message.entity_id()),
                message_before_reload
            );
            assert_eq!(
                graph.changed_files_expanded_dirs.get(&expanded_dir),
                Some(&true)
            );
        });
    }

    #[gpui::test]
    async fn test_selection_is_cleared_when_selected_commit_is_removed(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let [first, second, third, rewritten] = [1, 2, 3, 4].map(test_oid);
        let (project, git_graph, cx) =
            open_git_graph_with_history(&fs, &[third, second, first], cx).await;

        git_graph.update(cx, |graph, cx| {
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
        });
        cx.run_until_parked();

        set_linear_history(&fs, &[rewritten, first]);
        reload_git_graph(&project, &git_graph, cx).await;

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.graph_data.commits.len(), 2);
            assert_eq!(graph.selected_entry_idx, None);
            assert_eq!(graph.selected_commit_sha, None);
            assert_eq!(graph.pending_select_sha, None);
            assert!(graph.selected_commit_message.is_none());
        });
    }

    #[gpui::test]
    async fn test_selection_is_kept_when_tag_is_created(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let [first, second, third] = [1, 2, 3].map(test_oid);
        let (project, git_graph, cx) =
            open_git_graph_with_history(&fs, &[third, second, first], cx).await;

        git_graph.update(cx, |graph, cx| {
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
        });
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have an active repository")
        });
        repository
            .update(cx, |repository, _| {
                repository.create_tag("v1.0.0".to_string(), third.to_string())
            })
            .await
            .expect("tag job should not be cancelled")
            .expect("tag should be created");
        reload_git_graph(&project, &git_graph, cx).await;

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.graph_data.commits.len(), 3);
            assert_eq!(selected_row_sha(graph), Some(second));
        });
    }

    #[gpui::test]
    async fn test_reload_selects_pending_commit_over_previous_selection(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let [first, second, third, fourth] = [1, 2, 3, 4].map(test_oid);
        let (project, git_graph, cx) =
            open_git_graph_with_history(&fs, &[third, second, first], cx).await;

        git_graph.update(cx, |graph, cx| {
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            graph.select_commit_by_sha(fourth, cx);
            assert_eq!(graph.pending_select_sha, Some(fourth));
        });
        cx.run_until_parked();

        set_linear_history(&fs, &[fourth, third, second, first]);
        reload_git_graph(&project, &git_graph, cx).await;

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(selected_row_sha(graph), Some(fourth));
            assert_eq!(graph.pending_select_sha, None);
        });
    }

    #[gpui::test]
    async fn test_selecting_or_cancelling_drops_pending_selection(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let [first, second, third] = [1, 2, 3].map(test_oid);
        let (_project, git_graph, cx) =
            open_git_graph_with_history(&fs, &[third, second, first], cx).await;

        git_graph.update(cx, |graph, cx| {
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            graph.pending_select_sha = Some(first);
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            assert_eq!(graph.pending_select_sha, None);
        });

        git_graph.update_in(cx, |graph, window, cx| {
            graph.pending_select_sha = Some(first);
            graph.cancel(&Cancel, window, cx);
            assert_eq!(graph.pending_select_sha, None);
            assert_eq!(graph.selected_entry_idx, None);
        });
    }

    #[gpui::test]
    async fn test_initial_graph_data_propagates_error(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        fs.set_graph_error(
            Path::new("/project/.git"),
            Some("fatal: bad default revision 'HEAD'".to_string()),
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        repository.update(cx, |repo, cx| {
            repo.graph_data(LogSource::default(), LogOrder::default(), 0..usize::MAX, cx);
        });

        cx.run_until_parked();

        let error = repository.read_with(cx, |repo, _| {
            repo.get_graph_data(LogSource::default(), LogOrder::default())
                .and_then(|data| data.error.clone())
        });

        assert!(
            error.is_some(),
            "graph data should contain an error after initial_graph_data fails"
        );
        let error_message = error.unwrap();
        assert!(
            error_message.contains("bad default revision"),
            "error should contain the git error message, got: {}",
            error_message
        );
    }

    #[gpui::test]
    async fn test_graph_data_repopulated_from_cache_after_repo_switch(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project_a"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;
        fs.insert_tree(
            Path::new("/project_b"),
            json!({
                ".git": {},
                "other.txt": "content",
            }),
        )
        .await;

        let mut rng = StdRng::seed_from_u64(42);
        let commits = generate_random_commit_dag(&mut rng, 10, false);
        fs.set_graph_commits(Path::new("/project_a/.git"), commits.clone());

        let project = Project::test(
            fs.clone(),
            [Path::new("/project_a"), Path::new("/project_b")],
            cx,
        )
        .await;
        cx.run_until_parked();

        let (first_repository, second_repository) = project.read_with(cx, |project, cx| {
            let mut first_repository = None;
            let mut second_repository = None;

            for repository in project.repositories(cx).values() {
                let work_directory_abs_path = &repository.read(cx).work_directory_abs_path;
                if work_directory_abs_path.as_ref() == Path::new("/project_a") {
                    first_repository = Some(repository.clone());
                } else if work_directory_abs_path.as_ref() == Path::new("/project_b") {
                    second_repository = Some(repository.clone());
                }
            }

            (
                first_repository.expect("should have repository for /project_a"),
                second_repository.expect("should have repository for /project_b"),
            )
        });
        first_repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
        cx.run_until_parked();

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });

        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                first_repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        // Verify initial graph data is loaded
        let initial_commit_count =
            git_graph.read_with(&*cx, |graph, _| graph.graph_data.commits.len());
        assert!(
            initial_commit_count > 0,
            "graph data should have been loaded, got 0 commits"
        );

        git_graph.update(cx, |graph, cx| {
            graph.set_repo_id(second_repository.read(cx).id, cx)
        });
        cx.run_until_parked();

        let commit_count_after_clear =
            git_graph.read_with(&*cx, |graph, _| graph.graph_data.commits.len());
        assert_eq!(
            commit_count_after_clear, 0,
            "graph_data should be cleared after switching away"
        );

        git_graph.update(cx, |graph, cx| {
            graph.set_repo_id(first_repository.read(cx).id, cx)
        });
        cx.run_until_parked();

        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| git_graph.clone().into_any_element(),
        );
        cx.run_until_parked();

        // Verify graph data is reloaded from repository cache on switch back
        let reloaded_commit_count =
            git_graph.read_with(&*cx, |graph, _| graph.graph_data.commits.len());
        assert_eq!(
            reloaded_commit_count,
            commits.len(),
            "graph data should be reloaded after switching back"
        );
    }

    #[gpui::test]
    async fn test_file_history_action_uses_git_panel_and_editor_sources(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new(util::path!("/project")),
            json!({
                ".git": {},
                "tracked1.txt": "tracked 1",
                "tracked2.txt": "tracked 2",
            }),
        )
        .await;
        fs.set_status_for_repo(
            Path::new(util::path!("/project/.git")),
            &[
                ("tracked1.txt", StatusCode::Modified.worktree()),
                ("tracked2.txt", StatusCode::Modified.worktree()),
            ],
        );

        let commits = vec![Arc::new(InitialGraphCommitData {
            sha: Oid::from_bytes(&[1; 20]).unwrap(),
            parents: smallvec![],
            ref_names: vec!["HEAD".into(), "refs/heads/main".into()],
        })];
        fs.set_graph_commits(Path::new(util::path!("/project/.git")), commits);

        let project = Project::test(fs.clone(), [Path::new(util::path!("/project"))], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have active repository")
        });
        let tracked1_repo_path = RepoPath::new(&"tracked1.txt").unwrap();
        let tracked2_repo_path = RepoPath::new(&"tracked2.txt").unwrap();
        let tracked1 = repository
            .read_with(cx, |repository, cx| {
                repository.repo_path_to_project_path(&tracked1_repo_path, cx)
            })
            .expect("tracked1 should resolve to project path");
        let tracked2 = repository
            .read_with(cx, |repository, cx| {
                repository.repo_path_to_project_path(&tracked2_repo_path, cx)
            })
            .expect("tracked2 should resolve to project path");

        let workspace_window = cx.add_window(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = workspace_window
            .read_with(cx, |multi, _| multi.workspace().clone())
            .expect("workspace should exist");

        let (weak_workspace, async_window_cx) = workspace_window
            .update(cx, |multi, window, cx| {
                (multi.workspace().downgrade(), window.to_async(cx))
            })
            .expect("window should be available");
        cx.background_executor.allow_parking();
        let git_panel = cx
            .foreground_executor()
            .clone()
            .block_test(crate::git_panel::GitPanel::load(
                weak_workspace,
                async_window_cx,
            ))
            .expect("git panel should load");
        cx.background_executor.forbid_parking();

        workspace_window
            .update(cx, |multi, window, cx| {
                let workspace = multi.workspace();
                workspace.update(cx, |workspace, cx| {
                    workspace.add_panel(git_panel.clone(), window, cx);
                });
            })
            .expect("workspace window should be available");
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();

        workspace_window
            .update(cx, |_, window, cx| {
                git_panel.update(cx, |panel, cx| {
                    panel.select_entry_by_path(tracked1.clone(), window, cx);
                });
                git_panel.update(cx, |panel, cx| {
                    panel.focus_handle(cx).focus(window, cx);
                });
            })
            .expect("workspace window should be available");
        cx.run_until_parked();
        workspace_window
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(git::FileHistory), cx);
            })
            .expect("workspace window should be available");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            let graphs = workspace.items_of_type::<GitGraph>(cx).collect::<Vec<_>>();
            assert_eq!(graphs.len(), 1);
            assert_eq!(
                graphs[0].read(cx).log_source,
                LogSource::Path(tracked1_repo_path.clone())
            );
        });

        workspace_window
            .update(cx, |_, window, cx| {
                git_panel.update(cx, |panel, cx| {
                    panel.select_entry_by_path(tracked1.clone(), window, cx);
                });
                git_panel.update(cx, |panel, cx| {
                    panel.focus_handle(cx).focus(window, cx);
                });
            })
            .expect("workspace window should be available");
        cx.run_until_parked();
        workspace_window
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(git::FileHistory), cx);
            })
            .expect("workspace window should be available");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            let graphs = workspace.items_of_type::<GitGraph>(cx).collect::<Vec<_>>();
            assert_eq!(graphs.len(), 1);
            assert_eq!(
                graphs[0].read(cx).log_source,
                LogSource::Path(tracked1_repo_path.clone())
            );
        });

        let tracked1_buffer = project
            .update(cx, |project, cx| project.open_buffer(tracked1.clone(), cx))
            .await
            .expect("tracked1 buffer should open");
        let tracked2_buffer = project
            .update(cx, |project, cx| project.open_buffer(tracked2.clone(), cx))
            .await
            .expect("tracked2 buffer should open");
        workspace_window
            .update(cx, |multi, window, cx| {
                let workspace = multi.workspace();
                let multibuffer = cx.new(|cx| {
                    let mut multibuffer = editor::MultiBuffer::new(language::Capability::ReadWrite);
                    multibuffer.set_excerpts_for_buffer(
                        tracked1_buffer.clone(),
                        [Default::default()..tracked1_buffer.read(cx).max_point()],
                        0,
                        cx,
                    );
                    multibuffer.set_excerpts_for_buffer(
                        tracked2_buffer.clone(),
                        [Default::default()..tracked2_buffer.read(cx).max_point()],
                        0,
                        cx,
                    );
                    multibuffer
                });
                let editor = cx.new(|cx| {
                    Editor::for_multibuffer(multibuffer, Some(project.clone()), window, cx)
                });
                workspace.update(cx, |workspace, cx| {
                    workspace.add_item_to_active_pane(
                        Box::new(editor.clone()),
                        None,
                        true,
                        window,
                        cx,
                    );
                });
                editor.update(cx, |editor, cx| {
                    let snapshot = editor.buffer().read(cx).snapshot(cx);
                    let second_excerpt_point = snapshot
                        .range_for_buffer(tracked2_buffer.read(cx).remote_id())
                        .expect("tracked2 excerpt should exist")
                        .start;
                    let anchor = snapshot.anchor_before(second_excerpt_point);
                    editor.change_selections(
                        editor::SelectionEffects::no_scroll(),
                        window,
                        cx,
                        |selections| {
                            selections.select_anchor_ranges([anchor..anchor]);
                        },
                    );
                    window.focus(&editor.focus_handle(cx), cx);
                });
            })
            .expect("workspace window should be available");
        cx.run_until_parked();

        workspace_window
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(git::FileHistory), cx);
            })
            .expect("workspace window should be available");
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            let graphs = workspace.items_of_type::<GitGraph>(cx).collect::<Vec<_>>();
            assert_eq!(graphs.len(), 2);
            let latest = graphs
                .into_iter()
                .max_by_key(|graph| graph.entity_id())
                .expect("expected a git graph");
            assert_eq!(
                latest.read(cx).log_source,
                LogSource::Path(tracked2_repo_path)
            );
        });
    }

    #[gpui::test]
    async fn test_file_history_action_resolves_through_project_diff(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new(util::path!("/project")),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;
        fs.set_head_and_index_for_repo(
            Path::new(util::path!("/project/.git")),
            &[("file.txt", "tracked".to_owned())],
        );

        let project = Project::test(fs.clone(), [Path::new(util::path!("/project"))], cx).await;
        cx.run_until_parked();

        let tracked_repo_path = RepoPath::new(&"file.txt").unwrap();

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());

        // A project diff is a `ProjectDiff` item wrapping a `SplittableEditor`, not
        // an `Editor` itself, so resolving the file-history target must go through
        // `act_as` rather than a direct downcast of the active item.
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(crate::project_diff::Diff), cx);
        });
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item_as::<crate::ProjectDiff>(cx)
                .expect("project diff should be the active item");
        });

        cx.update(|window, cx| {
            window.dispatch_action(Box::new(git::FileHistory), cx);
        });
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, cx| {
            let graphs = workspace.items_of_type::<GitGraph>(cx).collect::<Vec<_>>();
            assert_eq!(
                graphs.len(),
                1,
                "dispatching FileHistory from a project diff should open a git graph"
            );
            assert_eq!(
                graphs[0].read(cx).log_source,
                LogSource::Path(tracked_repo_path)
            );
        });
    }

    #[gpui::test]
    fn test_serialized_state_roundtrip(_cx: &mut TestAppContext) {
        use persistence::SerializedGitGraphState;

        let path = RepoPath::new(&"src/main.rs").unwrap();
        let sha = Oid::from_bytes(&[0xab; 20]).unwrap();

        let state = SerializedGitGraphState {
            log_source_type: Some(persistence::LOG_SOURCE_PATH),
            log_source_value: Some("src/main.rs".to_string()),
            log_order: Some(persistence::LOG_ORDER_TOPO),
            selected_sha: Some(sha.to_string()),
            search_query: Some("fix bug".to_string()),
            search_case_sensitive: Some(true),
            hidden_columns: None,
        };

        assert_eq!(
            persistence::deserialize_log_source(&state),
            LogSource::Path(path)
        );
        assert!(matches!(
            persistence::deserialize_log_order(&state),
            LogOrder::TopoOrder
        ));
        assert_eq!(
            state.selected_sha.as_deref(),
            Some(sha.to_string()).as_deref()
        );
        assert_eq!(state.search_query.as_deref(), Some("fix bug"));
        assert_eq!(state.search_case_sensitive, Some(true));

        let all_state = SerializedGitGraphState {
            log_source_type: Some(persistence::LOG_SOURCE_ALL),
            log_source_value: None,
            log_order: Some(persistence::LOG_ORDER_DATE),
            selected_sha: None,
            search_query: None,
            search_case_sensitive: None,
            hidden_columns: None,
        };
        assert_eq!(
            persistence::deserialize_log_source(&all_state),
            LogSource::All
        );
        assert!(matches!(
            persistence::deserialize_log_order(&all_state),
            LogOrder::DateOrder
        ));

        let branch_state = SerializedGitGraphState {
            log_source_type: Some(persistence::LOG_SOURCE_BRANCH),
            log_source_value: Some("refs/heads/main".to_string()),
            ..Default::default()
        };
        assert_eq!(
            persistence::deserialize_log_source(&branch_state),
            LogSource::Branch("refs/heads/main".into())
        );

        let sha_state = SerializedGitGraphState {
            log_source_type: Some(persistence::LOG_SOURCE_SHA),
            log_source_value: Some(sha.to_string()),
            ..Default::default()
        };
        assert_eq!(
            persistence::deserialize_log_source(&sha_state),
            LogSource::Sha(sha)
        );

        let empty_state = SerializedGitGraphState::default();
        assert_eq!(
            persistence::deserialize_log_source(&empty_state),
            LogSource::All
        );
        assert!(matches!(
            persistence::deserialize_log_order(&empty_state),
            LogOrder::DateOrder
        ));
    }

    #[gpui::test]
    fn test_hidden_columns_bitmask_roundtrip(_cx: &mut TestAppContext) {
        let graph_bits = persistence::hidden_column_bits(&LogSource::All);
        let path_bits =
            persistence::hidden_column_bits(&LogSource::Path(RepoPath::new(&"file.txt").unwrap()));

        let mask = [true, false, true, false, true, false];
        let bits = persistence::serialize_hidden_columns(&mask, graph_bits);
        assert_eq!(
            persistence::deserialize_hidden_columns(bits, graph_bits),
            mask.to_vec()
        );

        let mask = [false, true, false, true];
        let bits = persistence::serialize_hidden_columns(&mask, path_bits);
        assert_eq!(
            persistence::deserialize_hidden_columns(bits, path_bits),
            mask.to_vec()
        );

        assert_eq!(
            persistence::serialize_hidden_columns(&[false; 6], graph_bits),
            0
        );
        assert_eq!(
            persistence::deserialize_hidden_columns(0, path_bits),
            vec![false; 4]
        );

        // Masks saved before the refs column existed stored
        // `[graph, description, date, author, commit]` in bits 0-4. They must keep hiding the
        // same columns, and the refs column defaults to visible.
        let legacy_bits_hiding_graph_and_date = 0b00101;
        assert_eq!(
            persistence::deserialize_hidden_columns(legacy_bits_hiding_graph_and_date, graph_bits),
            vec![false, true, false, true, false, false]
        );
    }

    #[gpui::test]
    async fn test_git_graph_state_persists_across_serialization_roundtrip(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let mut rng = StdRng::seed_from_u64(99);
        let commits = generate_random_commit_dag(&mut rng, 20, false);
        fs.set_graph_commits(Path::new("/project/.git"), commits.clone());

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak.clone(),
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| git_graph.clone().into_any_element(),
        );
        cx.run_until_parked();

        let commit_count = git_graph.read_with(&*cx, |graph, _| graph.graph_data.commits.len());
        assert!(commit_count > 0, "graph should have loaded commits, got 0");

        let target_sha = commits[5].sha;
        git_graph.update(cx, |graph, _| {
            graph.selected_entry_idx = Some(5);
        });

        let selected_sha = git_graph.read_with(&*cx, |graph, _| {
            graph
                .selected_entry_idx
                .and_then(|idx| graph.graph_data.commits.get(idx))
                .map(|c| c.data.sha.to_string())
        });
        assert_eq!(selected_sha, Some(target_sha.to_string()));

        let item_id = workspace::ItemId::from(999_u64);
        let workspace_db = cx.read(|cx| workspace::WorkspaceDb::global(cx));
        let workspace_id = workspace_db
            .next_id()
            .await
            .expect("should create workspace id");
        let db = cx.read(|cx| persistence::GitGraphsDb::global(cx));
        // Hide the "Refs" and "Date" columns.
        let hidden_columns = persistence::serialize_hidden_columns(
            &[true, false, false, true, false, false],
            persistence::hidden_column_bits(&LogSource::All),
        );
        db.save_git_graph(
            item_id,
            workspace_id,
            "/project".to_string(),
            Some(persistence::LOG_SOURCE_ALL),
            None,
            Some(persistence::LOG_ORDER_DATE),
            selected_sha.clone(),
            Some("some query".to_string()),
            Some(true),
            Some(hidden_columns),
        )
        .await
        .expect("save should succeed");

        let restored_graph = cx
            .update(|window, cx| {
                <GitGraph as workspace::SerializableItem>::deserialize(
                    project.clone(),
                    workspace_weak,
                    workspace_id,
                    item_id,
                    window,
                    cx,
                )
            })
            .await
            .expect("deserialization should succeed");
        cx.run_until_parked();

        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| restored_graph.clone().into_any_element(),
        );
        cx.run_until_parked();

        let restored_commit_count =
            restored_graph.read_with(&*cx, |graph, _| graph.graph_data.commits.len());
        assert_eq!(
            restored_commit_count, commit_count,
            "restored graph should have the same number of commits"
        );

        restored_graph.read_with(&*cx, |graph, _| {
            assert_eq!(
                graph.log_source,
                LogSource::All,
                "log_source should be restored"
            );

            let restored_selected_sha = graph
                .selected_entry_idx
                .and_then(|idx| graph.graph_data.commits.get(idx))
                .map(|c| c.data.sha.to_string());
            assert_eq!(
                restored_selected_sha, selected_sha,
                "selected commit should be restored via pending_select_sha"
            );

            assert_eq!(
                graph.search_state.case_sensitive, true,
                "search case sensitivity should be restored"
            );

            assert_eq!(
                graph.column_visibility.as_slice(),
                &[true, false, false, true, false, false],
                "hidden columns should be restored"
            );
        });

        restored_graph.read_with(&*cx, |graph, cx| {
            let editor_text = graph.search_state.editor.read(cx).text(cx);
            assert_eq!(
                editor_text, "some query",
                "search query text should be restored in editor"
            );
        });
    }

    #[gpui::test]
    async fn test_git_graph_search_matches_commit_hash_prefix(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let first_sha = Oid::from_bytes(&[1; 20]).unwrap();
        let target_sha = Oid::from_bytes(&[2; 20]).unwrap();
        let third_sha = Oid::from_bytes(&[3; 20]).unwrap();
        let commits = vec![
            Arc::new(InitialGraphCommitData {
                sha: first_sha,
                parents: smallvec![target_sha],
                ref_names: vec!["HEAD".into(), "refs/heads/main".into()],
            }),
            Arc::new(InitialGraphCommitData {
                sha: target_sha,
                parents: smallvec![third_sha],
                ref_names: vec![],
            }),
            Arc::new(InitialGraphCommitData {
                sha: third_sha,
                parents: smallvec![],
                ref_names: vec![],
            }),
        ];
        fs.set_graph_commits(Path::new("/project/.git"), commits);
        fs.set_commit_data(
            Path::new("/project/.git"),
            [
                (
                    CommitData {
                        sha: first_sha,
                        parents: smallvec![target_sha],
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 1,
                        subject: "Add feature".into(),
                        message: "Add feature".into(),
                    },
                    false,
                ),
                (
                    CommitData {
                        sha: target_sha,
                        parents: smallvec![third_sha],
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 2,
                        subject: "Fix branch loading".into(),
                        message: "Fix branch loading".into(),
                    },
                    false,
                ),
                (
                    CommitData {
                        sha: third_sha,
                        parents: smallvec![],
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 3,
                        subject: "Update docs".into(),
                        message: "Update docs".into(),
                    },
                    false,
                ),
            ],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update(cx, |graph, cx| {
            graph.search_for_test("0202020".into(), cx);
        });
        cx.run_until_parked();

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.search_matches_for_test(), vec![target_sha]);
            let selected_sha = graph
                .selected_entry_idx
                .and_then(|idx| graph.graph_data.commits.get(idx))
                .map(|commit| commit.data.sha);
            assert_eq!(selected_sha, Some(target_sha));
        });

        git_graph.update(cx, |graph, cx| {
            graph.search_for_test("docs".into(), cx);
        });
        cx.run_until_parked();

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.search_matches_for_test(), vec![third_sha]);
        });
    }

    #[gpui::test]
    async fn test_graph_data_reloaded_after_tag_created(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let head = Oid::from_bytes(&[1; 20]).unwrap();
        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: head,
                parents: smallvec![],
                ref_names: vec!["HEAD -> main".into()],
            })],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let ref_names_of_head = |cx: &mut gpui::VisualTestContext| {
            git_graph.read_with(&*cx, |graph, _| {
                graph
                    .graph_data
                    .commits
                    .iter()
                    .map(|commit| commit.data.ref_names.clone())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            ref_names_of_head(cx),
            vec![vec![SharedString::from("HEAD -> main")]]
        );

        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: head,
                parents: smallvec![],
                ref_names: vec!["HEAD -> main".into(), "tag: v1.0.0".into()],
            })],
        );
        repository
            .update(cx, |repository, _| {
                repository.create_tag("v1.0.0".to_string(), head.to_string())
            })
            .await
            .unwrap()
            .unwrap();
        cx.run_until_parked();

        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| git_graph.clone().into_any_element(),
        );
        cx.run_until_parked();

        assert_eq!(
            ref_names_of_head(cx),
            vec![vec![
                SharedString::from("HEAD -> main"),
                SharedString::from("tag: v1.0.0"),
            ]]
        );
    }

    /// A graph on `/project` whose one commit has `ref_names`, with the tag
    /// `v1` known to the fake repository so `git tag -d v1` can delete it.
    async fn background_git_graph<'a>(
        cx: &'a mut TestAppContext,
        ref_names: &[&str],
    ) -> (
        Arc<FakeFs>,
        Entity<Project>,
        Entity<GitGraph>,
        Oid,
        &'a mut gpui::VisualTestContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;
        let head = Oid::from_bytes(&[7; 20]).unwrap();
        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: head,
                parents: smallvec![],
                ref_names: ref_names
                    .iter()
                    .map(|name| SharedString::from(*name))
                    .collect(),
            })],
        );
        fs.with_git_state(Path::new("/project/.git"), true, |state| {
            state
                .refs
                .insert("refs/tags/v1".to_string(), head.to_string());
        })
        .unwrap();

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();
        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        (fs, project, git_graph, head, cx)
    }

    fn graph_ref_names(
        git_graph: &Entity<GitGraph>,
        cx: &gpui::VisualTestContext,
    ) -> Vec<Vec<SharedString>> {
        git_graph.read_with(cx, |graph, _| {
            graph
                .graph_data
                .commits
                .iter()
                .map(|commit| commit.data.ref_names.clone())
                .collect()
        })
    }

    fn graph_commands(fs: &FakeFs) -> Vec<Vec<String>> {
        fs.with_git_state(Path::new("/project/.git"), false, |state| {
            state
                .graph_commands
                .iter()
                .map(|(args, _)| args.clone())
                .collect()
        })
        .unwrap()
    }

    fn graph_data_loads(fs: &FakeFs) -> usize {
        fs.with_git_state(Path::new("/project/.git"), false, |state| {
            state.graph_data_loads
        })
        .unwrap()
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn test_git_action_keys() {
        assert_eq!(
            git_action_key(&strings(&["tag", "-d", "v1"])),
            "git tag -d v1"
        );
        assert_eq!(
            git_action_key(&strings(&["push", "origin", "--delete", "feature"])),
            "git push origin --delete feature"
        );
        // Everything that moves HEAD or rewrites history shares one key.
        for args in [
            &["merge", "feature"][..],
            &["-c", "rebase.autoSquash=true", "rebase", "main"],
            &["cherry-pick", "abc"],
            &["reset", "--hard", "abc"],
            &[GIT_SCRIPT_ALIAS],
        ] {
            assert_eq!(
                git_action_key(&strings(args)),
                HISTORY_GIT_ACTION,
                "{args:?}"
            );
        }
    }

    #[gpui::test]
    async fn test_git_command_runs_without_terminal_and_reloads_graph_once(
        cx: &mut TestAppContext,
    ) {
        let (fs, project, git_graph, head, cx) =
            background_git_graph(cx, &["HEAD -> main", "tag: v1"]).await;
        let task_inventory = project.read_with(&*cx, |project, cx| {
            project
                .task_store()
                .read(cx)
                .task_inventory()
                .cloned()
                .expect("project should have a task inventory")
        });
        assert_eq!(
            graph_ref_names(&git_graph, cx),
            vec![vec![
                SharedString::from("HEAD -> main"),
                SharedString::from("tag: v1")
            ]]
        );
        let loads_before = graph_data_loads(&fs);

        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: head,
                parents: smallvec![],
                ref_names: vec!["HEAD -> main".into()],
            })],
        );
        git_graph.update_in(cx, |graph, window, cx| {
            graph.run_git(strings(&["tag", "-d", "v1"]), window, cx);
            // The chip goes at once, before git is done.
            assert_eq!(
                graph.shown_ref_names(head, &["HEAD -> main".into(), "tag: v1".into()]),
                vec![SharedString::from("HEAD -> main")]
            );
            assert!(graph.running_git_actions.contains_key("git tag -d v1"));
            // A second click while it runs does nothing.
            graph.run_git(strings(&["tag", "-d", "v1"]), window, cx);
        });
        cx.run_until_parked();

        assert_eq!(graph_commands(&fs), vec![strings(&["tag", "-d", "v1"])]);
        assert!(
            task_inventory
                .read_with(&*cx, |inventory, _| inventory.last_scheduled_task(None))
                .is_none(),
            "no terminal task should be scheduled"
        );
        assert_eq!(
            graph_data_loads(&fs) - loads_before,
            1,
            "the graph should be loaded again exactly once"
        );
        assert_eq!(
            graph_ref_names(&git_graph, cx),
            vec![vec![SharedString::from("HEAD -> main")]]
        );
        git_graph.read_with(&*cx, |graph, _| {
            assert!(graph.running_git_actions.is_empty());
            assert!(graph.ref_overlays.is_empty());
        });
    }

    #[gpui::test]
    async fn test_failed_git_command_rolls_the_chips_back(cx: &mut TestAppContext) {
        let (fs, _project, git_graph, head, cx) =
            background_git_graph(cx, &["HEAD -> main", "tag: v1"]).await;
        fs.with_git_state(Path::new("/project/.git"), false, |state| {
            state.simulated_graph_command_error =
                Some("error: tag 'v1' is held by something".to_string());
        })
        .unwrap();
        let refs: Vec<SharedString> = vec!["HEAD -> main".into(), "tag: v1".into()];

        git_graph.update_in(cx, |graph, window, cx| {
            graph.run_git(strings(&["tag", "-d", "v1"]), window, cx);
            assert_eq!(
                graph.shown_ref_names(head, &refs),
                vec![SharedString::from("HEAD -> main")]
            );
        });
        cx.run_until_parked();

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.shown_ref_names(head, &refs), refs);
            assert!(graph.ref_overlays.is_empty());
            assert!(graph.running_git_actions.is_empty());
            assert_eq!(graph.operation_in_progress, None);
        });
        assert_eq!(
            graph_ref_names(&git_graph, cx),
            vec![refs.clone()],
            "the tag git kept should still be in the graph"
        );
    }

    #[gpui::test]
    async fn test_history_command_blocks_others_and_conflicts_show_the_banner(
        cx: &mut TestAppContext,
    ) {
        let (fs, _project, git_graph, _head, cx) =
            background_git_graph(cx, &["HEAD -> main", "feature"]).await;
        fs.with_git_state(Path::new("/project/.git"), false, |state| {
            state.simulated_graph_command_error = Some(
                "CONFLICT (content): Merge conflict in file.txt\nAutomatic merge failed"
                    .to_string(),
            );
        })
        .unwrap();

        git_graph.update_in(cx, |graph, window, cx| {
            assert_eq!(graph.history_action_blocker(), None);
            graph.run_git(strings(&["merge", "feature"]), window, cx);
            // While the merge runs, every entry that moves HEAD is disabled
            // with this reason, and running one anyway does nothing.
            assert_eq!(graph.history_action_blocker(), Some(HISTORY_ACTION_RUNNING));
            graph.run_git(strings(&["rebase", "feature"]), window, cx);
        });
        // Git stops the merge on the conflict and leaves MERGE_HEAD behind.
        fs.insert_file("/project/.git/MERGE_HEAD", b"feature\n".to_vec())
            .await;
        cx.run_until_parked();

        assert_eq!(graph_commands(&fs), vec![strings(&["merge", "feature"])]);
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(
                graph.operation_in_progress,
                Some(OperationInProgress::Merge)
            );
            assert_eq!(graph.history_action_blocker(), None);
            assert!(graph.running_git_actions.is_empty());
        });
    }

    #[gpui::test]
    async fn test_git_graph_row_at_position_rounding(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let mut rng = StdRng::seed_from_u64(42);
        let commits = generate_random_commit_dag(&mut rng, 10, false);
        fs.set_graph_commits(Path::new("/project/.git"), commits.clone());

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });

        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            assert!(
                graph.graph_data.commits.len() >= 10,
                "graph should load dummy commits"
            );

            let row_height = GitGraph::row_height(window, cx);
            let origin_y = px(100.0);
            graph.graph_canvas_bounds.set(Some(Bounds {
                origin: point(px(0.0), origin_y),
                size: gpui::size(px(100.0), row_height * 50.0),
            }));

            // Scroll down by half a row so the row under a position near the
            // top of the canvas is row 1 rather than row 0.
            let scroll_offset = row_height * 0.75;
            graph.table_interaction_state.update(cx, |state, _| {
                state.set_scroll_offset(point(px(0.0), -scroll_offset))
            });
            let pos_y = origin_y + row_height * 0.5;
            let absolute_calc_row = graph.row_at_position(pos_y, window, cx);

            assert_eq!(
                absolute_calc_row,
                Some(1),
                "Row calculation should yield absolute row exactly"
            );

            // With the graph hidden its canvas isn't painted, so its bounds go stale. Hit
            // testing on the refs column must use the refs column's own bounds instead.
            graph.toggle_column_visibility(GRAPH_COLUMN_INDEX, cx);
            graph.graph_canvas_bounds.set(None);
            graph.ref_labels_bounds.set(Some(Bounds {
                origin: point(px(0.0), origin_y),
                size: gpui::size(px(100.0), row_height * 50.0),
            }));
            assert_eq!(
                graph.row_at_position(pos_y, window, cx),
                Some(1),
                "Row calculation should use the refs column when the graph is hidden"
            );
        });
    }

    #[gpui::test]
    async fn test_focus_handle_focuses_search_editor(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            window.focus(&graph.focus_handle(cx), cx);
            assert!(
                graph
                    .search_state
                    .editor
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window),
                "focusing the git graph item should focus the search editor"
            );
        });
    }

    #[gpui::test]
    async fn test_selected_row_color_matches_across_columns(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", json!({ ".git": {} })).await;
        let mut rng = StdRng::seed_from_u64(42);
        let commits = generate_random_commit_dag(&mut rng, 10, false);
        fs.set_graph_commits(Path::new("/project/.git"), commits);
        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();
        let repository = project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .expect("should have a repository");

        let (git_graph, cx) = cx.add_window_view(|window, cx| {
            let repository_id = repository.read(cx).id;
            let git_store = project.read(cx).git_store().clone();
            let workspace = WeakEntity::new_invalid();
            GitGraph::new(repository_id, git_store, workspace, None, window, cx)
        });
        cx.run_until_parked();

        let (table_handle, graph_handle, search_handle) = git_graph.update(cx, |graph, cx| {
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            (
                graph.table_interaction_state.read(cx).focus_handle.clone(),
                graph.focus_handle.clone(),
                graph.focus_handle(cx),
            )
        });
        let colors = cx.update(|_, cx| cx.theme().colors().clone());
        let (focused, unfocused) = (colors.element_selected, colors.element_hover);

        for (handle, expected, other) in [
            (table_handle, focused, unfocused),
            (graph_handle, focused, unfocused),
            (search_handle, unfocused, focused),
        ] {
            cx.update(|window, cx| {
                window.focus(&handle, cx);
                window.draw(cx).clear(cx);
                let quads = window.painted_quads();
                let count = |color| {
                    quads
                        .iter()
                        .filter(|quad| quad.background.as_solid() == Some(color))
                        .count()
                };
                assert_eq!(count(expected), 3, "refs, graph, and table should match");
                assert_eq!(count(other), 0);
            });
        }
    }

    #[gpui::test]
    async fn test_row_height_matches_uniform_list_item_height(cx: &mut TestAppContext) {
        init_test(cx);

        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    *settings.theme = ThemeSettingsContent {
                        ui_font_size: Some(12.7.into()),
                        ..Default::default()
                    }
                });
            })
        });

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let mut rng = StdRng::seed_from_u64(99);
        let commits = generate_random_commit_dag(&mut rng, 20, false);
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });

        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| git_graph.clone().into_any_element(),
        );
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            let commit_count = graph.graph_data.commits.len();
            assert!(
                commit_count > 0,
                "need at least one commit to measure item height"
            );

            let table_state = graph.table_interaction_state.read(cx);
            let item_size = table_state.scroll_handle.0.borrow().last_item_size.expect(
                "uniform_list should have populated last_item_size after draw(); \
                     the table has not been laid out",
            );

            let measured_item_height = item_size.contents.height / commit_count as f32;
            let computed_row_height = GitGraph::row_height(window, cx);

            assert_eq!(
                computed_row_height, measured_item_height,
                "GitGraph::row_height ({}) must exactly match the height that \
                 uniform_list measured for each table row ({}). \
                 A mismatch means the canvas and table rows will drift when scrolling.",
                computed_row_height, measured_item_height,
            );
        });
    }

    #[gpui::test]
    async fn test_graph_canvas_resizes_with_detail_panel_in_same_frame(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let mut rng = StdRng::seed_from_u64(42);
        let commits = generate_random_commit_dag(&mut rng, 20, false);
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        let draw_and_measure = |cx: &mut gpui::VisualTestContext| {
            cx.draw(
                point(px(0.), px(0.)),
                gpui::size(px(1200.), px(800.)),
                |_, _| git_graph.clone().into_any_element(),
            );
            git_graph.read_with(&*cx, |graph, _| {
                graph
                    .graph_canvas_bounds
                    .get()
                    .expect("graph canvas should have been painted")
                    .size
                    .width
            })
        };

        // Two frames so the column state has settled before measuring.
        draw_and_measure(cx);
        let width_without_panel = draw_and_measure(cx);

        git_graph.update(cx, |graph, cx| {
            graph.select_entry(0, ScrollStrategy::Nearest, cx);
        });
        cx.run_until_parked();
        let width_with_panel = draw_and_measure(cx);
        assert!(
            width_with_panel < width_without_panel,
            "opening the detail panel should shrink the graph canvas in the same frame \
             (without panel: {width_without_panel:?}, with panel: {width_with_panel:?})"
        );
        assert_eq!(width_with_panel, draw_and_measure(cx));

        git_graph.update_in(cx, |graph, window, cx| {
            graph.cancel(&Cancel, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            draw_and_measure(cx),
            width_without_panel,
            "closing the detail panel should restore the graph canvas width in the same frame"
        );
    }

    #[gpui::test]
    async fn test_copy_selected_commit_tag_with_one_tag_copies_to_clipboard(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let commit_sha = Oid::from_bytes(&[1; 20]).unwrap();
        let commits = vec![Arc::new(InitialGraphCommitData {
            sha: commit_sha,
            parents: smallvec![],
            ref_names: vec![
                SharedString::from("HEAD -> main"),
                SharedString::from("origin/main"),
                SharedString::from("tag: v1.0.0"),
            ],
        })];
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());
        let workspace_weak = workspace.downgrade();

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            assert_eq!(graph.graph_data.commits.len(), 1);
            graph.selected_entry_idx = Some(0);
            graph.copy_selected_commit_tag(&CopyCommitTag, window, cx);
        });

        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("v1.0.0".to_string())
        );
    }

    #[gpui::test]
    async fn test_squash_and_reword_are_limited_to_history_ending_at_head(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let shas = (1..=4u8)
            .map(|byte| Oid::from_bytes(&[byte; 20]).unwrap())
            .collect::<Vec<_>>();
        let commits = shas
            .iter()
            .enumerate()
            .map(|(index, sha)| {
                Arc::new(InitialGraphCommitData {
                    sha: *sha,
                    parents: shas.get(index + 1).copied().into_iter().collect(),
                    ref_names: Vec::new(),
                })
            })
            .collect();
        fs.set_graph_commits(Path::new("/project/.git"), commits);
        fs.set_head_for_repo(Path::new("/project/.git"), &[], shas[0].to_string());

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update(cx, |graph, cx| {
            assert_eq!(graph.graph_data.commits.len(), 4);

            graph.select_entry(0, ScrollStrategy::Nearest, cx);
            assert!(
                graph.squash_base(cx).is_err(),
                "a single commit has nothing to squash into"
            );
            assert_eq!(graph.reword_blocker(0, cx), None);
            assert!(graph.reword_blocker(1, cx).is_some());

            graph.extend_selection(2, ScrollStrategy::Nearest, cx);
            assert_eq!(
                graph.squash_base(cx),
                Ok(shas[3]),
                "the branch is reset to the parent of the oldest selected commit"
            );

            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            graph.extend_selection(2, ScrollStrategy::Nearest, cx);
            assert!(
                graph.squash_base(cx).is_err(),
                "the newest selected commit has to be HEAD"
            );

            graph.select_entry(0, ScrollStrategy::Nearest, cx);
            graph.toggle_selection(2, ScrollStrategy::Nearest, cx);
            assert!(
                graph.squash_base(cx).is_err(),
                "a selection with a gap is not one line of history"
            );

            graph.select_entry(0, ScrollStrategy::Nearest, cx);
            graph.extend_selection(3, ScrollStrategy::Nearest, cx);
            assert!(
                graph.squash_base(cx).is_err(),
                "the root commit has no parent to reset to"
            );
        });
    }

    #[gpui::test]
    async fn test_uncommitted_changes_are_selected_when_the_graph_opens(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new(util::path!("/project")),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;
        let sha = Oid::from_bytes(&[1; 20]).unwrap();
        fs.set_graph_commits(
            Path::new(util::path!("/project/.git")),
            vec![Arc::new(InitialGraphCommitData {
                sha,
                parents: smallvec![],
                ref_names: Vec::new(),
            })],
        );
        fs.set_head_for_repo(
            Path::new(util::path!("/project/.git")),
            &[],
            sha.to_string(),
        );
        fs.set_status_for_repo(
            Path::new(util::path!("/project/.git")),
            &[("file.txt", StatusCode::Modified.worktree())],
        );

        let project = Project::test(fs.clone(), [Path::new(util::path!("/project"))], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update(cx, |graph, cx| {
            assert_eq!(graph.uncommitted_entries(cx).len(), 1);
            assert_eq!(graph.graph_data.uncommitted_row_count, 1);
            assert_eq!(
                graph.graph_data.commits.len(),
                2,
                "the uncommitted row sits above the one commit"
            );
            assert_eq!(
                graph
                    .graph_data
                    .commits
                    .first()
                    .map(|row| row.data.parents.to_vec()),
                Some(vec![sha]),
                "the uncommitted row is drawn as a child of HEAD"
            );
            assert!(
                graph.uncommitted_selected,
                "a dirty tree is shown when the graph opens"
            );
            assert!(graph.selected_rows().contains(0));

            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            assert!(!graph.uncommitted_selected);
            assert_eq!(graph.selected_entry_idx, Some(1));

            graph.select_entry(0, ScrollStrategy::Nearest, cx);
            assert!(
                graph.uncommitted_selected,
                "moving onto the row selects the uncommitted changes, not a commit"
            );
            assert_eq!(graph.selected_entry_idx, None);

            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            assert!(!graph.uncommitted_selected);

            graph.clear_selection();
            graph.select_uncommitted_by_default(cx);
            assert!(
                !graph.uncommitted_selected,
                "once the user has picked something, the row is not selected for them again"
            );

            graph.select_uncommitted(cx);
            assert!(graph.uncommitted_selected);
            assert_eq!(graph.selected_entry_idx, None);
        });
    }

    #[gpui::test]
    async fn test_squash_and_reword_refuse_staged_changes(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let newer = Oid::from_bytes(&[1; 20]).unwrap();
        let older = Oid::from_bytes(&[2; 20]).unwrap();
        let base = Oid::from_bytes(&[3; 20]).unwrap();
        let commits = [(newer, older), (older, base)]
            .into_iter()
            .map(|(sha, parent)| {
                Arc::new(InitialGraphCommitData {
                    sha,
                    parents: smallvec![parent],
                    ref_names: Vec::new(),
                })
            })
            .chain([Arc::new(InitialGraphCommitData {
                sha: base,
                parents: smallvec![],
                ref_names: Vec::new(),
            })])
            .collect();
        fs.set_graph_commits(Path::new("/project/.git"), commits);
        fs.set_head_for_repo(Path::new("/project/.git"), &[], newer.to_string());
        fs.set_status_for_repo(
            Path::new("/project/.git"),
            &[("file.txt", StatusCode::Modified.index())],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update(cx, |graph, cx| {
            // The staged change also puts the uncommitted row at the top.
            assert_eq!(graph.graph_data.commits.len(), 4);
            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            graph.extend_selection(2, ScrollStrategy::Nearest, cx);
            assert!(
                graph.squash_base(cx).is_err(),
                "staged changes would end up in the squashed commit"
            );
            assert!(graph.reword_blocker(1, cx).is_some());
        });
    }

    #[gpui::test]
    async fn test_shift_and_ctrl_selection(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let shas = (1..=5u8)
            .map(|byte| Oid::from_bytes(&[byte; 20]).unwrap())
            .collect::<Vec<_>>();
        let commits = shas
            .iter()
            .enumerate()
            .map(|(index, sha)| {
                Arc::new(InitialGraphCommitData {
                    sha: *sha,
                    parents: shas.get(index + 1).copied().into_iter().collect(),
                    ref_names: Vec::new(),
                })
            })
            .collect();
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            assert_eq!(graph.graph_data.commits.len(), 5);

            graph.select_entry(3, ScrollStrategy::Nearest, cx);
            graph.extend_selection(1, ScrollStrategy::Nearest, cx);
            assert_eq!(graph.selected_indices(), vec![1, 2, 3]);
            assert_eq!(graph.selected_commit_count(), 3);
            assert_eq!(graph.selected_entry_idx, Some(1));

            graph.extend_selection_down(&ExtendSelectionDown, window, cx);
            graph.extend_selection_down(&ExtendSelectionDown, window, cx);
            graph.extend_selection_down(&ExtendSelectionDown, window, cx);
            assert_eq!(
                graph.selected_indices(),
                vec![3, 4],
                "the anchor stays put while the cursor moves past it"
            );

            graph.copy_selected_commit_shas(cx);

            graph.select_entry(4, ScrollStrategy::Nearest, cx);
            assert_eq!(
                graph.selected_commit_count(),
                1,
                "a plain selection drops the range even on the cursor's own row"
            );

            graph.toggle_selection(0, ScrollStrategy::Nearest, cx);
            graph.toggle_selection(2, ScrollStrategy::Nearest, cx);
            assert_eq!(graph.selected_indices(), vec![0, 2, 4]);
            assert_eq!(graph.selected_entry_idx, Some(2));
            assert_eq!(graph.selected_comparison(), None);

            graph.toggle_selection(2, ScrollStrategy::Nearest, cx);
            assert_eq!(
                graph.selected_indices(),
                vec![0, 4],
                "deselecting the cursor's row moves the cursor to a row still selected"
            );
            assert_eq!(graph.selected_entry_idx, Some(4));
            assert_eq!(
                graph.selected_comparison(),
                Some((shas[4], shas[0])),
                "a comparison runs from the older commit to the newer one"
            );

            graph.toggle_selection(0, ScrollStrategy::Nearest, cx);
            assert_eq!(graph.selected_indices(), vec![4]);
            assert_eq!(graph.selected_commit_count(), 1);
        });

        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(format!("{}\n{}", shas[3], shas[4]))
        );
    }

    #[gpui::test]
    async fn test_compare_selected_commits_opens_one_tab_per_comparison(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;

        let shas = (1..=3u8)
            .map(|byte| Oid::from_bytes(&[byte; 20]).expect("valid commit SHA"))
            .collect::<Vec<_>>();
        let commits = shas
            .iter()
            .enumerate()
            .map(|(index, sha)| {
                Arc::new(InitialGraphCommitData {
                    sha: *sha,
                    parents: shas.get(index + 1).copied().into_iter().collect(),
                    ref_names: Vec::new(),
                })
            })
            .collect();
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs, [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace.downgrade(),
                None,
                window,
                cx,
            )
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        });
        cx.run_until_parked();

        let commit_view_titles = |cx: &mut gpui::VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                workspace
                    .active_pane()
                    .read(cx)
                    .items()
                    .filter_map(|item| item.downcast::<CommitView>())
                    .map(|view| view.read(cx).tab_content_text(0, cx))
                    .collect::<Vec<_>>()
            })
        };
        let comparison_title: SharedString =
            format!("{}..{}", shas[2].display_short(), shas[0].display_short()).into();

        for _ in 0..2 {
            git_graph.update_in(cx, |graph, window, cx| {
                graph.select_entry(0, ScrollStrategy::Nearest, cx);
                graph.toggle_selection(2, ScrollStrategy::Nearest, cx);
                graph.compare_selected_commits(window, cx);
            });
            cx.run_until_parked();
            assert_eq!(
                commit_view_titles(cx),
                vec![comparison_title.clone()],
                "comparing the same two commits again reuses the comparison's tab"
            );
        }

        workspace.update_in(cx, |workspace, window, cx| {
            CommitView::open(
                shas[0].to_string(),
                repository.downgrade(),
                workspace.weak_handle(),
                CommitViewOptions::default(),
                window,
                cx,
            );
        });
        cx.run_until_parked();
        let titles = commit_view_titles(cx);
        assert_eq!(
            titles.len(),
            2,
            "opening the newer commit on its own does not replace the comparison: {titles:?}"
        );
        assert!(titles.contains(&comparison_title));
    }

    #[gpui::test]
    async fn test_copy_selected_commit_tag_with_multiple_tags_opens_picker_and_copies_selected_tag(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let commit_sha = Oid::from_bytes(&[1; 20]).unwrap();
        let commits = vec![Arc::new(InitialGraphCommitData {
            sha: commit_sha,
            parents: smallvec![],
            ref_names: vec![
                SharedString::from("HEAD -> main"),
                SharedString::from("origin/main"),
                SharedString::from("tag: v1.0.0"),
                SharedString::from("tag: v1.1.0"),
            ],
        })];
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());
        let workspace_weak = workspace.downgrade();

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            assert_eq!(graph.graph_data.commits.len(), 1);
            graph.selected_entry_idx = Some(0);
            graph.copy_selected_commit_tag(&CopyCommitTag, window, cx);
        });

        // Ensure that nothing has been copied at this point
        assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()), None);

        let picker = workspace.update(cx, |workspace, cx| {
            workspace
                .active_modal::<CommitTagPicker>(cx)
                .expect("commit tag picker is not open")
                .read(cx)
                .picker
                .clone()
        });

        picker.read_with(cx, |picker, _| {
            assert_eq!(picker.delegate.selected_index, 0);
            assert_eq!(
                picker.delegate.tag_names,
                [SharedString::from("v1.0.0"), SharedString::from("v1.1.0")]
            );
        });

        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();

        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("v1.0.0".to_string())
        );
    }

    #[gpui::test]
    async fn test_open_at_commit_reuses_loaded_graph(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;

        let first_sha = Oid::from_bytes(&[1; 20]).expect("valid commit SHA");
        let second_sha = Oid::from_bytes(&[2; 20]).expect("valid commit SHA");
        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![
                Arc::new(InitialGraphCommitData {
                    sha: second_sha,
                    parents: smallvec![first_sha],
                    ref_names: vec!["HEAD -> main".into()],
                }),
                Arc::new(InitialGraphCommitData {
                    sha: first_sha,
                    parents: smallvec![],
                    ref_names: Vec::new(),
                }),
            ],
        );
        fs.set_commit_data(
            Path::new("/project/.git"),
            [first_sha, second_sha].map(|sha| {
                (
                    CommitData {
                        sha,
                        parents: smallvec![],
                        author_name: "Author".into(),
                        author_email: "author@example.com".into(),
                        commit_timestamp: 1_700_000_000,
                        subject: "Commit subject".into(),
                        message: "Commit message".into(),
                    },
                    false,
                )
            }),
        );

        let project = Project::test(fs, [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace.downgrade(),
                None,
                window,
                cx,
            )
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        });
        cx.run_until_parked();

        git_graph.update(cx, |graph, cx| {
            graph.select_commit_by_sha(first_sha, cx);
        });
        cx.run_until_parked();
        git_graph.update(cx, |graph, cx| {
            graph.select_commit_by_sha(second_sha, cx);
        });
        cx.run_until_parked();

        workspace.update_in(cx, |workspace, window, cx| {
            open_or_reuse_graph(
                workspace,
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                LogSource::All,
                Some(first_sha.to_string()),
                window,
                cx,
            );
        });
        cx.run_until_parked();

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(1));
        });
    }

    #[gpui::test]
    async fn test_open_reuses_graph_narrowed_to_a_branch(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;
        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: Oid::from_bytes(&[1; 20]).expect("valid commit SHA"),
                parents: smallvec![],
                ref_names: vec!["HEAD -> main".into()],
            })],
        );

        let project = Project::test(fs, [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });
        let repo_id = repository.read_with(&*cx, |repository, _| repository.id);
        let git_store = project.read_with(cx, |project, _| project.git_store().clone());
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());

        let open = |log_source: LogSource, cx: &mut gpui::VisualTestContext| {
            let git_store = git_store.clone();
            workspace.update_in(cx, |workspace, window, cx| {
                open_or_reuse_graph(workspace, repo_id, git_store, log_source, None, window, cx);
            });
            cx.run_until_parked();
        };
        let graphs = |cx: &mut gpui::VisualTestContext| {
            workspace.read_with(&*cx, |workspace, cx| {
                workspace.items_of_type::<GitGraph>(cx).collect::<Vec<_>>()
            })
        };

        open(LogSource::All, cx);
        let git_graph = graphs(cx)
            .into_iter()
            .next()
            .expect("a git graph should open");
        git_graph.update(cx, |graph, cx| {
            graph.set_log_source(LogSource::Branch("main".into()), cx);
        });
        cx.run_until_parked();

        open(LogSource::All, cx);
        let open_graphs = graphs(cx);
        assert_eq!(open_graphs.len(), 1);
        assert_eq!(
            open_graphs[0].read_with(&*cx, |graph, _| graph.log_source.clone()),
            LogSource::Branch("main".into()),
            "reopening the graph should keep its branch filter"
        );

        open(
            LogSource::Path(RepoPath::new(&"file.txt").expect("valid repo path")),
            cx,
        );
        assert_eq!(
            graphs(cx).len(),
            2,
            "file history stays in a tab of its own"
        );
    }

    #[gpui::test]
    async fn test_go_back_from_commit_view_returns_to_git_graph(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;

        let first_sha = Oid::from_bytes(&[1; 20]).expect("valid commit SHA");
        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: first_sha,
                parents: smallvec![],
                ref_names: vec!["HEAD -> main".into()],
            })],
        );
        fs.set_commit_data(
            Path::new("/project/.git"),
            [(
                CommitData {
                    sha: first_sha,
                    parents: smallvec![],
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 1_700_000_000,
                    subject: "Commit subject".into(),
                    message: "Commit message".into(),
                },
                false,
            )],
        );

        let project = Project::test(fs, [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());

        // Open a file first, so there's something in nav history before the Git Graph tab.
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer(Path::new("/project/file.txt"), cx)
            })
            .await
            .expect("file should open");
        let buffer_editor = cx.new_window_entity(|window, cx| {
            Editor::for_buffer(buffer, Some(project.clone()), window, cx)
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(
                Box::new(buffer_editor.clone()),
                None,
                true,
                window,
                cx,
            );
        });
        cx.run_until_parked();

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace.downgrade(),
                None,
                window,
                cx,
            )
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        });
        cx.run_until_parked();

        git_graph.update(cx, |graph, cx| {
            graph.select_commit_by_sha(first_sha, cx);
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            graph.open_selected_commit_view(window, cx);
        });
        cx.run_until_parked();

        let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

        pane.read_with(cx, |pane, _cx| {
            assert!(
                pane.active_item()
                    .and_then(|item| item.downcast::<CommitView>())
                    .is_some(),
                "expected the commit diff view to be active after opening a commit"
            );
        });

        pane.update_in(cx, |pane, window, cx| {
            pane.navigate_backward(&Default::default(), window, cx);
        });
        cx.run_until_parked();

        pane.read_with(cx, |pane, _cx| {
            let active_git_graph = pane
                .active_item()
                .and_then(|item| item.downcast::<GitGraph>());
            assert_eq!(
                active_git_graph,
                Some(git_graph.clone()),
                "Go Back from the commit diff view should return to the Git Graph view"
            );
        });
    }

    #[gpui::test]
    async fn test_git_graph_navigation(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            serde_json::json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let mut rng = StdRng::seed_from_u64(42);
        let commits = generate_random_commit_dag(&mut rng, 10, false);
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });

        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());
        let workspace_weak = workspace.downgrade();

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            graph.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();

        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| multi_workspace.clone().into_any_element(),
        );
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            graph.focus_handle(cx).focus(window, cx);
        });
        cx.run_until_parked();

        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.graph_data.commits.len(), 10);
        });
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, None);
        });

        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_first(&menu::SelectFirst, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(0));
        });

        let scroll_step = git_graph.update_in(cx, |graph, window, cx| {
            (graph.visible_row_count(window, cx) / 2).max(1)
        });

        cx.dispatch_action(ScrollDown);
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(scroll_step));
        });

        cx.dispatch_action(ScrollUp);
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(0));
        });

        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_next(&menu::SelectNext, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(1));
        });

        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_prev(&menu::SelectPrevious, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(0));
        });

        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_last(&menu::SelectLast, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(9));
        });

        cx.dispatch_action(ScrollDown);
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(9));
        });

        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_next(&menu::SelectNext, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(9));
        });

        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_prev(&menu::SelectPrevious, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(8));
        });

        git_graph.update(cx, |graph, cx| {
            graph.selected_entry_idx = None;
            cx.notify();
        });
        cx.run_until_parked();
        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_prev(&menu::SelectPrevious, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(0));
        });

        git_graph.update(cx, |graph, cx| {
            graph.selected_entry_idx = None;
            cx.notify();
        });
        cx.run_until_parked();
        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_next(&menu::SelectNext, window, cx);
        });
        cx.run_until_parked();
        git_graph.read_with(&*cx, |graph, _| {
            assert_eq!(graph.selected_entry_idx, Some(0));
        });
    }

    #[gpui::test]
    async fn test_global_git_command_task_runs_from_context_menu(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let commit_sha = Oid::try_from("abcdef1234567890abcdef1234567890abcdef12")
            .expect("commit SHA should be valid");
        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: commit_sha,
                parents: SmallVec::new(),
                ref_names: Vec::new(),
            })],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("project should have an active repository")
        });
        let task_inventory = project.read_with(cx, |project, cx| {
            project
                .task_store()
                .read(cx)
                .task_inventory()
                .cloned()
                .expect("project should have a task inventory")
        });

        task_inventory.update(cx, |inventory, _| {
            inventory
                .update_file_based_tasks(
                    TaskSettingsLocation::Global(Path::new("/tasks.json")),
                    Some(
                        &serde_json::to_string(&json!([
                            // Tagged global task that should be scheduled from the Git graph context menu.
                            {
                                "label": "Git Show $ZED_GIT_SHA_SHORT",
                                "command": "git",
                                "args": ["show", "$ZED_GIT_SHA"],
                                "cwd": "$ZED_GIT_REPOSITORY_PATH",
                                "env": {
                                    "REPOSITORY": "$ZED_GIT_REPOSITORY_NAME",
                                },
                                "tags": [GIT_COMMAND_TASK_TAG],
                            },
                            // Untagged task that should not appear in the Git graph context menu.
                            {
                                "label": "Git Status",
                                "command": "git",
                                "args": ["status"],
                            },
                            // Tagged task that still should not appear because Git graph task contexts
                            // do not provide editor-specific variables.
                            {
                                "label": "Print File $ZED_FILE",
                                "command": "echo",
                                "args": ["$ZED_FILE"],
                                "tags": [GIT_COMMAND_TASK_TAG],
                            },
                        ]))
                        .expect("tasks JSON should serialize"),
                    ),
                )
                .expect("tasks should parse");
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi_workspace, _| {
            multi_workspace.workspace().clone()
        });
        let workspace_weak = workspace.downgrade();

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |git_graph, window, cx| {
            assert_eq!(git_graph.graph_data.commits.len(), 1);
            git_graph.deploy_entry_context_menu(point(px(20.), px(20.)), 0, None, window, cx);
        });
        cx.run_until_parked();

        let context_menu = git_graph.read_with(&*cx, |git_graph, _| {
            git_graph
                .context_menu
                .as_ref()
                .expect("context menu should be open")
                .menu
                .clone()
        });
        context_menu.update_in(cx, |context_menu, window, cx| {
            context_menu
                .select_last(window, cx)
                .expect("custom Git task should be selectable");
            context_menu.confirm(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();

        let (task_source_kind, resolved_task) = task_inventory.read_with(&*cx, |inventory, _| {
            inventory
                .last_scheduled_task(None)
                .expect("custom Git task should be scheduled")
        });

        assert!(
            matches!(task_source_kind, TaskSourceKind::AbsPath { .. }),
            "scheduled task should come from global tasks"
        );
        assert_eq!(resolved_task.resolved_label, "Git Show abcdef1");
        assert_eq!(resolved_task.resolved.command, Some("git".to_string()));
        assert_eq!(
            resolved_task.resolved.args,
            vec![
                "show".to_string(),
                "abcdef1234567890abcdef1234567890abcdef12".to_string(),
            ]
        );
        assert_eq!(
            resolved_task.resolved.cwd,
            Some(Path::new("/project").to_path_buf())
        );
        assert_eq!(
            resolved_task.resolved.env.get("REPOSITORY"),
            Some(&"project".to_string())
        );
    }

    #[gpui::test]
    async fn test_global_git_command_task_runs_from_ref_context_menu(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;

        let commit_sha = Oid::try_from("abcdef1234567890abcdef1234567890abcdef12")
            .expect("commit SHA should be valid");
        fs.set_graph_commits(
            Path::new("/project/.git"),
            vec![Arc::new(InitialGraphCommitData {
                sha: commit_sha,
                parents: SmallVec::new(),
                ref_names: vec!["HEAD -> feature-x".into()],
            })],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("project should have an active repository")
        });
        let task_inventory = project.read_with(cx, |project, cx| {
            project
                .task_store()
                .read(cx)
                .task_inventory()
                .cloned()
                .expect("project should have a task inventory")
        });

        task_inventory.update(cx, |inventory, _| {
            inventory
                .update_file_based_tasks(
                    TaskSettingsLocation::Global(Path::new("/tasks.json")),
                    Some(
                        &serde_json::to_string(&json!([
                            {
                                "label": "Check out $ZED_GIT_REF",
                                "command": "git",
                                "args": ["checkout", "$ZED_GIT_REF"],
                                "cwd": "$ZED_GIT_REPOSITORY_PATH",
                                "tags": [GIT_COMMAND_TASK_TAG],
                            },
                        ]))
                        .expect("tasks JSON should serialize"),
                    ),
                )
                .expect("tasks should parse");
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace = multi_workspace.read_with(&*cx, |multi_workspace, _| {
            multi_workspace.workspace().clone()
        });
        let workspace_weak = workspace.downgrade();

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |git_graph, window, cx| {
            assert_eq!(git_graph.graph_data.commits.len(), 1);
            git_graph.deploy_entry_context_menu(
                point(px(20.), px(20.)),
                0,
                Some("feature-x".into()),
                window,
                cx,
            );
        });
        cx.run_until_parked();

        let context_menu = git_graph.read_with(&*cx, |git_graph, _| {
            git_graph
                .context_menu
                .as_ref()
                .expect("context menu should be open")
                .menu
                .clone()
        });
        context_menu.update_in(cx, |context_menu, window, cx| {
            context_menu
                .select_last(window, cx)
                .expect("custom Git task should be selectable");
            context_menu.confirm(&menu::Confirm, window, cx);
        });
        cx.run_until_parked();

        let (_task_source_kind, resolved_task) = task_inventory.read_with(&*cx, |inventory, _| {
            inventory
                .last_scheduled_task(None)
                .expect("custom Git task should be scheduled")
        });

        assert_eq!(resolved_task.resolved_label, "Check out feature-x");
        assert_eq!(
            resolved_task.resolved.args,
            vec!["checkout".to_string(), "feature-x".to_string()]
        );
    }

    #[test]
    fn test_ref_name_from_decoration() {
        assert_eq!(
            GitGraph::ref_name_from_decoration("HEAD -> main"),
            Some("main".into())
        );
        assert_eq!(
            GitGraph::ref_name_from_decoration("main"),
            Some("main".into())
        );
        assert_eq!(
            GitGraph::ref_name_from_decoration("origin/main"),
            Some("origin/main".into())
        );
        assert_eq!(
            GitGraph::ref_name_from_decoration("tag: v1.0"),
            Some("v1.0".into())
        );
        assert_eq!(GitGraph::ref_name_from_decoration("HEAD"), None);
    }

    #[gpui::test]
    async fn test_commit_message_rendered_as_markdown(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;

        let commit_sha = Oid::from_bytes(&[1; 20]).unwrap();
        let commits = vec![Arc::new(InitialGraphCommitData {
            sha: commit_sha,
            parents: smallvec![],
            ref_names: vec!["HEAD -> main".into()],
        })];
        fs.set_graph_commits(Path::new("/project/.git"), commits);
        fs.set_commit_data(
            Path::new("/project/.git"),
            [(
                CommitData {
                    sha: commit_sha,
                    parents: smallvec![],
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 1_700_000_000,
                    subject: "Fix crash".into(),
                    message: "Fix crash\n\nThis fixes a crash that occurred when...".into(),
                },
                false,
            )],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        // Select the commit to trigger loading the commit message
        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_first(&menu::SelectFirst, window, cx);
        });
        cx.run_until_parked();

        // Verify the commit message was loaded as markdown
        git_graph.read_with(&*cx, |graph, app| {
            let message = graph
                .selected_commit_message
                .as_ref()
                .expect("selected_commit_message should be Some");
            assert_eq!(message.sha, commit_sha);
            let source = message.message.read_with(app, |m, _| m.source().to_owned());
            assert!(source.contains("Fix crash"));
            assert!(source.contains("This fixes a crash"));
        });
    }

    #[gpui::test]
    async fn test_long_commit_message_is_constrained_to_scroll_viewport(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;

        let commit_sha = Oid::from_bytes(&[1; 20]).expect("commit SHA should be valid");
        let commits = vec![Arc::new(InitialGraphCommitData {
            sha: commit_sha,
            parents: smallvec![],
            ref_names: vec!["HEAD -> main".into()],
        })];
        fs.set_graph_commits(Path::new("/project/.git"), commits);

        let message = (0..40)
            .map(|line_number| {
                format!(
                    "Line {line_number}: This commit message is long enough to require scrolling."
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        fs.set_commit_data(
            Path::new("/project/.git"),
            [(
                CommitData {
                    sha: commit_sha,
                    parents: smallvec![],
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 1_700_000_000,
                    subject: "Long commit message".into(),
                    message: message.into(),
                },
                false,
            )],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_first(&menu::SelectFirst, window, cx);
        });
        cx.run_until_parked();

        git_graph.update(cx, |graph, cx| {
            let sha = graph
                .selected_commit_sha_for_test()
                .expect("a commit should be selected");
            graph.selected_commit_changes = Some(SelectedCommitChanges::new(
                sha,
                SelectedCommitChanges::compute(CommitDiff {
                    files: vec![CommitFile {
                        path: RepoPath::new("file.txt").expect("repository path should be valid"),
                        old_text: Some("content".into()),
                        new_text: Some("updated content".into()),
                        is_binary: false,
                    }],
                    is_shallow_boundary: false,
                }),
            ));
            cx.notify();
        });

        cx.draw(
            point(px(0.), px(0.)),
            gpui::size(px(1200.), px(800.)),
            |_, _| git_graph.clone().into_any_element(),
        );
        cx.run_until_parked();

        let (message_scroll_handle, changed_files_scroll_handle) =
            git_graph.read_with(&*cx, |graph, _| {
                (
                    graph
                        .selected_commit_message
                        .as_ref()
                        .expect("selected commit message should be loaded")
                        .scroll_handle
                        .clone(),
                    graph.changed_files_scroll_handle.clone(),
                )
            });
        let maximum_message_height = git_graph.update_in(cx, |_, window, cx| {
            editor::hover_markdown_style(window, cx)
                .base_text_style
                .line_height_in_pixels(window.rem_size())
                * 12.
        });
        let message_bounds = message_scroll_handle.bounds();
        let changed_files_bounds = changed_files_scroll_handle.0.borrow().base_handle.bounds();

        assert!(
            message_bounds.size.height <= maximum_message_height,
            "commit message viewport height ({}) should not exceed its maximum ({})",
            message_bounds.size.height,
            maximum_message_height,
        );
        assert!(
            message_scroll_handle.max_offset().y > px(0.),
            "long commit message should be scrollable"
        );
        assert!(
            message_bounds.bottom() <= changed_files_bounds.top(),
            "commit message viewport {message_bounds:?} should not overlap changed files {changed_files_bounds:?}"
        );
    }

    #[gpui::test]
    async fn test_commit_message_not_reloaded_for_same_sha(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new("/project"),
            json!({ ".git": {}, "file.txt": "content" }),
        )
        .await;

        let commit_sha = Oid::from_bytes(&[1; 20]).unwrap();
        let commits = vec![Arc::new(InitialGraphCommitData {
            sha: commit_sha,
            parents: smallvec![],
            ref_names: vec!["HEAD -> main".into()],
        })];
        fs.set_graph_commits(Path::new("/project/.git"), commits);
        fs.set_commit_data(
            Path::new("/project/.git"),
            [(
                CommitData {
                    sha: commit_sha,
                    parents: smallvec![],
                    author_name: "Author".into(),
                    author_email: "author@example.com".into(),
                    commit_timestamp: 1_700_000_000,
                    subject: "Fix crash".into(),
                    message: "Fix crash\n\nBody text.".into(),
                },
                false,
            )],
        );

        let project = Project::test(fs.clone(), [Path::new("/project")], cx).await;
        cx.run_until_parked();

        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });

        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());

        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();

        // Select the commit to load the message
        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_first(&menu::SelectFirst, window, cx);
        });
        cx.run_until_parked();

        // Verify message is loaded
        let message_entity_id = git_graph.read_with(&*cx, |graph, _| {
            graph
                .selected_commit_message
                .as_ref()
                .map(|m| m.message.entity_id())
        });
        assert!(message_entity_id.is_some());

        // Select the same commit again to trigger the early-return logic
        git_graph.update_in(cx, |graph, window, cx| {
            graph.select_first(&menu::SelectFirst, window, cx);
        });
        cx.run_until_parked();

        // Verify the message entity is the same (not replaced)
        git_graph.read_with(&*cx, |graph, _| {
            let new_entity_id = graph
                .selected_commit_message
                .as_ref()
                .map(|m| m.message.entity_id());
            assert_eq!(message_entity_id, new_entity_id);
        });
    }

    /// A repository at `/project` with one commit, checked out on `main` and in
    /// linked worktrees on `feature` (with an untracked file) and `gone` (whose
    /// folder was deleted), and a graph open on it.
    async fn graph_with_linked_worktrees(
        cx: &mut TestAppContext,
    ) -> (
        Entity<GitGraph>,
        Entity<Project>,
        Oid,
        &mut gpui::VisualTestContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            Path::new(util::path!("/project")),
            json!({
                ".git": {},
                "file.txt": "content",
            }),
        )
        .await;
        let dot_git = Path::new(util::path!("/project/.git"));
        let sha = Oid::from_bytes(&[1; 20]).unwrap();
        fs.set_graph_commits(
            dot_git,
            vec![Arc::new(InitialGraphCommitData {
                sha,
                parents: smallvec![],
                ref_names: vec!["HEAD -> main".into(), "feature".into(), "gone".into()],
            })],
        );
        fs.set_head_for_repo(dot_git, &[], sha.to_string());
        fs.set_branch_name(dot_git, Some("main"));
        for (path, branch) in [
            (util::path!("/worktrees/feature"), "feature"),
            (util::path!("/worktrees/gone"), "gone"),
        ] {
            fs.add_linked_worktree_for_repo(
                dot_git,
                false,
                GitWorktree {
                    path: PathBuf::from(path),
                    ref_name: Some(format!("refs/heads/{branch}").into()),
                    sha: sha.to_string().into(),
                    is_main: false,
                    is_bare: false,
                    locked: None,
                },
            )
            .await;
        }
        fs.insert_file(util::path!("/worktrees/feature/new.txt"), b"new".to_vec())
            .await;
        fs.remove_dir(
            Path::new(util::path!("/worktrees/gone")),
            fs::RemoveOptions {
                recursive: true,
                ignore_if_not_exists: false,
            },
        )
        .await
        .unwrap();

        let project = Project::test(fs.clone(), [Path::new(util::path!("/project"))], cx).await;
        cx.run_until_parked();
        let repository = project.read_with(cx, |project, cx| {
            project
                .active_repository(cx)
                .expect("should have a repository")
        });
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace_weak =
            multi_workspace.read_with(&*cx, |multi, _| multi.workspace().downgrade());
        let git_graph = cx.new_window_entity(|window, cx| {
            GitGraph::new(
                repository.read(cx).id,
                project.read(cx).git_store().clone(),
                workspace_weak,
                None,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        (git_graph, project, sha, cx)
    }

    #[gpui::test]
    async fn test_repository_menu_lists_linked_worktrees_and_opens_one(cx: &mut TestAppContext) {
        let (git_graph, project, _, cx) = graph_with_linked_worktrees(cx).await;

        let entries = git_graph.read_with(&*cx, |graph, cx| graph.repository_menu_entries(cx));
        assert_eq!(
            entries
                .iter()
                .map(|entry| (
                    entry.label.to_string(),
                    entry.is_worktree,
                    entry.is_selected
                ))
                .collect::<Vec<_>>(),
            vec![
                ("project".to_string(), false, true),
                ("feature (feature)".to_string(), true, false),
            ],
            "the worktree whose folder is gone is left out"
        );
        let feature_path = PathBuf::from(util::path!("/worktrees/feature"));
        assert_eq!(
            entries[1].target,
            RepositoryMenuTarget::Worktree(feature_path.clone()),
            "the project has no repository for the worktree before it is picked"
        );

        git_graph.update(cx, |graph, cx| {
            graph.select_repository_menu_target(entries[1].target.clone(), cx);
        });
        cx.run_until_parked();

        git_graph.read_with(&*cx, |graph, cx| {
            let repository = graph
                .get_repository(cx)
                .expect("the graph should be on the worktree's repository");
            let repository = repository.read(cx);
            assert_eq!(
                repository.work_directory_abs_path.as_ref(),
                feature_path.as_path()
            );
            assert!(repository.is_linked_worktree());
            assert_eq!(
                graph.uncommitted_entries(cx).len(),
                1,
                "the worktree's untracked file is its uncommitted change"
            );
            assert!(graph.pending_worktree_selection.is_none());
        });
        project.read_with(&*cx, |project, cx| {
            let worktree = project
                .worktrees(cx)
                .find(|worktree| worktree.read(cx).abs_path().as_ref() == feature_path.as_path())
                .expect("the worktree is opened in the project");
            assert!(
                !worktree.read(cx).is_visible(),
                "the opened worktree stays out of the project panel"
            );
        });

        let entries = git_graph.read_with(&*cx, |graph, cx| graph.repository_menu_entries(cx));
        assert_eq!(
            entries
                .iter()
                .map(|entry| (
                    entry.label.to_string(),
                    entry.is_worktree,
                    entry.is_selected
                ))
                .collect::<Vec<_>>(),
            vec![
                ("project".to_string(), false, false),
                ("feature (feature)".to_string(), true, true),
            ],
            "the opened worktree stays listed under its main checkout"
        );
    }

    #[gpui::test]
    async fn test_other_worktrees_get_their_own_uncommitted_rows(cx: &mut TestAppContext) {
        let (git_graph, _project, sha, cx) = graph_with_linked_worktrees(cx).await;
        let feature_path = PathBuf::from(util::path!("/worktrees/feature"));

        git_graph.update(cx, |graph, cx| {
            assert_eq!(
                graph.graph_data.uncommitted_rows,
                vec![
                    UncommittedRow {
                        worktree: None,
                        parent: Some(sha),
                    },
                    UncommittedRow {
                        worktree: Some(feature_path.clone()),
                        parent: Some(sha),
                    },
                ],
                "the dirty worktree gets a row after the graph's own; the one whose folder is gone does not"
            );
            assert_eq!(graph.graph_data.uncommitted_row_count, 2);
            assert_eq!(
                graph.graph_data.commits.len(),
                3,
                "both rows sit above the one commit"
            );
            assert_eq!(
                graph.worktree_changed_file_count(&feature_path, cx),
                1,
                "the worktree's untracked file is counted by `git status`"
            );
            assert!(
                graph.repository_at(&feature_path, cx).is_none(),
                "counting doesn't open the worktree"
            );
            assert!(graph.uncommitted_selected);
            assert_eq!(graph.selected_uncommitted_row, 0);
            assert!(graph.selected_rows().contains(0));
            assert!(!graph.selected_rows().contains(1));

            assert_eq!(
                graph.uncommitted_row_chip(0, cx),
                Some(("main".into(), true)),
                "the checked-out branch's chip, with its check, is on the graph's own row"
            );
            assert!(graph.checked_out_branch_on_uncommitted_row(cx));
            assert_eq!(
                graph.uncommitted_row_chip(1, cx),
                Some(("feature \u{b7} feature".into(), false)),
                "another worktree's row shows the worktree and its branch, without a check"
            );
            assert_eq!(graph.uncommitted_row_chip(2, cx), None, "commits get no such chip");

            graph.select_entry(1, ScrollStrategy::Nearest, cx);
            assert!(graph.uncommitted_selected);
            assert_eq!(graph.selected_uncommitted_row, 1);
            assert!(graph.selected_rows().contains(1));
            assert!(!graph.selected_rows().contains(0));
        });
        cx.run_until_parked();

        git_graph.update_in(cx, |graph, window, cx| {
            let repository = graph
                .panel_repository(cx)
                .expect("selecting the row opens the worktree's repository");
            assert_eq!(
                repository.read(cx).work_directory_abs_path.as_ref(),
                feature_path.as_path()
            );
            assert!(
                graph.get_repository(cx).is_some_and(|repository| {
                    repository.read(cx).work_directory_abs_path.as_ref()
                        == Path::new(util::path!("/project"))
                }),
                "the graph stays on its own repository"
            );
            assert_eq!(
                graph.graph_data.uncommitted_rows.len(),
                2,
                "the row stays, now counted from the opened repository"
            );
            assert_eq!(graph.worktree_changed_file_count(&feature_path, cx), 1);

            graph.select_prev(&SelectPrevious, window, cx);
            assert!(graph.uncommitted_selected);
            assert_eq!(graph.selected_uncommitted_row, 0);

            graph.select_next(&SelectNext, window, cx);
            assert_eq!(graph.selected_uncommitted_row, 1);
            graph.select_next(&SelectNext, window, cx);
            assert!(!graph.uncommitted_selected);
            assert_eq!(graph.selected_entry_idx, Some(2));
        });
    }

    fn right_click_row(git_graph: &Entity<GitGraph>, row: usize, cx: &mut gpui::VisualTestContext) {
        git_graph.update_in(cx, |graph, window, cx| {
            let event = MouseDownEvent {
                button: MouseButton::Right,
                position: point(px(20.), px(20.)),
                ..Default::default()
            };
            graph.handle_entry_secondary_mouse_down(row, &event, window, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_uncommitted_rows_have_a_context_menu(cx: &mut TestAppContext) {
        let (git_graph, project, _, cx) = graph_with_linked_worktrees(cx).await;
        let feature_path = PathBuf::from(util::path!("/worktrees/feature"));
        let workspace = git_graph.read_with(&*cx, |graph, _| graph.workspace.upgrade().unwrap());
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(git_graph.clone()), None, true, window, cx);
        });
        cx.run_until_parked();

        // The graph's own row.
        right_click_row(&git_graph, 0, cx);
        assert!(cx.debug_bounds("MENU_ITEM-Open Changes").is_some());
        assert!(cx.debug_bounds("MENU_ITEM-Stash All").is_some());
        assert!(cx.debug_bounds("MENU_ITEM-Switch to Worktree").is_none());
        assert!(cx.debug_bounds("MENU_ITEM-Remove Worktree…").is_none());
        assert!(
            cx.debug_bounds("MENU_ITEM-Remove Worktree and Delete Branch…")
                .is_none()
        );

        // The row of the worktree on `feature`.
        right_click_row(&git_graph, 1, cx);
        for selector in [
            "MENU_ITEM-Open Changes",
            "MENU_ITEM-Stash All",
            "MENU_ITEM-Copy Path",
            "MENU_ITEM-Switch to Worktree",
            "MENU_ITEM-Remove Worktree…",
            "MENU_ITEM-Remove Worktree and Delete Branch…",
        ] {
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
        }

        // An action on a worktree that isn't open yet opens it and then runs
        // on that worktree's repository.
        git_graph.update_in(cx, |graph, window, cx| {
            assert!(graph.repository_at(&feature_path, cx).is_none());
            graph.with_uncommitted_repository(
                Some(feature_path.clone()),
                window,
                cx,
                |graph, repository, window, cx| {
                    assert_eq!(
                        repository.read(cx).work_directory_abs_path.as_ref(),
                        Path::new(util::path!("/worktrees/feature"))
                    );
                    graph.open_uncommitted_diff(Some(repository), window, cx);
                },
            );
        });
        cx.run_until_parked();
        workspace.read_with(&*cx, |workspace, cx| {
            let diff = workspace
                .items_of_type::<ProjectDiff>(cx)
                .next()
                .expect("the diff is opened");
            let repository = diff.read(cx).repo(cx).expect("the diff has a repository");
            assert_eq!(
                repository.read(cx).work_directory_abs_path.as_ref(),
                feature_path.as_path()
            );
            assert_ne!(
                project.read(cx).active_repository(cx),
                Some(repository),
                "the project's active repository is another one"
            );
        });
    }

    #[gpui::test]
    async fn test_worktree_removal_confirmation_names_losses_and_lock(cx: &mut TestAppContext) {
        let (git_graph, project, _, cx) = graph_with_linked_worktrees(cx).await;
        let feature_path = PathBuf::from(util::path!("/worktrees/feature"));
        let fs = project.read_with(&*cx, |project, _| project.fs().clone());
        let remove = |cx: &mut gpui::VisualTestContext, with_branch: bool| {
            git_graph.update_in(cx, |graph, window, cx| {
                if with_branch {
                    graph.remove_worktree_and_delete_branch(
                        "feature".to_string(),
                        feature_path.clone(),
                        window,
                        cx,
                    );
                } else {
                    let worktree = GraphWorktree {
                        name: "feature".into(),
                        branch_name: Some("feature".into()),
                        path: feature_path.clone(),
                    };
                    graph.remove_worktree(worktree, window, cx);
                }
            });
            let (_, detail) = cx.pending_prompt().expect("the removal is confirmed first");
            cx.simulate_prompt_answer("Cancel");
            cx.run_until_parked();
            detail
        };

        let detail = remove(cx, false);
        assert!(detail.contains("1 uncommitted file in it. Its branch feature is kept."));
        assert!(!detail.contains("locked"));

        fs.write(
            Path::new(util::path!("/project/.git/worktrees/feature/locked")),
            b"claude agent",
        )
        .await
        .unwrap();
        cx.run_until_parked();
        for with_branch in [false, true] {
            let detail = remove(cx, with_branch);
            assert!(detail.contains("1 uncommitted file in it"), "{detail}");
            assert!(
                detail.contains(
                    "This worktree is locked (claude agent). An agent may still be working in it."
                ),
                "{detail}"
            );
        }
        assert!(
            fs.is_dir(&feature_path).await,
            "canceling keeps the worktree"
        );
    }
}
