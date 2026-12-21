//! Maintain the visible Markdown rows and scroll anchor as history changes.
use super::*;

fn update_row(
    row: &mut MarkdownRow,
    old: Option<&mercury_engine::Turn>,
    turn: &mercury_engine::Turn,
) {
    row.resize_with(turn.entries.len(), || None);
    for (index, (slot, entry)) in row.iter_mut().zip(&turn.entries).enumerate() {
        let Entry::Assistant { text, .. } = entry else {
            *slot = None;
            continue;
        };
        if let Some(content) = slot.as_mut()
            && let Some(Entry::Assistant { text: previous, .. }) =
                old.and_then(|t| t.entries.get(index))
            && let Some(suffix) = text.strip_prefix(previous)
        {
            content.push_str(suffix);
        } else {
            *slot = Some(markdown::Content::parse(text));
        }
    }
}

impl Mercury {
    pub(super) fn visible_turns(&self) -> Range<usize> {
        if self.mounted_turns.is_empty() {
            chat_scroll::latest(&self.history.turns)
        } else {
            self.mounted_turns.clone()
        }
    }

    // Reuse overlapping rows by their absolute turn, never by a page-relative
    // position. A correction can replace previously completed text.
    pub(super) fn mount_turns(&mut self, range: Range<usize>, previous: Option<&History>) {
        let old_start = self.mounted_turns.start;
        let mut rows = std::mem::take(&mut self.rendered);
        self.rendered = range
            .clone()
            .map(|index| {
                let mut row = index
                    .checked_sub(old_start)
                    .and_then(|i| rows.get_mut(i))
                    .map(std::mem::take)
                    .unwrap_or_default();
                let old = previous.unwrap_or(&self.history).turns.get(index);
                update_row(&mut row, old, &self.history.turns[index]);
                row
            })
            .collect();
        self.mounted_turns = range;
    }

    pub(super) fn rebuild_markdown(&mut self) {
        self.rendered.clear();
        self.mount_turns(chat_scroll::latest(&self.history.turns), None);
    }

    pub(super) fn accept_snapshot(&mut self, history: History) {
        let visible = self.visible_turns();
        let previous = std::mem::replace(&mut self.history, history);
        if visible.end > self.history.turns.len() {
            self.follow_stream = true;
            self.chat_anchor = None;
            self.chat_scroll = None;
        }
        let next = if self.follow_stream || visible.is_empty() {
            chat_scroll::latest(&self.history.turns)
        } else {
            visible
        };
        self.mount_turns(next, Some(&previous));
    }

    pub(super) fn streaming_parts(
        &mut self,
    ) -> Option<(&mut mercury_engine::Turn, Option<&mut MarkdownRow>)> {
        let at_end = self.visible_turns().end == self.history.turns.len();
        let turn = self
            .history
            .turns
            .last_mut()
            .filter(|t| t.status == mercury_engine::Status::Running)?;
        Some((turn, self.rendered.last_mut().filter(|_| at_end)))
    }

    pub(super) fn show_page(
        &mut self,
        epoch: u64,
        direction: chat_scroll::Direction,
    ) -> Task<Message> {
        if epoch != self.run_id {
            return Task::none();
        }
        if matches!(direction, chat_scroll::Direction::Latest) {
            return self.jump_to_latest();
        }
        let Some((range, turn)) =
            chat_scroll::adjacent(&self.history.turns, self.visible_turns(), direction)
        else {
            return Task::none();
        };
        self.mount_turns(range, None);
        self.follow_stream = false;
        self.chat_anchor = Some(chat_scroll::Anchor {
            turn,
            fraction: 0.0,
        });
        self.schedule_chat_scroll_restore()
    }

    pub(super) fn jump_to_latest(&mut self) -> Task<Message> {
        self.mount_turns(chat_scroll::latest(&self.history.turns), None);
        self.follow_stream = true;
        self.chat_scroll = None;
        self.chat_anchor = None;
        self.schedule_chat_scroll_restore()
    }

    pub(super) fn follow_submission(&mut self) -> Task<Message> {
        if self.follow_stream {
            Task::none()
        } else {
            self.jump_to_latest()
        }
    }

    pub(super) fn scrolled(
        &mut self,
        hud: bool,
        bottom: bool,
        offset: widget::scrollable::AbsoluteOffset,
    ) -> Task<Message> {
        if self.pending_scroll_restore || hud != self.hud_transcript_active() {
            return Task::none();
        }
        let visible = self.visible_turns();
        let following = bottom && visible.end == self.history.turns.len();
        let resumed = following && !self.follow_stream;
        self.follow_stream = following;
        self.chat_scroll = Some(offset);
        if !following {
            return chat_scroll::measure_anchor(hud, visible)
                .map(move |anchor| Message::ChatAnchorMeasured(hud, anchor));
        }
        self.chat_anchor = None;
        if resumed {
            return widget::operation::snap_to_end(chat_scroll::scroll_id(hud));
        }
        Task::none()
    }
}
