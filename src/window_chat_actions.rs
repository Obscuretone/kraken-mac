use super::*;
use kraken::engine::CodexCatalogHandoff;
use objc2::Message;
use window_installations::LinkedChat;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(isize)]
enum ChatAction {
    Open,
    OpenOnOwner,
    Rename,
    Archive,
    Restore,
    Fork,
    Pin,
    Unpin,
    Compact,
    Continue,
    Delete,
    RetryWriteAccess,
    TakeOverWriteAccess,
    TakeOverOnMac,
    FinishTakeOver,
    MoveToRemote,
}

impl ChatAction {
    const ALL: [Self; 16] = [
        Self::Open,
        Self::OpenOnOwner,
        Self::Rename,
        Self::Archive,
        Self::Restore,
        Self::Fork,
        Self::Pin,
        Self::Unpin,
        Self::Compact,
        Self::Continue,
        Self::Delete,
        Self::RetryWriteAccess,
        Self::TakeOverWriteAccess,
        Self::TakeOverOnMac,
        Self::FinishTakeOver,
        Self::MoveToRemote,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Open => "Open Chat",
            Self::OpenOnOwner => "Open on Current Owner",
            Self::Rename => "Rename Chat…",
            Self::Archive => "Archive Chat",
            Self::Restore => "Restore from Archive",
            Self::Fork => "Fork Chat",
            Self::Pin => "Pin Chat",
            Self::Unpin => "Unpin Chat",
            Self::Compact => "Compact Chat Context",
            Self::Continue => "Continue with Another Provider…",
            Self::Delete => "Delete Chat…",
            Self::RetryWriteAccess => "Retry Write Access",
            Self::TakeOverWriteAccess => "Take Over Write Access…",
            Self::TakeOverOnMac => "Move to This Mac…",
            Self::FinishTakeOver => "Finish Take Over…",
            Self::MoveToRemote => "Move to Linked Installation…",
        }
    }
}

struct ChatTargetKey {
    id: String,
    workspace: PathBuf,
    archived: bool,
    linked: Option<LinkedChat>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ChatTargetKey]
    struct ChatActionContext;
);

struct Target<'a> {
    id: &'a str,
    title: &'a str,
    pinned: Option<bool>,
    active: bool,
    released: bool,
    moving: bool,
    archived: bool,
    linked: bool,
    other_workspace: bool,
}

impl State {
    pub(super) fn finish_linked_chat_change(&mut self, message: &str) {
        let Some(source) = self.linked_chat_change_source.take() else { return; };
        let source = MainThreadBound::new(source, self.views.window.mtm());
        let message = message.to_owned();
        DispatchQueue::main().exec_async(move || {
            if let Some(main) = MainThreadMarker::new()
                && let Some(controller) = source.get(main).load()
            {
                controller.update(|state| state.status(&message));
            }
        });
    }

    fn chat_action_row<'a>(&'a self, key: &'a ChatTargetKey) -> Option<&'a ThreadSummary> {
        if let Some(linked) = &key.linked {
            return Some(&linked.chat);
        }
        let rows = if key.workspace == self.projects.current() {
            self.current_project_threads()
        } else {
            self.all_project_chats.as_ref()?.project_rows(&key.workspace)
        };
        rows.iter().find(|thread| thread.id == key.id)
    }

    fn chat_action_target<'a>(&'a self, key: &'a ChatTargetKey) -> Option<Target<'a>> {
        if !self.connected || self.waiting || self.inspection_only() {
            return None;
        }
        let id = key.id.as_str();
        let saved = self.chat_action_row(key);
        let active = !key.archived
            && self.chat.workspace == key.workspace
            && !self.views.chat_surface.isHidden()
            && self.active_thread.as_deref() == Some(id)
            && self.chat.thread.as_deref() == Some(id);
        if !active && saved.is_none() {
            return None;
        }
        Some(Target {
            id,
            title: saved.map_or(&self.chat.title, |row| &row.title),
            pinned: saved.map(|row| row.pinned),
            active,
            released: saved.is_some_and(|row| row.codex_handoff == Some(CodexCatalogHandoff::Released))
                || (active && self.codex_writer == Some(CodexWriter::Released)),
            moving: saved.is_some_and(|row| row.codex_handoff == Some(CodexCatalogHandoff::PendingPublication)),
            archived: key.archived,
            linked: key.linked.is_some(),
            other_workspace: key.workspace != self.projects.current(),
        })
    }

    fn offers_chat_action(&self, target: &Target, action: ChatAction) -> bool {
        let claude = claude_store::is_thread(target.id);
        let codex = claude_store::is_uuid(target.id) && self.codex_down.is_none();
        if action == ChatAction::OpenOnOwner {
            return !target.archived && target.released
                && window_installations::current_chat_owner(self, target.id).is_some();
        }
        if target.linked && !matches!(action, ChatAction::Archive | ChatAction::Restore | ChatAction::Delete) {
            return false;
        }
        if target.other_workspace && !matches!(action,
            ChatAction::Open | ChatAction::Archive | ChatAction::Restore | ChatAction::Delete)
        {
            return false;
        }
        if action == ChatAction::MoveToRemote {
            return target.active && (claude || codex)
                && window_chat_takeover::can_move(self)
                && (self.codex_writer != Some(CodexWriter::Released) || window_chat_takeover::pending_move(self, target.id));
        }
        if matches!(action, ChatAction::TakeOverOnMac | ChatAction::FinishTakeOver) {
            return target.active && (claude || codex)
                && window_chat_takeover::available(self) && !self.chat_takeover_busy
                && match (&self.chat_takeover_pending, action) {
                    (Some(thread), ChatAction::FinishTakeOver) => thread == target.id,
                    (None, ChatAction::TakeOverOnMac) => self.codex_writer != Some(CodexWriter::Released),
                    _ => false,
                };
        }
        if target.active && self.codex_writer.is_some() {
            return codex && (action == ChatAction::RetryWriteAccess
                || action == ChatAction::TakeOverWriteAccess && self.codex_writer == Some(CodexWriter::Kraken));
        }
        let can_organize = !target.released && !target.moving && (codex || claude);
        let idle = !self.chat_statuses.running.contains(target.id);
        match action {
            ChatAction::Open => !target.active && !target.archived,
            ChatAction::Rename => codex && can_organize,
            ChatAction::Archive => can_organize && !target.archived && idle,
            ChatAction::Restore => can_organize && target.archived && idle,
            ChatAction::Fork => codex && target.active && idle,
            ChatAction::Pin => can_organize && !target.archived && target.pinned == Some(false),
            ChatAction::Unpin => can_organize && !target.archived && target.pinned == Some(true),
            ChatAction::Compact => target.active && idle && (claude || codex),
            ChatAction::Continue => {
                target.active && self.can_review_handoff() && self.handoff_model().is_some()
            }
            ChatAction::Delete => codex && can_organize && idle,
            ChatAction::OpenOnOwner | ChatAction::RetryWriteAccess | ChatAction::TakeOverWriteAccess
            | ChatAction::TakeOverOnMac | ChatAction::FinishTakeOver | ChatAction::MoveToRemote => false,
        }
    }

    fn chat_key(&self, id: &str) -> ChatTargetKey {
        ChatTargetKey {
            id: id.to_owned(),
            workspace: self.projects.current().to_owned(),
            archived: self.archived,
            linked: None,
        }
    }

    pub(super) fn compact_chat(&mut self, thread: Option<String>) -> bool {
        let Some(thread) = thread.filter(|id| {
            self.chat_action_target(&self.chat_key(id))
                .is_some_and(|target| self.offers_chat_action(&target, ChatAction::Compact))
        }) else {
            self.status("Open an idle chat to compact its context.");
            return false;
        };
        self.waiting = self.request(
            Action::CompactChat {
                thread,
                workspace: self.projects.current().to_owned(),
            },
            "Compacting chat context…",
        );
        self.waiting
    }

    pub(super) fn show_chat_action_button(&self) {
        let has_actions = self.sidebar_open.is_none() && self
            .active_thread
            .as_deref()
            .is_some_and(|id| {
                self.chat_action_target(&self.chat_key(id)).is_some_and(|target| {
                    target.active && ChatAction::ALL.into_iter().any(|action| self.offers_chat_action(&target, action))
                })
            });
        self.views.chat_actions.setHidden(!has_actions);
    }
}

impl Controller {
    #[cfg(debug_assertions)]
    pub(super) fn verify_open_on_owner_menu(&self, thread: &str) {
        let key = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().unwrap();
            state.chat_key(thread)
        };
        let menu = self.chat_menu(key).expect("source chat menu");
        assert!(menu.itemArray().iter().any(|item| item.tag() == ChatAction::OpenOnOwner as isize));
    }

    pub(super) fn header_chat_menu(&self) -> Option<Retained<NSMenu>> {
        let ivars = self.ivars().0.try_borrow().ok()?;
        let state = ivars.as_ref()?;
        let thread = state.active_thread.as_deref()?;
        let key = state.chat_key(thread);
        if !state.chat_action_target(&key)?.active { return None; }
        drop(ivars);
        self.chat_menu(key)
    }

    pub(super) fn row_chat_menu(&self, row: &NSButton) -> Option<Retained<NSMenu>> {
        self.chat_menu(self.row_chat_key(row.tag(), row.action()?)?)
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_chat_action_thread(item: &NSMenuItem) -> Option<String> {
        item.representedObject()?.downcast::<ChatActionContext>().ok().map(|context| context.ivars().id.clone())
    }

    fn row_chat_key(&self, tag: isize, action: Sel) -> Option<ChatTargetKey> {
        let ivars = self.ivars().0.try_borrow().ok()?;
        let state = ivars.as_ref()?;
        if action == sel!(showChat:) {
            return Some(state.chat_key(state.active_thread.as_deref()?));
        }
        let index = usize::try_from(tag).ok()?;
        if action == sel!(selectLinkedThread:) {
            let linked = state.views.threads.linked_chat(index)?;
            return Some(ChatTargetKey {
                id: linked.chat.id.clone(), workspace: linked.catalog.project.folder.clone(),
                archived: state.archived, linked: Some(linked),
            });
        }
        let (workspace, thread) = state.sidebar_thread(index)?;
        Some(ChatTargetKey {
            id: thread.id.clone(), workspace: workspace.to_owned(), archived: state.archived, linked: None,
        })
    }

    fn action_controller(&self, key: &ChatTargetKey) -> Option<Retained<Controller>> {
        let ivars = self.ivars().0.try_borrow().ok()?;
        let state = ivars.as_ref()?;
        if state.archived != key.archived || !state.connected || state.waiting {
            return None;
        }
        match &key.linked {
            Some(row) if state.all_project_chats.is_some() => window_installations::linked_chat_controller(&row.catalog),
            Some(_) => None,
            None => Some(self.retain()),
        }
    }

    fn chat_menu(&self, key: ChatTargetKey) -> Option<Retained<NSMenu>> {
        let owner = self.action_controller(&key)?;
        let ivars = owner.ivars().0.try_borrow().ok()?;
        let state = ivars.as_ref()?;
        let context: Retained<ChatActionContext> = unsafe {
            msg_send![super(ChatActionContext::alloc(self.mtm()).set_ivars(key)), init]
        };
        let target = state.chat_action_target(context.ivars())?;
        let menu = NSMenu::new(self.mtm());
        menu.setAutoenablesItems(false);
        for action in ChatAction::ALL {
            if !state.offers_chat_action(&target, action) {
                continue;
            }
            if action == ChatAction::Delete && menu.numberOfItems() > 0 {
                menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
            }
            let title = if action == ChatAction::MoveToRemote {
                if window_chat_takeover::pending_move(state, target.id) {
                    "Finish Move…".into()
                } else {
                    window_chat_takeover::single_remote_host()
                        .map_or_else(|| action.title().to_owned(), |host| format!("Move to {host}…"))
                }
            } else {
                action.title().to_owned()
            };
            let item = unsafe {
                menu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(&title),
                    Some(sel!(runChatAction:)),
                    &NSString::from_str(""),
                )
            };
            // Catalog refreshes can reorder rows while a menu is open.
            unsafe {
                item.setTarget(Some(self));
                item.setRepresentedObject(Some(&context));
            }
            item.setTag(action as isize);
        }
        (menu.numberOfItems() > 0).then_some(menu)
    }

    pub(super) fn perform_chat_action(&self, sender: &NSMenuItem) {
        let Some(action) = ChatAction::ALL.get(sender.tag() as usize).copied() else {
            return;
        };
        let Some(context) = sender
            .representedObject()
            .and_then(|object| object.downcast::<ChatActionContext>().ok())
        else {
            return;
        };
        let key = context.ivars();
        let id = &key.id;
        let Some(owner) = self.action_controller(key) else { return; };
        if action == ChatAction::OpenOnOwner {
            let released = self.ivars().0.borrow().as_ref().is_some_and(|state| {
                !state.archived && state.chat_action_target(key).is_some_and(|target| target.released)
            });
            if released {
                window_installations::open_on_current_owner(self, id);
            }
            return;
        }
        if action == ChatAction::Open {
            let ivars = owner.ivars().0.borrow();
            let Some(state) = ivars.as_ref() else { return; };
            let Some(target) = state.chat_action_target(key) else { return; };
            if !state.offers_chat_action(&target, action) {
                return;
            }
            let target = if let Some(row) = &key.linked {
                Some(window_chat_loading::SidebarTarget::Linked(row.clone()))
            } else {
                state.chat_action_row(key).map(|row| {
                    window_chat_loading::SidebarTarget::Saved(key.workspace.clone(), row.clone(), false)
                })
            };
            drop(ivars);
            if let Some(target) = target {
                self.queue_sidebar_chat(target);
            }
            return;
        }
        let title = {
            let ivars = owner.ivars().0.borrow();
            let Some(state) = ivars.as_ref() else { return };
            let Some(target) = state.chat_action_target(key) else {
                return;
            };
            if !state.offers_chat_action(&target, action) {
                return;
            }
            target.title.to_owned()
        };
        if action == ChatAction::Continue {
            self.review_handoff(None, None);
            return;
        }
        if matches!(action, ChatAction::TakeOverOnMac | ChatAction::FinishTakeOver) {
            window_chat_takeover::start(self, id.clone(), title);
            return;
        }
        if action == ChatAction::MoveToRemote {
            window_chat_takeover::start_move(self, id.clone(), title, false);
            return;
        }
        let change = match action {
            ChatAction::Rename => {
                let Some(name) = prompt(self.mtm(), "Rename Chat", &title) else {
                    return;
                };
                Some(ThreadChange::Rename(name))
            }
            ChatAction::Archive => Some(ThreadChange::Archive),
            ChatAction::Restore => Some(ThreadChange::Restore),
            ChatAction::Fork => Some(ThreadChange::Fork),
            ChatAction::Pin => Some(ThreadChange::Pin(true)),
            ChatAction::Unpin => Some(ThreadChange::Pin(false)),
            ChatAction::Delete => {
                if !confirm_delete(self.mtm(), &title) {
                    return;
                }
                Some(ThreadChange::Delete)
            }
            ChatAction::Open | ChatAction::Compact | ChatAction::RetryWriteAccess => None,
            ChatAction::TakeOverWriteAccess => {
                if !confirm_writer_handoff(self.mtm(), &title) {
                    return;
                }
                None
            }
            ChatAction::OpenOnOwner | ChatAction::Continue | ChatAction::TakeOverOnMac
            | ChatAction::FinishTakeOver | ChatAction::MoveToRemote => unreachable!(),
        };
        let Some(owner) = self.action_controller(key) else { return; };
        owner.update(|state| {
            if action == ChatAction::Compact {
                state.compact_chat(Some(id.clone()));
                return;
            }
            let Some(target) = state.chat_action_target(key) else {
                return;
            };
            if !state.offers_chat_action(&target, action) {
                return;
            }
            if action == ChatAction::RetryWriteAccess {
                state.waiting = state.request(Action::Resume(id.clone()), "Checking write access…");
            } else if action == ChatAction::TakeOverWriteAccess {
                state.waiting = state.request(Action::TakeOverCodexWriter {
                    thread: id.clone(), workspace: key.workspace.clone(),
                }, "Requesting write access…");
            } else if let Some(change) = change {
                state.waiting = state.request(
                    Action::ChangeThread { id: id.clone(), workspace: key.workspace.clone(), change },
                    "Updating chat…",
                );
                if key.linked.is_some() && state.waiting {
                    state.linked_chat_change_source = Some(objc2::rc::Weak::new(self));
                }
            }
        });
    }
}
