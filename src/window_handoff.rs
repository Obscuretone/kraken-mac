use super::*;
use crate::handoff::{HostedCodexProvider, ReviewedContext};

pub(super) struct ProviderHandoff {
    pub(super) review: ReviewedContext,
    pub(super) options: TurnOptions,
}

impl State {
    pub(super) fn uses_local_inference(&self) -> bool {
        self.chat.options.model.as_deref().is_some_and(is_local_ollama_model)
    }

    pub(super) fn model_changes_provider(&self) -> bool {
        self.active_thread
            .as_deref()
            .zip(self.selected_model())
            .is_some_and(|(thread, model)| {
                claude_store::is_thread(thread) != model.id.starts_with(CLAUDE_MODEL_PREFIX)
                    || self.uses_local_inference() != is_local_ollama_model(&model.id)
            })
    }

    pub(super) fn can_review_handoff(&self) -> bool {
        self.handoff_model().is_some_and(|model| self.can_review_model(&model.id))
    }

    pub(super) fn can_review_model(&self, model: &str) -> bool {
        self.can_review_handoff_now()
            && self.models.iter().any(|available| available.id == model)
            && (model.starts_with(CLAUDE_MODEL_PREFIX) || self.codex_down.is_none())
            && (!self.uses_local_inference() || Self::hosted_codex_model(model))
            && (!self.requires_hosted_codex_binding(model) || self.hosted_codex_provider.is_some())
    }

    fn can_review_handoff_now(&self) -> bool {
        self.can_send()
            && self.active_thread.is_some()
            && !self.streaming()
            && self.queue.is_empty()
            && !self.views.chat_surface.isHidden()
    }

    fn requires_hosted_codex_binding(&self, model: &str) -> bool {
        Self::hosted_codex_model(model)
            && (self.uses_local_inference()
                || (self.active_thread.as_deref().is_some_and(claude_store::is_thread)
                    && self.engine.as_ref().and_then(Engine::owner_workspace).is_some()))
    }

    pub(super) fn handoff_model(&self) -> Option<&ModelChoice> {
        let source = self.active_thread.as_deref()?;
        if self.uses_local_inference() {
            self.hosted_codex_provider.as_ref()?;
            self.models.iter().find(|model| Self::hosted_codex_model(&model.id))
        } else if let Some(local) = self.models.iter().find(|model| is_local_ollama_model(&model.id)) {
            Some(local)
        } else if claude_store::is_thread(source) {
            if self.codex_down.is_some() {
                return None;
            }
            self.models
                .iter()
                .find(|model| !model.id.starts_with(CLAUDE_MODEL_PREFIX) && !is_local_ollama_model(&model.id))
        } else {
            self.models
                .iter()
                .find(|model| model.id == "claude/default")
                .or_else(|| {
                    self.models
                        .iter()
                        .find(|model| model.id.starts_with(CLAUDE_MODEL_PREFIX))
                })
        }
    }

    pub(super) fn hosted_codex_model(id: &str) -> bool {
        !id.starts_with(CLAUDE_MODEL_PREFIX) && !is_local_ollama_model(id)
    }

    pub(super) fn continuation_context(&self) -> Option<String> {
        crate::handoff::squash(
            &self.transcript,
            self.active_thread.as_deref()?,
            &self.chat.title,
            self.has_earlier_history(),
            self.goal.as_ref().map(|goal| goal.objective.as_str()),
            &self.plan,
        )
    }

    pub(super) fn prepare_provider_switch(&mut self, model: String, context: String) {
        let Some(source) = self.active_thread.clone() else { return };
        let review = ReviewedContext {
            source,
            workspace: self.chat.workspace.clone(),
            model: model.clone(),
            text: context,
            hosted: self.hosted_codex_provider.clone().filter(|_| self.requires_hosted_codex_binding(&model)),
        };
        let options = TurnOptions { model: Some(model), ..TurnOptions::default() };
        self.chat.handoff = Some(ProviderHandoff { review, options });
        self.apply_chat_model();
        self.status("The next message will use the selected model");
        self.presentation_window().makeFirstResponder(Some(&self.views.input));
    }

    pub(super) fn invalidate_handoff(&mut self) {
        self.handoff_revision = self.handoff_revision.wrapping_add(1);
        if self.chat.handoff.take().is_some() {
            self.apply_chat_model();
        }
    }

    pub(super) fn save_model_options(&mut self) {
        let options = self.turn_options();
        if let Some(handoff) = &mut self.chat.handoff {
            if options.model.as_ref() == Some(&handoff.review.model) {
                handoff.options = options;
            }
        } else if self.switching_provider.is_none() {
            self.chat.options = options;
        }
    }

    pub(super) fn accept_provider_switch(&mut self, source: String, thread: &str, options: TurnOptions) {
        let pinned = self.current_project_threads().iter().any(|row| row.id == source && row.pinned);
        if self.uses_local_inference() || options.model.as_deref().is_some_and(is_local_ollama_model)
            || self.engine.as_ref().and_then(Engine::owner_workspace).is_some()
        {
            // Earlier opens the source thread while the new route has its own transcript.
            self.transcript.clear();
            self.earlier_pages.clear();
            self.first_page_cursor = None;
            self.history_origin = Some(thread.to_owned());
            self.show_latest_history();
        }
        let tab = &mut self.chat;
        tab.options = options;
        if let Err(error) = self.continuations.switch(
            &tab.workspace, source.clone(), thread.to_owned(), tab.title.clone(), tab.options.clone(),
        ) {
            self.notice(&format!("Couldn't save the provider change: {error}"));
        }
        self.chat.thread = Some(thread.to_owned());
        self.chat.parent = None;
        self.chat.handoff = None;
        self.chat.context_usage = None;
        self.chat.request_usage = None;
        self.chat.title_suggestion = None;
        self.goal = None;
        self.queue.clear();
        self.queue_error = None;
        self.provider_status = None;
        if let Some(row) = self.current_project_threads_mut().and_then(|rows| rows.iter_mut().find(|row| row.id == source)) {
            row.id = thread.to_owned();
        }
        if pinned {
            self.pin_after_switch.insert(thread.to_owned(), self.chat.workspace.clone());
        }
        self.apply_chat_model();
        self.show_chat_header();
    }

    pub(super) fn restore_provider_source(&mut self) {
        if let Some((source, _)) = self.switching_provider.take() {
            self.invalidate_handoff();
            if self.active_thread.as_deref() != Some(&source) {
                self.active_thread = None;
                self.waiting = self.request(Action::Resume(source), "Restoring chat…");
            }
        }
    }

    pub(super) fn open_handoff_source(&mut self, id: &str) {
        if self.waiting || self.archived {
            return;
        }
        let id = self.continuations.head(self.projects.current(), id).to_owned();
        if self.chat.thread.as_deref() == Some(&id) && self.chat.workspace == self.projects.current() {
            self.show_chat_header();
        } else if let Some(row) = self.current_project_threads().iter().find(|row| row.id == id).cloned() {
            self.open_chat(row);
        } else {
            self.waiting = self.request(
                Action::FindHandoffSource {
                    id,
                    workspace: self.projects.current().to_owned(),
                },
                "Looking up the source chat…",
            );
        }
    }
}

impl Controller {
    #[cfg(debug_assertions)]
    pub(super) fn advance_automatic_handoff_fixture(&self) -> bool {
        let index = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars.as_ref() else { return false };
            if !state.demo || state.snapshot.is_none()
                || std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() != Ok("claude-to-codex")
            {
                return false;
            }
            let transcript = state.transcript.plain_text();
            if transcript.contains("Codex picked up the conversation.") && !state.streaming() {
                assert_eq!(state.active_thread.as_deref(), Some("fixture-provider-switch"));
                assert!(state.chat.handoff.is_none());
                return false;
            }
            let Some(index) = state.models.iter().position(|model| model.id == "fixture-model") else { return true };
            if !state.active_thread.as_deref().is_some_and(claude_store::is_thread)
                || !state.can_review_model("fixture-model") || !transcript.contains("Model haiku.")
            {
                return true;
            }
            index
        };
        let draft = "Continue on Codex.";
        self.update(|state| {
            state.views.input.setString(&NSString::from_str(draft));
            state.views.models.selectItemAtIndex(index as isize + 1);
        });
        self.select_model(sel!(selectModel:), None);
        self.update(|state| {
            let handoff = state.chat.handoff.as_ref().expect("Codex selected without a modal");
            assert!(handoff.review.text.contains("> Model haiku."));
            assert_eq!(state.views.input.string().to_string(), draft);
            assert!(state.pending_prompt.is_none());
            let ready = state.snapshot.as_ref().unwrap().with_extension("ready.png");
            assert!(capture(&state.views.window, &ready));
            state.submit(Submit::Send);
        });
        true
    }

    pub(super) fn review_handoff(&self, model: Option<ModelChoice>, snapshot: Option<&Path>) {
        let mut prepared = None;
        self.update(|state| {
            state.invalidate_handoff();
            state.apply_chat_model();
            let Some(model) = model.or_else(|| state.handoff_model().cloned()) else {
                state.status("The other provider's models are unavailable.");
                return;
            };
            if !state.can_review_handoff_now() {
                state.status(if state.streaming() || !state.queue.is_empty() {
                    "Wait for the current turn and queued messages to finish before switching providers."
                } else {
                    "This chat needs to be available for sending before you can switch providers."
                });
                return;
            }
            if !state.can_review_model(&model.id) {
                state.status("The selected provider or model is unavailable in this workspace.");
                return;
            }
            let to_claude = model.id.starts_with(CLAUDE_MODEL_PREFIX);
            let to_local = is_local_ollama_model(&model.id);
            let source = state
                .active_thread
                .as_ref()
                .expect("checked for an idle chat");
            let tab = &state.chat;
            let text = state.continuation_context().unwrap_or_else(|| "This chat has no earlier messages.".into());
            if snapshot.is_none()
                && claude_store::is_thread(source)
                && State::hosted_codex_model(&model.id)
            {
                state.prepare_provider_switch(model.id, text);
                return;
            }
            let hosted = state.hosted_codex_provider.clone().filter(|_| state.requires_hosted_codex_binding(&model.id));
            let destination = hosted.as_ref().map_or(
                if to_local { "Local Ollama" } else if to_claude { "Claude" } else { "Codex" },
                |provider| provider.name.as_str(),
            ).to_owned();
            prepared = Some((
                state.handoff_revision,
                source.clone(),
                tab.workspace.clone(),
                model,
                destination,
                hosted,
                text,
            ));
        });
        let Some((revision, source, workspace, model, destination, hosted, text)) = prepared else {
            return;
        };
        let to_local = is_local_ollama_model(&model.id);
        let model_label = if let Some(local) = model.id.strip_prefix("ollama/") {
            local.to_owned()
        } else if hosted.is_some() && model.name != model.id {
            format!("{} ({})", model.name, model.id)
        } else {
            model.name.clone()
        };
        let Some(text) = review(self.mtm(), &destination, &model_label, to_local, hosted.as_ref(), &text, snapshot) else {
            return;
        };
        self.update(|state| {
            if !state.can_review_model(&model.id)
                || revision != state.handoff_revision
                || state.active_thread.as_deref() != Some(&source)
                || state.projects.current() != workspace
                || state.chat.workspace != workspace
                || (hosted.is_some() && state.hosted_codex_provider != hosted)
            {
                state.status("The source chat changed. Reopen the handoff to continue.");
                return;
            }
            if !state
                .models
                .iter()
                .any(|available| available.id == model.id && available.name == model.name)
                || ((hosted.is_some() || destination == "Codex") && state.codex_down.is_some())
            {
                state.status(
                    "The destination model is unavailable. Reopen the handoff to choose again.",
                );
                return;
            }
            state.prepare_provider_switch(model.id, text);
        });
    }
}

fn review(
    mtm: MainThreadMarker,
    destination: &str,
    model: &str,
    local: bool,
    hosted: Option<&HostedCodexProvider>,
    text: &str,
    snapshot: Option<&Path>,
) -> Option<String> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!("Continue in {destination}")));
    let message = if local {
        format!("Local Ollama will process your next message and the context below on this Mac using {model}. You can edit the context before sending.")
    } else if let Some(hosted) = hosted {
        let recipient = hosted.endpoint.as_deref().and_then(|endpoint| url::Url::parse(endpoint).ok())
            .map_or_else(|| destination.to_owned(), |endpoint| format!("{destination} at {}", endpoint.authority()));
        format!("Your next message will send the context below to {recipient} using {model}. This context will leave this Mac. You can edit it before sending.")
    } else {
        format!("Your next message to {model} will include the context below. If the model is hosted, this context will leave this Mac. You can edit it before sending.")
    };
    alert.setInformativeText(&NSString::from_str(&message));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., 580., 315.));
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setHasVerticalScroller(true);
    let editor = NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(0., 0., 560., 315.));
    editor.setRichText(false);
    editor.setFont(Some(&NSFont::systemFontOfSize(13.)));
    editor.setVerticallyResizable(true);
    editor.setTextContainerInset(NSSize::new(10., 8.));
    editor.setAccessibilityLabel(Some(&NSString::from_str("Handoff context")));
    if let Some(container) = unsafe { editor.textContainer() } {
        container.setWidthTracksTextView(true);
    }
    editor.setString(&NSString::from_str(text));
    scroll.setDocumentView(Some(&editor));
    alert.setAccessoryView(Some(&scroll));
    alert.addButtonWithTitle(&NSString::from_str("Use This Model"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if let Some(path) = snapshot {
        alert.layout();
        let window = alert.window();
        if let Some(content) = window.contentView() {
            // A standalone capture lacks the backdrop AppKit composites behind an alert.
            let background = panel(
                mtm,
                content.bounds(),
                &NSColor::windowBackgroundColor(),
                0.,
                &content,
            );
            content.addSubview_positioned_relativeTo(
                &background,
                NSWindowOrderingMode::Below,
                None,
            );
        }
        window.orderFront(None);
        if !capture(&window, path) {
            eprintln!("Unable to capture the handoff review");
        }
        return None;
    }
    loop {
        if alert.runModal() != NSAlertFirstButtonReturn {
            return None;
        }
        let text = editor.string().to_string();
        if !text.trim().is_empty() && text.len() <= INPUT_LIMIT {
            return Some(text);
        }
        alert.setInformativeText(&NSString::from_str(&format!(
            "{message}\n\nKeep the context between 1 byte and 256 KiB."
        )));
    }
}
