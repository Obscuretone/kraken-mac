use super::*;
use crate::transcript::SavedPrompt;

pub(super) struct PendingMessageEdit {
    chat: u64,
    source: String,
    prompt: SavedPrompt,
}

impl State {
    fn editable_saved_prompts(&self) -> impl Iterator<Item = &SavedPrompt> {
        let history_thread = if self.history_index == 0 {
            self.history_origin.as_deref()
        } else {
            self.earlier_pages.get(self.history_index - 1).map(|page| page.2.as_str())
        };
        let can_edit = !self.archived
            && history_thread.is_some_and(|thread| {
                self.active_thread.as_deref() == Some(thread)
                    && (claude_store::is_thread(thread) || self.codex_down.is_none())
            });
        self.history_transcript().entries().filter_map(move |entry| {
            can_edit.then_some(entry.saved_prompt()).flatten()
        })
    }

    pub(super) fn show_message_edit(&self) {
        let available = self.editable_saved_prompts().next().is_some();
        self.views.edit_message.setHidden(!available);
        self.views.edit_message.setEnabled(available && self.can_send() && !self.streaming());
    }

    pub(super) fn edit_saved_message(&mut self, turn: &str) {
        if !self.can_send() || self.streaming() || !self.save_chat_draft() {
            return;
        }
        let Some(prompt) = self.editable_saved_prompts().find(|prompt| prompt.turn == turn).cloned() else {
            return;
        };
        let Some(source) = self.active_thread.clone() else { return };
        self.waiting = self.request(Action::ChangeThread {
            id: source.clone(), workspace: self.chat.workspace.clone(), change: ThreadChange::ForkBefore(turn.into()),
        }, "Opening an editable copy of the saved message…");
        if self.waiting {
            self.pending_message_edit = Some(PendingMessageEdit { chat: self.chat.id, source, prompt });
        }
    }

    pub(super) fn open_message_edit(&mut self, source: String, turn: String, thread: String) {
        let Some(edit) = self.pending_message_edit.take().filter(|edit| {
            edit.chat == self.chat.id && edit.source == source && edit.prompt.turn == turn
        }) else { return };
        self.waiting = false;
        let workspace = self.chat.workspace.clone();
        let key = (workspace.clone(), Some(thread.clone()));
        self.open_key(key, || {
            let mut draft = ChatState::blank(workspace);
            draft.thread = Some(thread);
            draft.title = "Edited Message".into();
            draft.draft = Prompt { text: edit.prompt.text, attachments: edit.prompt.attachments };
            draft
        });
        self.owner_catalog_changed = true;
        self.persist_selection();
        self.presentation_window().makeFirstResponder(Some(&self.views.input));
    }
}

impl Controller {
    pub(super) fn saved_message_menu(&self) -> Option<Retained<NSMenu>> {
        let ivars = self.ivars().0.borrow();
        let state = ivars.as_ref().filter(|state| state.views.edit_message.isEnabled())?;
        let prompts: Vec<_> = state.editable_saved_prompts().collect();
        let menu = NSMenu::new(self.mtm());
        menu.setAutoenablesItems(false);
        for (index, prompt) in prompts.into_iter().enumerate().rev() {
            let line = prompt.text.lines().map(str::trim).find(|line| !line.is_empty());
            let title = line.unwrap_or("Attachments").chars().take(75).collect::<String>();
            let item = unsafe {
                menu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(&format!("{} · {title}", index + 1)),
                    Some(sel!(editSavedMessage:)), &NSString::from_str(""),
                )
            };
            unsafe {
                item.setTarget(Some(self));
                item.setRepresentedObject(Some(&NSString::from_str(&prompt.turn)));
            }
        }
        (menu.numberOfItems() > 0).then_some(menu)
    }
}
