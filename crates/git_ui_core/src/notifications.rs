use std::{
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::Result;
use editor::Editor;
use fs::{Fs, RemoveOptions};
use gpui::{App, Context, Entity, SharedString, WeakEntity};
use language::Buffer;
use notifications::status_toast::StatusToast;
use project::Project;
use proto::RpcError;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::Workspace;

const INDEX_LOCK: &str = "index.lock";

/// A younger `index.lock` may belong to a git process that is still running.
const STALE_INDEX_LOCK_AGE: Duration = Duration::from_secs(60);

pub fn open_output(
    operation: impl Into<SharedString>,
    workspace: &mut Workspace,
    output: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let operation = operation.into();

    let plain_text = terminal::strip_ansi_text(output.as_bytes());

    let buffer = cx.new(|cx| Buffer::local(plain_text.as_str(), cx));
    buffer.update(cx, |buffer, cx| {
        buffer.set_capability(language::Capability::ReadOnly, cx);
    });
    let editor = cx.new(|cx| {
        let mut editor = Editor::for_buffer(buffer, None, window, cx);
        editor.buffer().update(cx, |buffer, cx| {
            buffer.set_title(format!("Output from git {operation}"), cx);
        });
        editor.set_read_only(true);
        editor
    });

    workspace.add_item_to_center(Box::new(editor), window, cx);
}

fn is_non_fast_forward_error(error_message: &str) -> bool {
    (error_message.contains("[rejected]")
        && (error_message.contains("(non-fast-forward)")
            || error_message.contains("(fetch first)")))
        || (error_message.contains("Updates were rejected")
            && (error_message.contains("behind") || error_message.contains("remote")))
}

fn git_error_toast_title(action: &str, message: &str) -> String {
    if action == "push" && is_non_fast_forward_error(message) {
        "Push rejected: fetch and integrate remote changes before pushing again".to_string()
    } else {
        format!("git {action} failed")
    }
}

pub fn show_error_toast(
    workspace: Entity<Workspace>,
    action: impl Into<SharedString>,
    e: anyhow::Error,
    cx: &mut App,
) {
    let action = action.into();
    let message = format_git_error_toast_message(&e);
    if message
        .matches(git::repository::REMOTE_CANCELLED_BY_USER)
        .next()
        .is_some()
    { // Hide the cancelled by user message
    } else {
        let full_message = format!("{e:#}");
        cx.defer(move |cx| {
            workspace.update(cx, |workspace, cx| {
                let toast = git_error_toast(workspace, action, message, &full_message, cx);
                workspace.toggle_status_toast(toast, cx)
            });
        });
    }
}

/// `full_message` is the error with its causes, where `message` may only have
/// the outermost one.
fn git_error_toast(
    workspace: &Workspace,
    action: SharedString,
    message: String,
    full_message: &str,
    cx: &mut Context<Workspace>,
) -> Entity<StatusToast> {
    let workspace_weak = cx.weak_entity();
    let locked_git_dir = locked_git_dir(full_message, workspace.project().read(cx), cx);
    let title = if locked_git_dir.is_some() {
        format!("git {action} failed: {INDEX_LOCK} exists")
    } else {
        git_error_toast_title(&action, &message)
    };
    StatusToast::new(title, cx, |this, _cx| {
        let this = this.icon(
            Icon::new(IconName::XCircle)
                .size(IconSize::Small)
                .color(Color::Error),
        );
        // A toast has room for one action.
        if let Some(git_dir) = locked_git_dir {
            return this.action("Remove Lock", move |_, cx| {
                remove_index_lock(workspace_weak.clone(), git_dir.clone(), action.clone(), cx);
            });
        }
        this.action("View Log", move |window, cx| {
            let message = message.clone();
            let action = action.clone();
            workspace_weak
                .update(cx, move |workspace, cx| {
                    open_output(action, workspace, &message, window, cx)
                })
                .ok();
        })
    })
}

/// The git directory whose `index.lock` git says is in its way. Only that of
/// one of the project's repositories, which for a linked worktree is its own
/// under `.git/worktrees`, and only in a local project, as the file is on the
/// host otherwise.
fn locked_git_dir(error_message: &str, project: &Project, cx: &App) -> Option<Arc<Path>> {
    if !project.is_local() {
        return None;
    }
    let lock_path = error_message
        .split("Unable to create '")
        .skip(1)
        .find_map(|rest| {
            let (path, _) = rest.split_once("': File exists")?;
            let path = Path::new(path);
            (path.file_name()? == INDEX_LOCK).then_some(path)
        })?;
    let git_dir = lock_path.parent()?;
    project
        .repositories(cx)
        .values()
        .map(|repository| &repository.read(cx).repository_dir_abs_path)
        .find(|repository_dir| repository_dir.as_ref() == git_dir)
        .cloned()
}

fn remove_index_lock(
    workspace: WeakEntity<Workspace>,
    git_dir: Arc<Path>,
    action: SharedString,
    cx: &mut App,
) {
    let Some(fs) = workspace
        .upgrade()
        .map(|workspace| workspace.read(cx).project().read(cx).fs().clone())
    else {
        return;
    };
    cx.spawn(async move |cx| {
        let (text, icon, color) = match remove_stale_index_lock(fs.as_ref(), &git_dir).await {
            Ok(true) => (
                format!("Removed {INDEX_LOCK}. You can try git {action} again."),
                IconName::Check,
                Color::Success,
            ),
            Ok(false) => (
                format!(
                    "Kept {INDEX_LOCK}: it is less than a minute old, so git may still be running"
                ),
                IconName::Warning,
                Color::Warning,
            ),
            Err(error) => {
                log::error!("removing {INDEX_LOCK} in {}: {error:#}", git_dir.display());
                (
                    format!("Could not remove {INDEX_LOCK}: {error}"),
                    IconName::XCircle,
                    Color::Error,
                )
            }
        };
        workspace
            .update(cx, |workspace, cx| {
                let toast = StatusToast::new(text, cx, |this, _cx| {
                    this.icon(Icon::new(icon).size(IconSize::Small).color(color))
                });
                workspace.toggle_status_toast(toast, cx);
            })
            .log_err();
    })
    .detach();
}

/// Deletes the `index.lock` in `git_dir` unless it is recent. Returns whether
/// it is gone, which it may already have been.
async fn remove_stale_index_lock(fs: &dyn Fs, git_dir: &Path) -> Result<bool> {
    let lock_path = git_dir.join(INDEX_LOCK);
    let Some(metadata) = fs.metadata(&lock_path).await? else {
        return Ok(true);
    };
    // A time in the future says nothing about the age, so that lock is kept.
    let is_stale = SystemTime::now()
        .duration_since(metadata.mtime.timestamp_for_user())
        .is_ok_and(|age| age >= STALE_INDEX_LOCK_AGE);
    if !is_stale {
        return Ok(false);
    }
    fs.remove_file(
        &lock_path,
        RemoveOptions {
            recursive: false,
            ignore_if_not_exists: true,
        },
    )
    .await?;
    Ok(true)
}

fn rpc_error_raw_message_from_chain(error: &anyhow::Error) -> Option<&str> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RpcError>().map(RpcError::raw_message))
}

fn format_git_error_toast_message(error: &anyhow::Error) -> String {
    if let Some(message) = rpc_error_raw_message_from_chain(error) {
        message.trim().to_string()
    } else {
        error.to_string().trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use project::project_settings::ProjectSettings;
    use serde_json::json;
    use settings::{Settings as _, SettingsStore};
    use workspace::{MultiWorkspace, ToastAction, ToastView as _};

    /// A project on `/project` and on its linked worktree `/feature`.
    async fn project_with_linked_worktree(
        cx: &mut TestAppContext,
    ) -> (Arc<FakeFs>, Entity<Workspace>, &mut VisualTestContext) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            ProjectSettings::register(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            util::path!("/project"),
            json!({ ".git": {}, "file.txt": "" }),
        )
        .await;
        fs.add_linked_worktree_for_repo(
            Path::new(util::path!("/project/.git")),
            false,
            git::repository::Worktree {
                path: util::path!("/feature").into(),
                ref_name: Some("refs/heads/feature".into()),
                sha: "abc123".into(),
                is_main: false,
                is_bare: false,
                locked: None,
            },
        )
        .await;
        let project = Project::test(
            fs.clone(),
            [
                Path::new(util::path!("/project")),
                Path::new(util::path!("/feature")),
            ],
            cx,
        )
        .await;
        cx.run_until_parked();
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(&*cx, |multi, _| multi.workspace().clone());
        (fs, workspace, cx)
    }

    fn lock_error(lock_path: &str) -> String {
        format!(
            "error: Unable to create '{lock_path}': File exists.\n\n\
             Another git process seems to be running in this repository"
        )
    }

    fn toast_action(
        workspace: &Entity<Workspace>,
        error_message: &str,
        cx: &mut VisualTestContext,
    ) -> ToastAction {
        workspace.update(cx, |workspace, cx| {
            git_error_toast(
                workspace,
                "pull".into(),
                error_message.to_string(),
                error_message,
                cx,
            )
            .read(cx)
            .action()
            .expect("an error toast has an action")
        })
    }

    #[gpui::test]
    async fn test_remove_lock_deletes_only_an_old_index_lock(cx: &mut TestAppContext) {
        let (fs, workspace, cx) = project_with_linked_worktree(cx).await;
        for lock_path in [
            util::path!("/project/.git/index.lock"),
            util::path!("/project/.git/worktrees/feature/index.lock"),
        ] {
            let lock = Path::new(lock_path);
            let other_lock = lock.with_file_name("HEAD.lock");
            // Git names the path with forward slashes on every platform.
            let error_message = lock_error(&lock_path.replace('\\', "/"));
            let click = |cx: &mut VisualTestContext| {
                let action = toast_action(&workspace, &error_message, cx);
                assert_eq!(action.label, "Remove Lock");
                let on_click = action.on_click.expect("the action does something");
                cx.update(|window, cx| on_click(window, cx));
                cx.run_until_parked();
            };

            fs.set_next_mtime(SystemTime::now());
            fs.insert_file(lock, Vec::new()).await;
            click(cx);
            assert!(fs.is_file(lock).await, "a fresh lock is kept");

            fs.set_next_mtime(SystemTime::now() - 2 * STALE_INDEX_LOCK_AGE);
            fs.insert_file(lock, Vec::new()).await;
            fs.insert_file(&other_lock, Vec::new()).await;
            click(cx);
            assert!(!fs.is_file(lock).await, "an old lock is deleted");
            assert!(fs.is_file(&other_lock).await, "another file is not");

            let gone = remove_stale_index_lock(fs.as_ref(), lock.parent().unwrap()).await;
            assert!(gone.unwrap(), "a lock that is already gone is a success");
        }
    }

    #[gpui::test]
    async fn test_other_git_errors_do_not_offer_to_remove_a_lock(cx: &mut TestAppContext) {
        let (_fs, workspace, cx) = project_with_linked_worktree(cx).await;
        for error_message in [
            "fatal: Authentication failed".to_string(),
            lock_error(util::path!("/project/.git/HEAD.lock")),
            lock_error(util::path!("/project/.git/my-index.lock")),
            lock_error(util::path!("/project/index.lock")),
            lock_error(util::path!("/elsewhere/.git/index.lock")),
        ] {
            let action = toast_action(&workspace, &error_message, cx);
            assert_eq!(action.label, "View Log", "{error_message}");
        }
    }

    #[test]
    fn test_is_non_fast_forward_error_standard_format() {
        let error = "error: failed to push some refs to 'origin'\n\
                     To https://github.com/user/repo.git\n\
                     ! [rejected]        main -> main (non-fast-forward)";
        assert!(is_non_fast_forward_error(error));
    }

    #[test]
    fn test_is_non_fast_forward_error_behind_variant() {
        let error = "Updates were rejected because the tip of your current branch is behind\n\
                     its remote counterpart.";
        assert!(is_non_fast_forward_error(error));
    }

    #[test]
    fn test_is_non_fast_forward_error_remote_variant() {
        let error = "Updates were rejected because the remote contains work that you do\n\
                     not have locally.";
        assert!(is_non_fast_forward_error(error));
    }

    #[test]
    fn test_is_non_fast_forward_error_combined_patterns() {
        let error = "! [rejected]        main -> main (non-fast-forward)\n\
                     error: failed to push some refs to 'https://github.com/user/repo.git'\n\
                     hint: Updates were rejected because the remote contains work that you do\n\
                     hint: not have locally.";
        assert!(is_non_fast_forward_error(error));
    }

    #[test]
    fn test_is_non_fast_forward_error_false_positives() {
        assert!(!is_non_fast_forward_error("error: failed to push"));

        assert!(!is_non_fast_forward_error("fatal: Authentication failed"));

        assert!(!is_non_fast_forward_error(
            "error: RPC failed; curl 56 OpenSSL"
        ));

        assert!(!is_non_fast_forward_error("[rejected]"));
        assert!(!is_non_fast_forward_error("Updates were rejected"));
        assert!(!is_non_fast_forward_error("(non-fast-forward)"));

        assert!(!is_non_fast_forward_error("fatal: could not read Username"));
    }

    #[test]
    fn test_is_non_fast_forward_error_edge_cases() {
        assert!(!is_non_fast_forward_error(""));

        assert!(!is_non_fast_forward_error("   "));
        assert!(!is_non_fast_forward_error("\n\n"));

        assert!(!is_non_fast_forward_error("random error message"));

        assert!(!is_non_fast_forward_error(
            "! [REJECTED] main -> main (NON-FAST-FORWARD)"
        ));
    }

    #[test]
    fn test_is_non_fast_forward_error_multiline_real_world() {
        let error = "
            To https://github.com/user/repo.git
             ! [rejected]        feature-branch -> feature-branch (non-fast-forward)
            error: failed to push some refs to 'https://github.com/user/repo.git'
            hint: Updates were rejected because the remote contains work that you do
            hint: not have locally. This is usually caused by another repository pushing
            hint: to the same ref. You may want to first integrate the remote changes
            hint: (e.g., 'git pull ...') before pushing again.
            hint: See the 'Note about fast-forwards' in 'git push --help' for details.
        ";
        assert!(is_non_fast_forward_error(error));
    }

    #[test]
    fn test_format_git_error_toast_message_prefers_raw_rpc_message() {
        let rpc_error = RpcError::from_proto(
            &proto::Error {
                message:
                    "Your local changes to the following files would be overwritten by merge\n"
                        .to_string(),
                code: proto::ErrorCode::Internal as i32,
                tags: Default::default(),
            },
            "Pull",
        );

        let message = format_git_error_toast_message(&rpc_error);
        assert_eq!(
            message,
            "Your local changes to the following files would be overwritten by merge"
        );
    }

    #[test]
    fn test_format_git_error_toast_message_prefers_raw_rpc_message_when_wrapped() {
        let rpc_error = RpcError::from_proto(
            &proto::Error {
                message:
                    "Your local changes to the following files would be overwritten by merge\n"
                        .to_string(),
                code: proto::ErrorCode::Internal as i32,
                tags: Default::default(),
            },
            "Pull",
        );
        let wrapped = rpc_error.context("sending pull request");

        let message = format_git_error_toast_message(&wrapped);
        assert_eq!(
            message,
            "Your local changes to the following files would be overwritten by merge"
        );
    }
}
