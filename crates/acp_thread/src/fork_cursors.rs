use agent_client_protocol::{schema::MaybeUndefined, v2::schema as acp_v2};
use gpui::Context;

use crate::{AcpThread, AgentThreadEntry, AssistantMessageChunk, MessageIdentity};

/// The positions of a session that the agent announced it can fork at.
#[derive(Debug, Default)]
pub(crate) struct ForkCursors(Vec<ForkCursor>);

#[derive(Debug)]
struct ForkCursor {
    id: acp_v2::CursorId,
    anchor: acp_v2::CursorAnchor,
    can_fork: bool,
}

impl ForkCursors {
    fn update(&mut self, update: acp_v2::CursorUpdate) {
        let can_fork = match update.capabilities {
            MaybeUndefined::Undefined => None,
            MaybeUndefined::Null => Some(false),
            MaybeUndefined::Value(capabilities) => Some(capabilities.fork.is_some()),
        };
        if let Some(cursor) = self
            .0
            .iter_mut()
            .find(|cursor| cursor.id == update.cursor_id)
        {
            if let Some(can_fork) = can_fork {
                cursor.can_fork = can_fork;
            }
            if let Some(anchor) = update.anchor {
                cursor.anchor = anchor;
            }
        } else if let Some(anchor) = update.anchor {
            self.0.push(ForkCursor {
                id: update.cursor_id,
                anchor,
                can_fork: can_fork.unwrap_or(false),
            });
        }
    }

    fn find(
        &self,
        entry: &AgentThreadEntry,
        position: acp_v2::CursorAnchorPosition,
    ) -> Option<acp_v2::CursorId> {
        self.0
            .iter()
            .rev()
            .find(|cursor| cursor.can_fork && is_anchored_to(&cursor.anchor, entry, &position))
            .map(|cursor| cursor.id.clone())
    }
}

fn is_anchored_to(
    anchor: &acp_v2::CursorAnchor,
    entry: &AgentThreadEntry,
    position: &acp_v2::CursorAnchorPosition,
) -> bool {
    match (anchor, entry) {
        (acp_v2::CursorAnchor::UserMessage(anchor), AgentThreadEntry::UserMessage(message)) => {
            &anchor.position == position && has_id(&message.identity, &anchor.message_id)
        }
        (
            acp_v2::CursorAnchor::SessionMessage(anchor),
            AgentThreadEntry::SessionMessage(message),
        ) => &anchor.position == position && has_id(&message.identity, &anchor.message_id),
        // An entry can hold several messages, and only its outer edge is a position between
        // entries.
        (
            acp_v2::CursorAnchor::AgentMessage(anchor),
            AgentThreadEntry::AssistantMessage(message),
        ) => {
            &anchor.position == position
                && matches!(
                    edge_chunk(&message.chunks, position),
                    Some(AssistantMessageChunk::Message { identity, .. })
                        if has_id(identity, &anchor.message_id)
                )
        }
        (
            acp_v2::CursorAnchor::AgentThought(anchor),
            AgentThreadEntry::AssistantMessage(message),
        ) => {
            &anchor.position == position
                && matches!(
                    edge_chunk(&message.chunks, position),
                    Some(AssistantMessageChunk::Thought { identity, .. })
                        if has_id(identity, &anchor.message_id)
                )
        }
        (acp_v2::CursorAnchor::ToolCall(anchor), AgentThreadEntry::ToolCall(tool_call)) => {
            &anchor.position == position && anchor.tool_call_id == tool_call.id
        }
        (
            acp_v2::CursorAnchor::Compaction(anchor),
            AgentThreadEntry::ContextCompaction(compaction),
        ) => &anchor.position == position && anchor.compaction_id.0 == compaction.id.0,
        _ => false,
    }
}

fn edge_chunk<'a>(
    chunks: &'a [AssistantMessageChunk],
    position: &acp_v2::CursorAnchorPosition,
) -> Option<&'a AssistantMessageChunk> {
    match position {
        acp_v2::CursorAnchorPosition::Before => chunks.first(),
        acp_v2::CursorAnchorPosition::After => chunks.last(),
        _ => None,
    }
}

fn has_id(identity: &MessageIdentity, message_id: &acp_v2::MessageId) -> bool {
    matches!(identity, MessageIdentity::Keyed(id) if id == message_id)
}

impl AcpThread {
    pub fn update_cursor(&mut self, update: acp_v2::CursorUpdate, cx: &mut Context<Self>) {
        self.fork_cursors.update(update);
        cx.notify();
    }

    /// The cursor for a fork that keeps the entries before `entry_index` and drops the rest,
    /// if the agent can fork there.
    pub fn fork_cursor_before(&self, entry_index: usize) -> Option<acp_v2::CursorId> {
        if self.parent_session_id.is_some() || !self.connection.supports_fork_session() {
            return None;
        }
        if let Some(entry) = self.entries.get(entry_index)
            && let Some(cursor_id) = self
                .fork_cursors
                .find(entry, acp_v2::CursorAnchorPosition::Before)
        {
            return Some(cursor_id);
        }
        // Agents don't know about elicitation entries, so they never anchor a cursor to one.
        let previous = self
            .entries
            .get(..entry_index)?
            .iter()
            .rev()
            .find(|entry| !matches!(entry, AgentThreadEntry::Elicitation(_)))?;
        self.fork_cursors
            .find(previous, acp_v2::CursorAnchorPosition::After)
    }

    /// The index after the last entry of the turn that contains `entry_index`.
    pub fn turn_end_index(&self, entry_index: usize) -> usize {
        self.entries
            .iter()
            .enumerate()
            .skip(entry_index + 1)
            .find_map(|(index, entry)| {
                matches!(entry, AgentThreadEntry::UserMessage(_)).then_some(index)
            })
            .unwrap_or(self.entries.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentConnection as _, StubAgentConnection};
    use gpui::{Entity, TestAppContext};
    use project::{FakeFs, Project};
    use settings::SettingsStore;
    use std::{path::Path, rc::Rc};
    use util::path_list::PathList;

    async fn thread_with_two_turns(
        supports_fork_session: bool,
        cx: &mut TestAppContext,
    ) -> Entity<AcpThread> {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let connection =
            Rc::new(StubAgentConnection::new().with_supports_fork_session(supports_fork_session));
        let thread = cx
            .update(|cx| connection.new_session(project, PathList::new(&[Path::new("/test")]), cx))
            .await
            .expect("thread");
        thread.update(cx, |thread, cx| {
            for turn in ["1", "2"] {
                thread
                    .upsert_user_message(
                        acp_v2::UserMessage::new(format!("user-{turn}"))
                            .content(vec!["question".into()]),
                        cx,
                    )
                    .expect("user message");
                thread
                    .upsert_thought(
                        acp_v2::AgentThought::new(format!("thought-{turn}"))
                            .content(vec!["thinking".into()]),
                        cx,
                    )
                    .expect("thought");
                thread
                    .upsert_assistant_message(
                        acp_v2::AgentMessage::new(format!("answer-{turn}"))
                            .content(vec!["answer".into()]),
                        cx,
                    )
                    .expect("answer");
            }
            assert_eq!(thread.entries().len(), 4);
        });
        thread
    }

    fn cursor(id: &str, anchor: acp_v2::CursorAnchor) -> acp_v2::CursorUpdate {
        acp_v2::CursorUpdate::new(id).anchor(anchor).capabilities(
            acp_v2::CursorCapabilities::new().fork(acp_v2::CursorForkCapabilities::new()),
        )
    }

    fn before_user(message_id: &str) -> acp_v2::CursorAnchor {
        acp_v2::CursorAnchor::UserMessage(acp_v2::CursorMessageAnchor::new(
            message_id,
            acp_v2::CursorAnchorPosition::Before,
        ))
    }

    fn after_answer(message_id: &str) -> acp_v2::CursorAnchor {
        acp_v2::CursorAnchor::AgentMessage(acp_v2::CursorMessageAnchor::new(
            message_id,
            acp_v2::CursorAnchorPosition::After,
        ))
    }

    #[gpui::test]
    async fn cursors_resolve_to_the_boundary_they_are_anchored_to(cx: &mut TestAppContext) {
        let thread = thread_with_two_turns(true, cx).await;
        thread.update(cx, |thread, cx| {
            assert_eq!(thread.turn_end_index(1), 2);
            assert_eq!(thread.turn_end_index(3), 4);
            for index in 0..=4 {
                assert_eq!(thread.fork_cursor_before(index), None);
            }

            thread.update_cursor(cursor("end-1", after_answer("answer-1")), cx);
            assert_eq!(thread.fork_cursor_before(2), Some("end-1".into()));

            thread.update_cursor(cursor("start-2", before_user("user-2")), cx);
            thread.update_cursor(cursor("end-2", after_answer("answer-2")), cx);
            assert_eq!(thread.fork_cursor_before(2), Some("start-2".into()));
            assert_eq!(thread.fork_cursor_before(4), Some("end-2".into()));
            assert_eq!(thread.fork_cursor_before(0), None);
            assert_eq!(thread.fork_cursor_before(1), None);
            assert_eq!(thread.fork_cursor_before(3), None);

            // Withdrawn cursors must not be sent.
            thread.update_cursor(
                acp_v2::CursorUpdate::new("end-2").capabilities(None::<acp_v2::CursorCapabilities>),
                cx,
            );
            assert_eq!(thread.fork_cursor_before(4), None);
        });
    }

    #[gpui::test]
    async fn a_new_turn_without_a_cursor_is_not_forkable_at_its_end(cx: &mut TestAppContext) {
        let thread = thread_with_two_turns(true, cx).await;
        thread.update(cx, |thread, cx| {
            thread.update_cursor(cursor("start-2", before_user("user-2")), cx);
            assert_eq!(thread.fork_cursor_before(4), None);
        });
    }

    #[gpui::test]
    async fn cursors_need_an_agent_that_forks(cx: &mut TestAppContext) {
        let thread = thread_with_two_turns(false, cx).await;
        thread.update(cx, |thread, cx| {
            thread.update_cursor(cursor("start-2", before_user("user-2")), cx);
            assert_eq!(thread.fork_cursor_before(2), None);
        });
    }
}
