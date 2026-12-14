//! Shared chat navigation and execution installation selection.

use super::*;
use kraken::engine::CodexCatalogHandoff;
use crate::projects::{Project, RemoteProject};
use objc2::Message;
use std::collections::{BTreeMap, HashSet};

/// Where a picker entry runs.
#[derive(Clone)]
enum Location {
    Mac,
    Saved(RemoteProject),
    /// The current remote window when it was opened outside the saved list.
    Here,
}

type LocationKey = (String, PathBuf);
type ConnectionReady = Box<dyn FnOnce(Result<Retained<Controller>, String>)>;

thread_local! {
    static CONNECTING: RefCell<BTreeMap<LocationKey, Vec<ConnectionReady>>> = const { RefCell::new(BTreeMap::new()) };
    static NEW_CHAT_DESTINATION: RefCell<Option<Location>> = const { RefCell::new(None) };
    static CHAT_OWNER_REFRESH_QUEUED: Cell<bool> = const { Cell::new(false) };
}

fn here(state: &State) -> Option<(String, PathBuf)> {
    state.owner_link.as_ref().map(|link| (link.installation_id().to_owned(), state.projects.current().to_owned()))
}

fn key(location: &Location, state: &State) -> Option<(String, PathBuf)> {
    match location {
        Location::Mac => None,
        Location::Saved(project) => Some((project.installation_id.clone(), project.workspace.clone())),
        Location::Here => here(state),
    }
}

fn entries(state: &State) -> Vec<(String, Location)> {
    let mut entries = vec![("This Mac".to_owned(), Location::Mac)];
    for project in &state.run_locations {
        let mut title = project.host.clone();
        if title == "This Mac" || state.run_locations.iter().any(|other| other != project && other.host == project.host) {
            title = format!("{} · {}", title, project.workspace.display());
            if state.run_locations.iter().any(|other| other != project && other.host == project.host && other.workspace == project.workspace) {
                title = format!("{} · {}", title, project.installation_id);
            }
        }
        entries.push((title, Location::Saved(project.clone())));
    }
    let current = here(state);
    if current.is_some() && !entries.iter().any(|(_, location)| key(location, state) == current) {
        entries.push((state.projects.remote_host().unwrap_or_default().to_owned(), Location::Here));
    }
    entries
}

fn find(location: &Option<(String, PathBuf)>) -> Option<Retained<Controller>> {
    INSTALLATIONS.with_borrow(|open| {
        open.iter().find(|installation| installation.location == *location)
            .map(|installation| installation.controller.clone())
    })
}

pub(super) struct CurrentChatOwner {
    controller: Retained<Controller>,
    workspace: PathBuf,
    chat: ThreadSummary,
    pub(super) name: String,
}

pub(super) struct PendingOwnerOpen {
    source: objc2::rc::Weak<Controller>,
    request: u64,
    source_chat: u64,
    source_schedule_hidden: bool,
    target_chat: u64,
    thread: String,
    moved_draft: Option<String>,
    sidebar: bool,
}

pub(super) struct EmbeddedChat {
    owner: objc2::rc::Weak<Controller>,
}

impl EmbeddedChat {
    pub(super) fn selection(&self) -> Option<(PathBuf, String, u64, String)> {
        let owner = self.owner.load()?;
        let ivars = owner.ivars().0.try_borrow().ok()?;
        let state = ivars.as_ref()?;
        Some((
            state.owner_link.as_ref()?.socket().to_owned(),
            state.chat.thread.clone()?,
            state.chat.id,
            state.projects.remote_host()?.to_owned(),
        ))
    }
}

#[derive(Clone)]
pub(super) struct LinkedCatalog {
    installation: String,
    pub(super) project: Project,
    pub(super) host: String,
    pub(super) socket: PathBuf,
    revision: u64,
}

impl LinkedCatalog {
    pub(super) fn same_revision(&self, other: &Self) -> bool {
        self.socket == other.socket && self.revision == other.revision
    }

    pub(super) fn page(&self, query: ThreadQuery) -> Result<crate::engine::ThreadPage, String> {
        use kraken::desktop_bridge::{Operation, Reply, call};
        let unavailable = || format!("Could not read chats from {}.", self.host);
        let Reply::Hello { engine } = call(&self.socket, Operation::OwnerHello {
            workspace: self.project.folder.clone(),
        }).map_err(|_| unavailable())? else { return Err(unavailable()); };
        match call(&self.socket, Operation::Catalog { engine, query }) {
            Ok(Reply::Catalog { page }) => Ok(page),
            _ => Err(unavailable()),
        }
    }
}

#[derive(Clone)]
pub(super) struct LinkedChat {
    pub(super) catalog: LinkedCatalog,
    pub(super) chat: ThreadSummary,
}

fn on_owner(chat: &ThreadSummary) -> bool {
    !matches!(chat.codex_handoff, Some(CodexCatalogHandoff::Released | CodexCatalogHandoff::PendingPublication))
}

pub(super) fn linked_catalogs(source: &State) -> Vec<LinkedCatalog> {
    installation_controllers().into_iter().filter_map(|controller| {
        let ivars = controller.ivars().0.try_borrow().ok()?;
        let state = ivars.as_ref()?;
        let link = state.owner_link.as_ref()?;
        if std::ptr::eq(source, state) || !state.connected || state.inspection_only() {
            return None;
        }
        let project = state.projects.entries().iter().find(|project| project.folder == state.projects.current())?;
        Some(LinkedCatalog {
            installation: link.installation_id().to_owned(),
            project: project.clone(),
            host: state.projects.remote_host().unwrap_or("Linked installation").to_owned(),
            socket: link.socket().to_owned(),
            revision: state.linked_catalog_revision,
        })
    }).collect()
}

pub(super) fn linked_chats(source: &State, all: &AllProjectChats) -> Vec<LinkedChat> {
    let local: HashSet<_> = all.rows().map(|(_, row)| row.id.as_str())
        .chain((!source.archived).then_some(source.chat.thread.as_deref()).flatten()).collect();
    let mut linked = BTreeMap::new();
    for (catalog, chat) in all.linked_rows() {
        if on_owner(chat) && !local.contains(chat.id.as_str()) {
            // Two available catalogs claiming the same chat are insufficient to pick an owner.
            linked.entry(chat.id.as_str()).and_modify(|entry| *entry = None)
                .or_insert_with(|| Some(LinkedChat { catalog: catalog.clone(), chat: chat.clone() }));
        }
    }
    linked.into_values().flatten().collect()
}

pub(super) fn current_chat_owner(source: &State, thread: &str) -> Option<CurrentChatOwner> {
    let mut candidates = installation_controllers().into_iter().filter_map(|controller| {
        let (workspace, chat, name) = {
            let ivars = controller.ivars().0.try_borrow().ok()?;
            let state = ivars.as_ref()?;
            if std::ptr::eq(state, source) || !state.connected || state.archived || state.inspection_only() {
                return None;
            }
            let local = |row: &&ThreadSummary| row.id == thread && row.codex_handoff == Some(CodexCatalogHandoff::Local);
            let shared = source.all_project_chats.as_ref().into_iter().flat_map(AllProjectChats::linked_rows)
                .filter(|(catalog, _)| state.owner_link.as_ref().is_some_and(|link| {
                    catalog.socket == link.socket() && catalog.revision == state.linked_catalog_revision
                })).map(|(_, row)| row);
            let chat = state.current_project_threads().iter().chain(shared).find(local)?;
            (
                state.projects.current().to_owned(),
                chat.clone(),
                state.projects.remote_host().unwrap_or("This Mac").to_owned(),
            )
        };
        Some(CurrentChatOwner { controller, workspace, chat, name })
    });
    let owner = candidates.next()?;
    candidates.next().is_none().then_some(owner)
}

pub(super) fn open_on_current_owner(source: &Controller, thread: &str) {
    let owner = source.ivars().0.borrow().as_ref().and_then(|state| current_chat_owner(state, thread));
    open_owner_chat(source, thread, owner, None, false);
}

pub(super) fn linked_chat_controller(catalog: &LinkedCatalog) -> Option<Retained<Controller>> {
    let controller = find(&Some((catalog.installation.clone(), catalog.project.folder.clone())))?;
    let ivars = controller.ivars().0.try_borrow().ok()?;
    let state = ivars.as_ref()?;
    if !state.connected || state.inspection_only() || state.linked_catalog_revision != catalog.revision
        || state.owner_link.as_ref()?.socket() != catalog.socket
    {
        return None;
    }
    drop(ivars);
    Some(controller)
}

pub(super) fn open_sidebar_chat(source: &Controller, target: window_chat_loading::SidebarTarget) {
    use window_chat_loading::SidebarTarget;
    let (owner, thread, unavailable) = match target {
        SidebarTarget::Saved(_, chat, _) => {
            let owner = source.ivars().0.borrow().as_ref().and_then(|state| current_chat_owner(state, &chat.id));
            (owner, chat.id, "Kraken can’t find a connected installation that owns this chat.".into())
        }
        SidebarTarget::Linked(row) => {
            let workspace = row.catalog.project.folder;
            let host = row.catalog.host;
            let owner = find(&Some((row.catalog.installation, workspace.clone()))).map(|controller| {
                CurrentChatOwner { controller, workspace, chat: row.chat.clone(), name: host.clone() }
            });
            (owner, row.chat.id, format!("Kraken is disconnected from {host}. Reconnect and retry."))
        }
    };
    if owner.is_some() {
        open_owner_chat(source, &thread, owner, None, true);
    } else {
        source.update(|state| state.sidebar_open_failed(&unavailable));
    }
}

pub(super) fn open_moved_chat(source: &Controller, destination: &Controller, workspace: PathBuf,
    thread: String, title: String, draft: String,
) {
    let owner = destination.ivars().0.borrow().as_ref()
        .filter(|state| state.projects.current() == workspace && !state.inspection_only())
        .map(|state| CurrentChatOwner {
            controller: destination.retain(),
            workspace,
            chat: ThreadSummary {
                id: thread.clone(), title, pinned: false, updated_at: None,
                codex_handoff: Some(CodexCatalogHandoff::Local),
            },
            name: state.projects.remote_host().unwrap_or("the linked installation").to_owned(),
        });
    if let Some(owner) = owner {
        follow_moved_chat(source, owner, draft, Instant::now() + Duration::from_secs(5));
    } else {
        open_owner_chat(source, &thread, None, Some(draft), false);
    }
}

fn follow_moved_chat(source: &Controller, owner: CurrentChatOwner, draft: String, deadline: Instant) {
    let busy = owner.controller.ivars().0.borrow().as_ref()
        .is_some_and(|state| !state.connected || state.waiting || state.pending_owner_open.is_some());
    if !busy || Instant::now() >= deadline {
        let thread = owner.chat.id.clone();
        open_owner_chat(source, &thread, Some(owner), Some(draft), false);
        return;
    }
    // Publication can trigger a catalog refresh on the destination before it
    // can open the chat. Let that finish without switching a different view.
    let Some(position) = source.ivars().0.borrow().as_ref().map(|state| {
        (state.chat.id, state.owner_open_request, state.views.schedule_pane.view.isHidden())
    }) else { return; };
    let work = MainThreadBound::new((objc2::rc::Weak::new(source), owner), source.mtm());
    let delay = dispatch2::DispatchTime::try_from(Duration::from_millis(150)).expect("follow delay");
    DispatchQueue::main().after(delay, move || {
        let (source, owner) = work.into_inner(MainThreadMarker::new().expect("main dispatch queue"));
        let Some(source) = source.load() else { return; };
        let same_view = source.ivars().0.borrow().as_ref().is_some_and(|state| {
            state.chat.id == position.0 && state.owner_open_request == position.1
                && state.views.schedule_pane.view.isHidden() == position.2
                && state.presentation_window().isVisible()
        });
        if same_view {
            follow_moved_chat(&source, owner, draft, deadline);
        }
    }).expect("follow the moved chat");
}

fn open_owner_chat(source: &Controller, thread: &str, owner: Option<CurrentChatOwner>, moved_draft: Option<String>, sidebar: bool) {
    let Some(CurrentChatOwner { controller, workspace, chat, name }) = owner else {
        source.update(|state| state.status(if moved_draft.is_some() {
            "Chat moved. Its current installation is unavailable."
        } else { "The chat’s current installation is unavailable." }));
        return;
    };
    {
        let ivars = controller.ivars().0.borrow();
        let Some(state) = ivars.as_ref() else { return; };
        if !sidebar && state.pending_owner_open.as_ref().is_some_and(|open| open.thread == thread) {
            return;
        }
        if sidebar && (!state.connected || state.inspection_only() || state.waiting || state.pending_owner_open.is_some()) {
            let reason = if !state.connected {
                format!("Kraken is disconnected from {name}. Reconnect and retry.")
            } else if state.inspection_only() {
                format!("{name} requires inspection or a reviewed Git change before opening chats.")
            } else {
                format!("{name} is finishing another request. Try again in a moment.")
            };
            source.update(|state| state.sidebar_open_failed(&reason));
            return;
        }
        if !state.connected || state.waiting || state.pending_owner_open.is_some() {
            source.update(|state| state.status(if moved_draft.is_some() {
                "Chat moved. Its current installation is busy or unavailable."
            } else { "The chat’s current installation is busy or unavailable." }));
            return;
        }
    }
    let mut origin = None;
    source.update(|state| {
        state.owner_open_request += 1;
        state.status(&if moved_draft.is_some() {
            format!("Chat moved. Opening on {name}…")
        } else { format!("Opening chat on {name}…") });
        origin = Some((state.owner_open_request, state.chat.id, state.views.schedule_pane.view.isHidden()));
    });
    let Some((request, source_chat, source_schedule_hidden)) = origin else { return; };
    let mut failure = None;
    controller.update(|state| {
        let target = state.continuations.head(&workspace, thread).to_owned();
        let attached = state.active_thread.as_deref() == Some(&target)
            && state.history_origin.as_deref() == Some(&target) && state.chat.workspace == workspace;
        state.show_scheduled(false);
        let opened = state.open_chat_in(workspace, chat);
        // A previously open copy might still reflect the destination's old write fence.
        if attached && moved_draft.is_some() {
            state.waiting = state.request(Action::Resume(target.clone()), "Resuming the moved chat…");
        }
        let ready = attached && moved_draft.is_none();
        if opened && state.chat.thread.as_deref() == Some(&target) && (ready || state.waiting) {
            state.pending_owner_open = Some(PendingOwnerOpen {
                source: objc2::rc::Weak::new(source), request, source_chat, source_schedule_hidden,
                target_chat: state.chat.id, thread: target.clone(), moved_draft: moved_draft.clone(),
                sidebar,
            });
            if ready {
                finish_owner_open(state, &controller, Ok(&target));
            }
        } else {
            failure = Some(state.status_text.borrow().clone());
        }
    });
    if let Some(reason) = failure {
        if sidebar {
            source.update(|state| state.sidebar_open_failed(&reason));
            return;
        }
        owner_open_failed(source, moved_draft.is_some());
    }
}

fn owner_open_failed(source: &Controller, moved: bool) {
    source.update(|state| state.status(if moved {
        "Chat moved. Could not open it on its current installation."
    } else { "Could not open the chat on its current installation." }));
}

pub(super) fn finish_owner_open(state: &mut State, controller: &Controller, attached: Result<&str, &str>) {
    let Some(pending) = state.pending_owner_open.as_ref() else { return; };
    let attached = if state.chat.id != pending.target_chat {
        Err("The current installation switched chats before this one opened. Try again.")
    } else {
        attached
    };
    if attached.is_ok_and(|thread| thread != pending.thread) {
        return;
    }
    let pending = state.pending_owner_open.take().unwrap();
    let failure = attached.err().map(str::to_owned);
    let destination = objc2::rc::Weak::new(controller);
    let result = MainThreadBound::new((pending, destination), controller.mtm());
    DispatchQueue::main().exec_async(move || {
        let main = MainThreadMarker::new().expect("main dispatch queue");
        let (pending, destination) = result.into_inner(main);
        let Some(source) = pending.source.load() else { return; };
        let relevant = source.ivars().0.borrow().as_ref().is_some_and(|state| {
            state.owner_open_request == pending.request && state.chat.id == pending.source_chat
                && state.views.schedule_pane.view.isHidden() == pending.source_schedule_hidden
                && state.presentation_window().isVisible()
        });
        if !relevant { return; }
        if source.ivars().0.borrow().as_ref().is_some_and(|state| state.presentation_window().attachedSheet().is_some()) {
            if pending.sidebar {
                source.update(|state| state.sidebar_open_failed("Close the open dialog, then retry."));
            }
            return;
        }
        let moved = pending.moved_draft.is_some();
        if failure.is_none() && let Some(destination) = destination.load() {
            let still_open = destination.ivars().0.borrow().as_ref().is_some_and(|state| {
                state.connected && state.chat.id == pending.target_chat
                    && state.active_thread.as_deref() == Some(&pending.thread)
            });
            if still_open {
                if let Some(text) = pending.moved_draft {
                    let mut saved = false;
                    destination.update(|state| {
                        // A draft already parked on the destination still belongs to the user.
                        let editor = state.editor_prompt();
                        if editor.text.is_empty() || editor.text == text {
                            state.views.input.setString(&NSString::from_str(&text));
                            state.chat.draft.text.clone_from(&text);
                            saved = state.chats_file.is_some() && state.write_workspace_selection().is_ok();
                        }
                    });
                    if saved {
                        source.update(|state| {
                            if state.editor_prompt().text == text {
                                state.views.input.setString(&NSString::from_str(""));
                                state.persist_selection();
                            }
                        });
                    }
                }
                if pending.sidebar {
                    source.update(State::cancel_sidebar_open);
                }
                let host = host_for(&source).unwrap_or_else(|| source.clone());
                if !embed_linked_chat(&host, &destination, moved) {
                    show_installation(&source, &destination);
                }
                return;
            }
        }
        if pending.sidebar {
            source.update(|state| state.sidebar_open_failed(failure.as_deref()
                .unwrap_or("The chat closed on its current installation. Try again.")));
        } else {
            owner_open_failed(&source, moved);
        }
    });
}

fn embed_linked_chat(source: &Controller, owner: &Controller, keep_project_sidebar: bool) -> bool {
    let Some((window, workspace)) = source.ivars().0.borrow().as_ref()
        .filter(|state| state.owner_link.is_none() && (keep_project_sidebar || state.all_project_chats.is_some()))
        .map(|state| (state.views.window.clone(), state.views.workspace_surface.clone())) else { return false; };
    let Some(chat) = owner.ivars().0.borrow().as_ref()
        .filter(|state| state.owner_link.is_some() && state.presentation_window().attachedSheet().is_none())
        .map(|state| state.views.chat_surface.clone()) else { return false; };
    if chat.window().as_ref() != Some(&window) {
        dismiss_embedded_chat(source);
        source.update(|state| {
            state.embedded_chat = Some(EmbeddedChat { owner: objc2::rc::Weak::new(owner) });
            state.show_scheduled(false);
        });
        chat.removeFromSuperview();
        workspace.addSubview(&chat);
        chat.setFrame(workspace.bounds());
        if let Some(menu) = NSApplication::sharedApplication(source.mtm()).mainMenu() {
            retarget(&menu, source, owner, false);
        }
    }
    owner.update(|state| {
        state.show_scheduled(false);
        state.views.composer_layout.update(state.views.chat_surface.bounds().size.width);
        state.show_chat_header();
        window.makeFirstResponder(Some(&state.views.input));
    });
    source.update(|state| state.show_threads());
    owner.schedule_interaction_tick();
    true
}

pub(super) fn dismiss_embedded_chat(source: &Controller) {
    let embedded = source.ivars().0.borrow_mut().as_mut().and_then(|state| state.embedded_chat.take());
    let Some(embedded) = embedded else { return; };
    if let Some(owner) = embedded.owner.load() {
        owner.update(|state| {
            state.views.chat_surface.removeFromSuperview();
            state.views.workspace_surface.addSubview(&state.views.chat_surface);
            state.views.chat_surface.setFrame(state.views.workspace_surface.bounds());
            state.show_chat_header();
        });
        if let Some(menu) = NSApplication::sharedApplication(source.mtm()).mainMenu() {
            retarget(&menu, &owner, source, true);
        }
    }
    source.update(|state| {
        state.owner_open_request += 1;
        state.show_scheduled(false);
        state.show_chat_header();
        state.views.window.makeFirstResponder(Some(&state.views.input));
    });
    source.schedule_interaction_tick();
}

pub(super) fn host_for(owner: &Controller) -> Option<Retained<Controller>> {
    let host = find(&None)?;
    let matches = host.ivars().0.try_borrow().ok()?.as_ref()?.embedded_chat.as_ref()?.owner.load()
        .is_some_and(|attached| std::ptr::eq(&*attached, owner));
    matches.then_some(host)
}

pub(super) fn refresh_chat_owners() {
    if CHAT_OWNER_REFRESH_QUEUED.with(|queued| queued.replace(true)) {
        return;
    }
    // Wait until the poll batch has released the updated installation's state.
    DispatchQueue::main().exec_async(|| {
        CHAT_OWNER_REFRESH_QUEUED.with(|queued| queued.set(false));
        for controller in installation_controllers() {
            if let Ok(mut ivars) = controller.ivars().0.try_borrow_mut()
                && let Some(state) = ivars.as_mut()
                && state.views.window.isVisible()
            {
                state.request_project_chat_pages();
                state.show_threads();
            }
        }
    });
}

/// Saved remote workspaces from this Mac's project list, for a window that is not this Mac's.
pub(super) fn saved_locations() -> Vec<RemoteProject> {
    find(&None).and_then(|mac| {
        mac.ivars().0.try_borrow().ok()?.as_ref()?.projects.remote_projects().ok()
    }).unwrap_or_default()
}

/// Reloads every window's picker list after this Mac's saved workspaces change.
pub(super) fn refresh_locations() {
    let saved = saved_locations();
    for controller in installation_controllers() {
        controller.update(|state| {
            state.run_locations = if state.projects.remote_host().is_none() {
                state.projects.remote_projects().unwrap_or_default()
            } else {
                saved.clone()
            };
        });
    }
}

/// Refreshes the picker's entries and availability marks for `state`'s window.
/// shortcut: another installation's mark updates on this window's next refresh, not the moment it changes.
pub(super) fn show(state: &State) {
    let current = here(state);
    let saved = saved_chat(state).is_some();
    let blank = state.chat.thread.is_none();
    let preferred = if saved || blank {
        current.clone()
    } else {
        NEW_CHAT_DESTINATION.with_borrow(|selected| selected.as_ref().map(|location| key(location, state))).unwrap_or_else(|| current.clone())
    };
    let entries = entries(state);
    let marks: Vec<Option<bool>> = entries.iter().map(|(_, location)| {
        let location = key(location, state);
        if location == current {
            return Some(state.connected);
        }
        find(&location).and_then(|controller| {
            controller.ivars().0.try_borrow().ok()?.as_ref().map(|other| other.connected)
        })
    }).collect();
    let signature = entries.iter().zip(&marks)
        .map(|((title, location), mark)| format!("{title}:{mark:?}:{}", key(location, state) == preferred))
        .collect::<Vec<_>>().join("|");
    let signature = format!("{saved}:{blank}:{signature}");
    if *state.run_location_signature.borrow() == signature {
        return;
    }
    let popup = &state.views.run_location;
    popup.setToolTip(Some(&NSString::from_str(if saved { "Execution machine for this chat" } else { "Execution machine for the new chat" })));
    popup.removeAllItems();
    let Some(menu) = popup.menu() else { return };
    let mut selected = 0;
    for (index, ((title, location), mark)) in entries.iter().zip(&marks).enumerate() {
        let (dot, color, status) = match mark {
            Some(true) => ("●", NSColor::systemGreenColor(), "connected"),
            Some(false) => ("●", NSColor::systemRedColor(), "disconnected"),
            None => ("○", NSColor::secondaryLabelColor(), "not connected"),
        };
        popup.addItemWithTitle(&NSString::from_str(title));
        let Some(item) = popup.lastItem() else { continue };
        item.setTag(index as isize);
        let text = NSString::from_str(&format!("{dot} {title}"));
        let styled = NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &text);
        // AppKit attribute ranges are UTF-16; the dot is one unit.
        unsafe {
            styled.addAttribute_value_range(NSFontAttributeName, &NSFont::systemFontOfSize(12.), NSRange::new(0, text.length()));
            styled.addAttribute_value_range(NSForegroundColorAttributeName, &color, NSRange::new(0, 1));
        }
        item.setAttributedTitle(Some(&styled));
        item.setToolTip(Some(&NSString::from_str(&format!("{title} · {status}"))));
        if key(location, state) == preferred {
            selected = index;
        }
    }
    menu.addItem(&NSMenuItem::separatorItem(state.views.window.mtm()));
    popup.addItemWithTitle(&NSString::from_str("Link Installation…"));
    if let Some(item) = popup.lastItem() {
        item.setTag(-1);
    }
    popup.selectItemWithTag(selected as isize);
    *state.run_location_signature.borrow_mut() = signature;
}

/// Handles a pick from the "Runs on" popup.
pub(super) fn select(controller: &Controller) {
    select_with_review(controller, None);
}

fn saved_chat(state: &State) -> Option<&str> {
    state.chat.thread.as_deref().filter(|thread| claude_store::is_uuid(thread) || claude_store::is_thread(thread))
}

fn select_with_review(controller: &Controller, review: Option<PathBuf>) {
    let (choice, moving, new_location) = {
        let ivars = controller.ivars().0.borrow();
        let Some(state) = ivars.as_ref() else { return };
        let popup = &state.views.run_location;
        let tag = popup.selectedItem().map_or(0, |item| item.tag());
        state.run_location_signature.borrow_mut().clear();
        let choice = if tag < 0 {
            None
        } else {
            entries(state).into_iter().nth(tag as usize).map(|(_, location)| location)
        };
        let change = choice.as_ref().is_some_and(|location| key(location, state) != here(state));
        let moving = saved_chat(state).map(|thread| {
            (change, thread.to_owned(), state.chat.title.clone(), state.chat.id, state.owner_open_request, state.owner_link.is_some())
        });
        (choice, moving, change && state.chat.thread.is_none())
    };
    if let (Some(choice), Some((change, thread, title, chat, navigation, remote))) = (&choice, moving) {
        controller.update(|_| {});
        if !change { return; }
        match choice {
            Location::Mac if remote => window_chat_takeover::start(controller, thread, title),
            Location::Saved(project) if !remote => {
                let source = objc2::rc::Weak::new(controller);
                let destination = (project.installation_id.clone(), project.workspace.clone());
                controller.update(|state| state.status(&format!("Connecting to {}…", project.host)));
                connect_workspace(controller, project.clone(), Box::new(move |result| {
                    let Some(controller) = source.load() else { return };
                    if !controller.ivars().0.borrow().as_ref().is_some_and(|state| {
                        state.chat.id == chat && state.owner_open_request == navigation
                    }) { return; }
                    match result {
                        Ok(_) => window_chat_takeover::move_to(&controller, thread, title, destination, review),
                        Err(error) => controller.update(|state| state.status(&error)),
                    }
                }));
            }
            _ => controller.update(|state| state.status("Move this chat to This Mac first.")),
        }
        return;
    }
    match choice {
        None => {
            let mac = find(&None).unwrap_or_else(|| controller.retain());
            mac.choose_remote_project(true, |controller, project| {
                NEW_CHAT_DESTINATION.with_borrow_mut(|selected| *selected = Some(Location::Saved(project.clone())));
                if !controller.ivars().0.borrow().as_ref().is_some_and(|state| state.demo) {
                    controller.update(|state| {
                        if state.all_project_chats.is_none() && state.owner_link.is_none() {
                            state.views.chat_scope.selectItemAtIndex(1);
                            state.all_project_chats = Some(AllProjectChats::new(state.projects.entries()));
                            state.reload();
                        }
                    });
                    connect_saved_workspaces(controller);
                }
                controller.update(|state| state.status("Installation linked. Configuration stays separate."));
            });
        }
        Some(Location::Here) => NEW_CHAT_DESTINATION.with_borrow_mut(|selected| *selected = None),
        Some(location) => NEW_CHAT_DESTINATION.with_borrow_mut(|selected| *selected = Some(location)),
    }
    controller.update(|_| {});
    if new_location {
        new_chat(controller);
    }
}

pub(super) fn new_chat(from: &Controller) {
    let preferred = NEW_CHAT_DESTINATION.with_borrow(Clone::clone);
    let usable = from.ivars().0.borrow().as_ref().is_some_and(|state| state.views.new.isEnabled());
    if !usable { return; }
    match preferred {
        Some(Location::Mac) => match find(&None) {
            Some(mac) => { show_installation(from, &mac); start_chat(&mac); }
            None => from.update(|state| state.status("Open Kraken from the Dock to run chats on this Mac.")),
        },
        Some(Location::Saved(project)) => open_workspace(from, project, true),
        _ => {
            dismiss_embedded_chat(from);
            start_chat(from);
        }
    }
}

fn start_chat(controller: &Controller) {
    controller.update(|state| {
        state.show_scheduled(false);
        state.new_chat(state.projects.current().to_owned());
        state.views.window.makeFirstResponder(Some(&state.views.input));
    });
}

/// Shows `project`'s installation in `from`'s place, connecting to it first if needed.
pub(super) fn open(from: &Controller, project: RemoteProject) {
    open_workspace(from, project, false);
}

fn open_workspace(from: &Controller, project: RemoteProject, new_chat: bool) {
    let source = objc2::rc::Weak::new(from);
    let name = project.host.clone();
    let position = from.ivars().0.borrow().as_ref().map(|state| (state.chat.id, state.owner_open_request));
    connect_workspace(from, project, Box::new(move |result| {
        let Some(from) = source.load() else { return };
        if !from.ivars().0.borrow().as_ref().is_some_and(|state| {
            position == Some((state.chat.id, state.owner_open_request)) && state.presentation_window().isVisible()
        }) { return; }
        match result {
            Ok(opened) => {
                if new_chat && !opened.ivars().0.borrow().as_ref().is_some_and(|state| {
                    state.connected || state.waiting && !state.owner_reconnecting
                }) {
                    from.update(|state| state.status(&format!("Destination offline · {name}")));
                    return;
                }
                if new_chat {
                    start_chat(&opened);
                    let host = host_for(&from).unwrap_or_else(|| from.clone());
                    if !std::ptr::eq(&*host, &*opened) && embed_linked_chat(&host, &opened, true) {
                        return;
                    }
                }
                show_installation(&from, &opened);
            }
            Err(error) => from.update(|state| state.status(&error)),
        }
    }));
}

pub(super) fn connect_saved_workspaces(from: &Controller) {
    let projects = from.ivars().0.borrow().as_ref().map(|state| state.run_locations.clone()).unwrap_or_default();
    for project in projects {
        connect_workspace(from, project, Box::new(|_| {}));
    }
}

fn connect_workspace(from: &Controller, project: RemoteProject, ready: ConnectionReady) {
    let location = (project.installation_id.clone(), project.workspace.clone());
    if let Some(open) = find(&Some(location.clone())) {
        ready(Ok(open));
        return;
    }
    let first = CONNECTING.with_borrow_mut(|connections| {
        let waiting = connections.entry(location.clone()).or_default();
        waiting.push(ready);
        waiting.len() == 1
    });
    if !first { return; }
    let Some(frame) = from.ivars().0.borrow().as_ref().map(|state| state.views.window.frame()) else {
        complete_connection(&location, Err("The Kraken window closed.".into()));
        return;
    };
    std::thread::spawn(move || {
        let host = project.host.clone();
        let connected = (|| -> std::io::Result<_> {
            let settings = crate::remote_settings_path(&project);
            let lock = settings.as_deref().map(crate::lock_remote_viewer).transpose()?;
            let link = kraken::owner_link::Link::connect(&project.config, project.copied_workspace())?;
            if link.installation_id() != project.installation_id {
                return Err(std::io::Error::other("The pairing file now points to another installation. Link it from the picker."));
            }
            let engine = Engine::attach_remote_owner(link.socket().to_owned(), project.workspace.clone())?;
            let projects = ProjectBook::open_remote(settings, project.workspace, project.host.clone())?;
            Ok((link, engine, projects, lock))
        })();
        DispatchQueue::main().exec_async(move || {
            let connected = connected.map_err(|error| format!("Could not connect to {host}: {error}"));
            let result = connected.and_then(|(link, engine, projects, lock)| {
                open_installation(engine, projects, Vec::new(), None, Some(link), Some(Secondary { frame, lock }));
                find(&Some(location.clone())).ok_or_else(|| format!("Could not open {host}."))
            });
            complete_connection(&location, result);
        });
    });
}

fn complete_connection(location: &LocationKey, result: Result<Retained<Controller>, String>) {
    let waiting = CONNECTING.with_borrow_mut(|connections| connections.remove(location).unwrap_or_default());
    for ready in waiting {
        ready(result.clone());
    }
}

pub(super) fn sync_configuration(controller: &Controller) {
    let Some((socket, workspace)) = controller.ivars().0.borrow().as_ref().and_then(|state| {
        let link = state.owner_link.as_ref()?;
        (!state.demo && !state.inspection_only()).then(|| (link.socket().to_owned(), state.projects.current().to_owned()))
    }) else { return };
    let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(controller), controller.mtm()));
    let confirm = NSAlert::new(controller.mtm());
    confirm.setMessageText(&NSString::from_str("Share configuration with this installation?"));
    confirm.setInformativeText(&NSString::from_str(&format!(
        "Kraken will exchange instructions, skills and MCP connections in both directions. This may copy credentials and executable tools. Continue only if you trust both installations.\n\nWorkspace: {}", workspace.display()
    )));
    confirm.addButtonWithTitle(&NSString::from_str("Cancel"));
    confirm.addButtonWithTitle(&NSString::from_str("Share Configuration"));
    if confirm.runModal() != NSAlertSecondButtonReturn { return; }
    controller.update(|state| state.status("Sharing MCP connections, skills, and instructions…"));
    std::thread::spawn(move || {
        let result = kraken::profile_sync::exchange(&socket, &workspace, None);
        DispatchQueue::main().exec_async(move || {
            let mtm = MainThreadMarker::new().expect("main dispatch queue");
            if let Some(controller) = target.get(mtm).load() { show_sync(&controller, result); }
        });
    });
}

fn show_sync(controller: &Controller, result: std::io::Result<kraken::profile_sync::Report>) {
    let (title, details) = match result {
        Ok(report) => sync_details(&report),
        Err(error) => ("Could not share configuration".into(), error.to_string()),
    };
    controller.update(|state| state.status(&title));
    sync_alert(controller.mtm(), &title, &details).runModal();
}

fn sync_details(report: &kraken::profile_sync::Report) -> (String, String) {
    let mut sections = Vec::new();
    if !report.connections.is_empty() {
        sections.push(format!("Connections\n{}", report.connections.join(", ")));
    }
    if !report.skills.is_empty() {
        sections.push(format!("Skills\n{}", report.skills.join(", ")));
    }
    if !report.attention.is_empty() {
        sections.push(format!("Needs attention\n{}", report.attention.join("\n")));
    }
    (report.summary(), sections.join("\n\n"))
}

fn sync_alert(mtm: MainThreadMarker, title: &str, details: &str) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    if !details.is_empty() { alert.setAccessoryView(Some(&dialog_details(mtm, details))); }
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert
}

#[cfg(debug_assertions)]
pub(super) fn capture_sync(state: &State, path: &Path) {
    let socket = state.owner_link.as_ref().expect("paired configuration fixture").socket();
    let report = kraken::profile_sync::exchange(socket, state.projects.current(), None).expect("shared configuration fixture");
    assert!(report.connections.iter().any(|name| name == "tracker"));
    assert!(report.connections.iter().any(|name| name == "wiki"));
    let (title, details) = sync_details(&report);
    let alert = sync_alert(state.views.window.mtm(), &title, &details);
    alert.layout();
    let window = alert.window();
    window.setAppearance(Some(&state.views.window.effectiveAppearance()));
    window.makeKeyAndOrderFront(None);
    assert!(capture(&window, path));
    window.orderOut(None);
}

/// Puts `to`'s window where `from`'s is and points the menu bar at `to`.
pub(super) fn show_installation(from: &Controller, to: &Controller) {
    let window = |controller: &Controller| {
        controller.ivars().0.try_borrow().ok()?.as_ref().map(|state| state.views.window.clone())
    };
    let hosted = host_for(from);
    let from = hosted.as_deref().unwrap_or(from);
    if std::ptr::eq(from, to) {
        dismiss_embedded_chat(from);
        return;
    }
    dismiss_embedded_chat(from);
    if std::ptr::eq(from, to) {
        return;
    }
    let (Some(old), Some(new)) = (window(from), window(to)) else { return };
    new.setFrame_display(old.frame(), true);
    new.makeKeyAndOrderFront(None);
    old.orderOut(None);
    if let Some(menu) = NSApplication::sharedApplication(from.mtm()).mainMenu() {
        retarget(&menu, from, to, true);
    }
    to.update(|state| {
        state.run_location_signature.borrow_mut().clear();
        state.show_threads();
    });
    to.schedule_interaction_tick();
}

fn retarget(menu: &NSMenu, from: &Controller, to: &Controller, include_navigation: bool) {
    for item in menu.itemArray().iter() {
        let navigation = matches!(item.action(), Some(action) if [
            sel!(newThread:), sel!(openFolder:), sel!(showScheduled:), sel!(closeChatOrWindow:),
        ].contains(&action));
        if (include_navigation || !navigation)
            && item.target().is_some_and(|target| std::ptr::eq(Retained::as_ptr(&target).cast(), from))
        {
            unsafe { item.setTarget(Some(to)) };
        }
        if let Some(submenu) = item.submenu() {
            retarget(&submenu, from, to, include_navigation);
        }
    }
}

/// Fixture: switch between the two installations, then try the remote target after it disconnects.
#[cfg(debug_assertions)]
pub(super) fn verify(controller: &Controller, snapshot: &Path) {
    let data = std::fs::read(snapshot.with_extension("target.json")).expect("run-location fixture target");
    let target: RemoteProject = serde_json::from_slice(&data).expect("run-location target");
    controller.update(|state| {
        assert!(!state.run_locations.contains(&target), "the destination was not loaded at startup");
        state.projects.save_remote_project(target.clone()).expect("save remote workspace");
        let page: kraken::engine::ThreadPage = serde_json::from_value(serde_json::json!({
            "rows": [{
                "id": "fixture-released", "title": "Handed-off chat", "pinned": false, "updated_at": 2_000_000_000
            }, {
                "id": "fixture-incoming", "title": "Incoming chat", "pinned": false, "updated_at": 1_999_999_999
            }],
            "next": null,
            "append": true,
            "codex_handoffs": {
                "fixture-released": "released",
                "fixture-incoming": "pending_publication"
            }
        })).expect("handoff catalog fixture");
        page.apply(&mut state.threads);
        state.show_threads();
        assert!(capture(&state.views.window, &snapshot.with_extension("handoff.png")));
    });
    let popup = controller.ivars().0.borrow().as_ref().unwrap().views.run_location.clone();
    unsafe {
        NSNotificationCenter::defaultCenter().postNotificationName_object(
            NSPopUpButtonWillPopUpNotification,
            Some(&popup),
        );
    }
    let mac = controller.retain();
    let sidebar = |state: &State| (state.projects.current().to_owned(), state.active_thread.clone(),
        state.current_project_threads().iter().map(|row| row.id.clone()).collect::<Vec<_>>());
    let before = {
        let state = mac.ivars().0.borrow();
        let state = state.as_ref().unwrap();
        assert!(capture(&state.views.window, &snapshot.with_extension("before.png")));
        sidebar(state)
    };
    pick(&mac, 1);
    {
        let state = mac.ivars().0.borrow();
        let state = state.as_ref().unwrap();
        assert!(state.views.window.isVisible(), "picking a destination keeps the current chat visible");
        assert_eq!(state.views.run_location.selectedItem().unwrap().tag(), 0, "show the actual owner while connecting");
        assert_eq!(sidebar(state), before);
        assert!(capture(&state.views.window, &snapshot.with_extension("picked.png")));
    }
    let location = Some((target.installation_id.clone(), target.workspace.clone()));
    wait_connected(mac, location, snapshot.to_owned(), 80);
}

#[cfg(debug_assertions)]
fn pick(controller: &Controller, tag: isize) {
    if let Some(state) = controller.ivars().0.borrow().as_ref() {
        assert!(state.views.run_location.selectItemWithTag(tag), "picker entry {tag}");
    }
    select(controller);
}

#[cfg(debug_assertions)]
pub(super) fn verify_execution_move(mac: &Controller, snapshot: &Path) {
    let target: RemoteProject = serde_json::from_slice(&std::fs::read(snapshot.with_extension("target.json")).unwrap()).unwrap();
    let (first, second) = if let Ok(data) = std::fs::read(snapshot.with_extension("alternate.json")) {
        (serde_json::from_slice::<RemoteProject>(&data).unwrap(), Some(target))
    } else {
        (target, None)
    };
    let bridge = {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        crate::bind_local_chat_handoff(crate::local_projects_file().unwrap(), state.engine.as_ref().unwrap()).unwrap()
    };
    mac.update(|state| {
        state.projects.save_remote_project(first.clone()).unwrap();
        if let Some(second) = &second {
            state.projects.save_remote_project(second.clone()).unwrap();
        }
    });
    refresh_locations();
    if matches!(std::env::var("KRAKEN_FIXTURE_MOVE_CASE").as_deref(), Ok("all" | "claude")) {
        connect_saved_workspaces(mac);
    } else {
        open(mac, first.clone());
    }
    wait_for_move_connection(mac.retain(), (first.installation_id, first.workspace), second, snapshot.to_owned(), bridge, 60);
}

#[cfg(debug_assertions)]
fn wait_for_move_connection(mac: Retained<Controller>, location: (String, PathBuf), second: Option<RemoteProject>, snapshot: PathBuf,
    bridge: kraken::desktop_bridge::DesktopBridge, tries: u32,
) {
    let case = std::env::var("KRAKEN_FIXTURE_MOVE_CASE").unwrap_or_else(|_| "all".into());
    let ready = find(&Some(location.clone())).filter(|remote| {
        remote.ivars().0.borrow().as_ref().is_some_and(|state| state.connected && !state.waiting)
    });
    let Some(remote) = ready else {
        assert!(tries > 0, "unable to open the temporary move destination");
        fixture_after(mac.mtm(), 0.25, move || wait_for_move_connection(mac, location, second, snapshot, bridge, tries - 1));
        return;
    };
    if matches!(case.as_str(), "all" | "claude") {
        assert!(!remote.ivars().0.borrow().as_ref().unwrap().views.window.isVisible());
        assert!(mac.ivars().0.borrow().as_ref().unwrap().views.window.isVisible());
    } else {
        show_installation(&remote, &mac);
    }
    if let Some(second) = second {
        assert_eq!(location.1, second.workspace, "both installations serve the same path");
        assert_ne!(location.0, second.installation_id, "the owners have independent pairings");
        open(&mac, second.clone());
        wait_for_move_connection(mac, (second.installation_id, second.workspace), None, snapshot, bridge, 60);
        return;
    }
    let all_projects = matches!(case.as_str(), "all" | "claude");
    let outage = matches!(case.as_str(), "offline" | "reconnect" | "changed" | "multi");
    if all_projects {
        let scope = mac.ivars().0.borrow().as_ref().unwrap().views.chat_scope.clone();
        scope.selectItemAtIndex(1);
        mac.select_chat_scope(sel!(selectChatScope:), &scope);
    }
    fixture_search(&mac, "Move fixture");
    wait_for_catalog(mac, 40, move |mac| {
        let (thread, title, window) = {
            let mut ivars = mac.ivars().0.borrow_mut();
            let state = ivars.as_mut().unwrap();
            let thread = state.active_thread.clone().expect("selected move fixture");
            assert_eq!(state.all_project_chats.is_some(), all_projects);
            assert!(state.current_project_threads().iter().any(|row| row.id == thread));
            state.views.input.setString(&NSString::from_str("Keep this handoff draft."));
            if outage {
                state.attachments.push(state.chat.workspace.join("recovery-case"));
                state.show_attachments();
            }
            (thread, state.chat.title.clone(), state.views.window.clone())
        };
        if case == "multi" {
            let menu = mac.header_chat_menu().expect("source chat action menu");
            assert!(menu.itemArray().iter().any(|item| item.title().to_string() == "Move to Linked Installation…"));
        }
        let review = snapshot.with_extension("review.png");
        if all_projects {
            {
                let ivars = mac.ivars().0.borrow();
                let state = ivars.as_ref().unwrap();
                assert_eq!(state.views.run_location.selectedItem().unwrap().tag(), 0);
                assert!(state.views.run_location.selectItemWithTag(1));
            }
            select_with_review(&mac, Some(review));
        } else {
            window_chat_takeover::verify_move(&mac, thread.clone(), title, review);
        }
        if outage {
            wait_for_failed_move(mac, remote, window, thread, snapshot, bridge, 60);
        } else {
            wait_for_move_window(mac, remote, window, thread, snapshot, bridge, 60);
        }
    });
}

#[cfg(debug_assertions)]
fn fixture_move_row(state: &State, thread: &str, handoff: CodexCatalogHandoff) {
    let all_projects = matches!(std::env::var("KRAKEN_FIXTURE_MOVE_CASE").as_deref().unwrap_or("all"), "all" | "claude");
    assert_eq!(state.all_project_chats.is_some(), all_projects);
    assert_eq!(state.views.chat_scope.indexOfSelectedItem(), if all_projects { 1 } else { 0 });
    let rows = (0..).map_while(|index| state.sidebar_thread(index)).map(|(_, row)| row);
    let mut matches = rows.enumerate().filter(|(_, row)| row.id == thread);
    let (index, row) = matches.next().expect("original chat sidebar row");
    assert!(matches.next().is_none(), "one row for the chat");
    assert_eq!(row.codex_handoff, Some(handoff));
    let moved = handoff == CodexCatalogHandoff::Released;
    let subtitle = match (all_projects, moved) {
        (true, true) => "On Move owner · mac-project",
        (true, false) => "mac-project",
        (false, true) => "On Move owner",
        (false, false) => "",
    };
    assert!(state.views.threads.fixture_row(index, subtitle, moved).isAccessibilitySelected());
    assert_eq!(state.search, "Move fixture");
}

#[cfg(debug_assertions)]
fn wait_for_failed_move(mac: Retained<Controller>, remote: Retained<Controller>, window: Retained<NSWindow>, thread: String,
    snapshot: PathBuf, bridge: kraken::desktop_bridge::DesktopBridge, tries: u32,
) {
    if !snapshot.with_extension("review.error.png").is_file() {
        assert!(tries > 0, "the disconnected move never reported its failure");
        fixture_after(mac.mtm(), 0.25, move || wait_for_failed_move(mac, remote, window, thread, snapshot, bridge, tries - 1));
        return;
    }
    {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(window.isVisible());
        assert!(state.embedded_chat.is_none());
        assert_eq!(state.presentation_window(), window);
        assert_eq!(state.active_thread.as_deref(), Some(thread.as_str()));
        assert!(state.transcript.plain_text().contains("Disposable move history."));
        fixture_move_row(state, &thread, CodexCatalogHandoff::Local);
        let status = state.status_text.borrow();
        assert!(status.starts_with("Could not finish moving the chat to Move owner."));
        assert!(status.contains("The destination did not respond."));
        let draft = state.editor_prompt();
        assert_eq!(draft.text, "Keep this handoff draft.");
        assert_eq!(draft.attachments, [state.chat.workspace.join("recovery-case")]);
        assert!(window_chat_takeover::pending_move(state, &thread));
        let profile = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
        assert!(!kraken::codex_handoff_store::Fences::for_profile(&profile).released(&thread).unwrap());
        assert!(state.views.send.isEnabled());
        assert!(capture(&window, &snapshot));
    }
    println!("EXECUTION MOVE FAILURE WINDOW PASS");
    if std::env::var("KRAKEN_FIXTURE_MOVE_CASE").as_deref() == Ok("offline") {
        drop(bridge);
        NSApplication::sharedApplication(mac.mtm()).terminate(None);
    } else {
        wait_for_move_reconnect(mac, remote, window, thread, snapshot, bridge, 80);
    }
}

#[cfg(debug_assertions)]
fn wait_for_move_reconnect(mac: Retained<Controller>, remote: Retained<Controller>, window: Retained<NSWindow>,
    thread: String, snapshot: PathBuf, bridge: kraken::desktop_bridge::DesktopBridge, tries: u32,
) {
    let ready = snapshot.with_extension("retry").is_file()
        && remote.ivars().0.borrow().as_ref().is_some_and(|state| state.connected && !state.waiting);
    if !ready {
        assert!(tries > 0, "the temporary destination did not reconnect");
        fixture_after(mac.mtm(), 0.25, move || wait_for_move_reconnect(mac, remote, window, thread, snapshot, bridge, tries - 1));
        return;
    }
    if std::env::var("KRAKEN_FIXTURE_MOVE_CASE").as_deref() == Ok("multi") {
        let workspace = remote.ivars().0.borrow().as_ref().unwrap().projects.current().to_owned();
        let count = installation_controllers().into_iter().filter(|controller| {
            controller.ivars().0.borrow().as_ref().is_some_and(|state| {
                state.connected && state.owner_link.is_some() && state.projects.current() == workspace
            })
        }).count();
        assert_eq!(count, 2, "both paired destinations are connected at retry");
    }
    let mut title = None;
    mac.update(|state| {
        assert_eq!(state.active_thread.as_deref(), Some(thread.as_str()));
        state.views.input.setString(&NSString::from_str("Keep my edits after reconnecting."));
        title = Some(state.chat.title.clone());
    });
    let menu = mac.header_chat_menu().expect("the recovered chat has an action menu");
    let finish = menu.itemArray().iter().find(|item| item.title().to_string() == "Finish Move…")
        .expect("Finish Move is available for the reviewed handoff");
    if std::env::var("KRAKEN_FIXTURE_MOVE_CASE").as_deref() == Ok("changed") {
        window_chat_takeover::verify_move(&mac, thread.clone(), title.unwrap(), snapshot.with_extension("retry-review.png"));
    } else {
        mac.perform_chat_action(&finish);
    }
    wait_for_move_window(mac, remote, window, thread, snapshot, bridge, 80);
}

#[cfg(debug_assertions)]
fn wait_for_move_window(mac: Retained<Controller>, remote: Retained<Controller>, window: Retained<NSWindow>,
    thread: String, snapshot: PathBuf, bridge: kraken::desktop_bridge::DesktopBridge, tries: u32,
) {
    let attached = remote.ivars().0.borrow().as_ref().is_some_and(|state| {
        state.active_thread.as_deref() == Some(&thread) && state.presentation_window() == window
    });
    if !attached {
        let status = |controller: &Controller| controller.ivars().0.borrow().as_ref().map(|state| state.status_text.borrow().clone());
        assert!(!snapshot.with_extension("retry-review.error.png").is_file(), "retry failed: {:?}", status(&mac));
        assert!(tries > 0, "the move never opened in its original window. Mac: {:?}. Owner: {:?}", status(&mac), status(&remote));
        fixture_after(mac.mtm(), 0.25, move || wait_for_move_window(mac, remote, window, thread, snapshot, bridge, tries - 1));
        return;
    }
    {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        fixture_move_row(state, &thread, CodexCatalogHandoff::Released);
        assert_eq!(state.codex_writer, Some(CodexWriter::Released));
        assert!(state.editor_prompt().text.is_empty(), "clear the old draft only after the new owner saves it");
        assert!(!window_chat_takeover::pending_move(state, &thread));
    }
    let case = std::env::var("KRAKEN_FIXTURE_MOVE_CASE").unwrap_or_default();
    let retry = matches!(case.as_str(), "reconnect" | "changed" | "multi");
    {
        let ivars = remote.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert_eq!(state.editor_prompt().text, if retry { "Keep my edits after reconnecting." } else { "Keep this handoff draft." });
        if case == "changed" {
            assert!(state.transcript.plain_text().contains("A later reply from the Mac."));
        }
        assert!(!state.views.window.isVisible());
    }
    if retry {
        assert!(capture(&window, &snapshot.with_extension("retried.png")));
        drop(bridge);
        println!("EXECUTION MOVE RETRY WINDOW PASS");
        NSApplication::sharedApplication(mac.mtm()).terminate(None);
        return;
    }
    assert!(capture(&window, &snapshot));
    let workspace = {
        let mut ivars = mac.ivars().0.borrow_mut();
        let state = ivars.as_mut().unwrap();
        let workspace = state.chat.workspace.clone();
        state.views.input.setString(&NSString::from_str("Mac draft saved separately."));
        state.attachments.push(workspace.join("recovery-case"));
        state.show_attachments();
        state.persist_selection();
        workspace
    };
    let title = {
        let mut ivars = remote.ivars().0.borrow_mut();
        let state = ivars.as_mut().unwrap();
        state.views.input.setString(&NSString::from_str("Bring this draft back."));
        state.chat.title.clone()
    };
    window_chat_takeover::verify_return(&remote, thread.clone(), title, workspace, snapshot.with_extension("return-review.png"));
    wait_for_return_window(mac, remote, window, thread, snapshot, bridge, 60);
}

#[cfg(debug_assertions)]
fn wait_for_return_window(mac: Retained<Controller>, remote: Retained<Controller>, window: Retained<NSWindow>,
    thread: String, snapshot: PathBuf, bridge: kraken::desktop_bridge::DesktopBridge, tries: u32,
) {
    let outcome = std::fs::read_to_string(snapshot.with_extension("return-review.outcome.txt")).ok();
    if outcome.as_deref() != Some("opened") {
        assert!(outcome.is_none(), "return failed: {outcome:?}");
        assert!(tries > 0, "the returned chat did not appear in its original window");
        fixture_after(mac.mtm(), 0.25, move || wait_for_return_window(mac, remote, window, thread, snapshot, bridge, tries - 1));
        return;
    }
    {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(state.embedded_chat.is_none());
        assert_eq!(state.presentation_window(), window);
        assert_eq!(state.active_thread.as_deref(), Some(thread.as_str()));
        assert_eq!(state.history_origin.as_deref(), Some(thread.as_str()));
        assert!(state.transcript.plain_text().contains("Reply saved on the linked owner."));
        assert_ne!(state.codex_writer, Some(CodexWriter::Released));
        fixture_move_row(state, &thread, CodexCatalogHandoff::Local);
        let saved = crate::tabs_store::load(state.chats_file.as_ref().unwrap(), &state.chat.workspace).unwrap();
        let draft = &saved.tabs[saved.selected].draft;
        assert_eq!(draft.text, "Mac draft saved separately.\n\nBring this draft back.");
        assert_eq!(draft.attachments, [state.chat.workspace.join("recovery-case")]);
        assert_eq!(state.editor_prompt().text, draft.text);
    }
    {
        let ivars = remote.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert_eq!(state.codex_writer, Some(CodexWriter::Released));
        assert!(state.editor_prompt().is_empty());
        assert!(!state.views.window.isVisible());
    }
    assert!(capture(&window, &snapshot.with_extension("returned.png")));
    drop(bridge);
    println!("EXECUTION MOVE AND RETURN WINDOW PASS");
    NSApplication::sharedApplication(mac.mtm()).terminate(None);
}

#[cfg(debug_assertions)]
fn wait_connected(mac: Retained<Controller>, location: Option<(String, PathBuf)>, snapshot: PathBuf, tries: u32) {
    let ready = find(&location).filter(|remote| {
        remote.ivars().0.try_borrow().ok().and_then(|state| state.as_ref().map(|state| state.connected)) == Some(true)
    });
    let mtm = mac.mtm();
    let Some(remote) = ready else {
        assert!(tries > 0, "Remote installation did not connect: open={} status={:?}", find(&location).is_some(),
            mac.ivars().0.borrow().as_ref().map(|state| state.status_text.borrow().clone()));
        fixture_after(mtm, 0.5, move || wait_connected(mac, location, snapshot, tries - 1));
        return;
    };
    // Let the chat list and header settle before capturing.
    fixture_after(mtm, 2., move || {
        {
            let ivars = remote.ivars().0.borrow();
            let state = ivars.as_ref().expect("remote state");
            assert!(!state.views.window.isVisible(), "remote chat uses the original Mac window");
            assert!(state.views.execution_host.stringValue().to_string().starts_with("● Connected to"));
            assert!(capture(&state.presentation_window(), &snapshot.with_extension("remote.png")));
        }
        assert!(mac.ivars().0.borrow().as_ref().unwrap().views.window.isVisible(), "Mac sidebar stays visible");
        pick(&remote, 0);
        assert!(mac.ivars().0.borrow().as_ref().unwrap().views.window.isVisible(), "picking this Mac keeps the sidebar visible");
        fixture_after(mtm, 1., move || {
            {
                let ivars = mac.ivars().0.borrow();
                let state = ivars.as_ref().expect("Mac state");
                assert!(state.views.window.isVisible(), "Mac window shown again");
                assert!(capture(&state.views.window, &snapshot.with_extension("mac.png")));
            }
            assert!(!remote.ivars().0.borrow().as_ref().unwrap().views.window.isVisible(), "remote hidden");
            fixture_search(&remote, "unrelated");
            let scope = mac.ivars().0.borrow().as_ref().unwrap().views.chat_scope.clone();
            scope.selectItemAtIndex(1);
            mac.select_chat_scope(sel!(selectChatScope:), &scope);
            verify_linked_sidebar(mac, remote, snapshot);
        });
    });
}

#[cfg(debug_assertions)]
const LINKED_FIXTURE_CHAT: &str = "35bff993-27a2-4a66-b067-5132b3db945d";
#[cfg(debug_assertions)]
const MISSING_LINKED_FIXTURE_CHAT: &str = "f7ffe651-2f58-42fc-b71a-64fa95474f02";

#[cfg(debug_assertions)]
fn fixture_search(controller: &Controller, query: &str) {
    controller.ivars().0.borrow().as_ref().unwrap().views.search.setStringValue(&NSString::from_str(query));
    controller.search_threads(sel!(searchThreads:), None);
}

#[cfg(debug_assertions)]
fn wait_for_catalog(mac: Retained<Controller>, tries: u32, check: impl FnOnce(Retained<Controller>) + 'static) {
    let ready = mac.ivars().0.borrow().as_ref()
        .is_some_and(|state| !state.waiting && state.all_project_chats.as_ref().is_none_or(|all| !all.loading()));
    if ready {
        check(mac);
    } else {
        assert!(tries > 0, "the shared catalog did not load");
        fixture_after(mac.mtm(), 0.25, move || wait_for_catalog(mac, tries - 1, check));
    }
}

#[cfg(debug_assertions)]
fn verify_linked_sidebar(mac: Retained<Controller>, remote: Retained<Controller>, snapshot: PathBuf) {
    wait_for_catalog(mac, 40, move |mac| {
        mac.update(|state| {
            let all = state.all_project_chats.as_mut().unwrap();
            assert!(all.rows().any(|(_, chat)| chat.id == "fixture-thread"));
            assert!(all.linked_rows().any(|(_, chat)| chat.id == "fixture-thread"));
            assert!(state.views.threads.fixture_linked_row("fixture-thread").is_none(), "the local catalog already lists this ID");
            assert!(state.views.threads.fixture_linked_row(LINKED_FIXTURE_CHAT).is_some());
            assert!(state.views.threads.fixture_linked_row("linked-older-fixture").is_none());
            assert!(!all.show_more(state.views.threads.linked_chat_count()));
            state.request_project_chat_pages();
        });
        wait_for_catalog(mac, 40, move |mac| {
            let draft = "Draft before opening the linked chat.";
            let selection = {
                let ivars = mac.ivars().0.borrow();
                let state = ivars.as_ref().unwrap();
                assert!(state.views.threads.fixture_linked_row("linked-older-fixture").is_some());
                assert_eq!(remote.ivars().0.borrow().as_ref().unwrap().search, "unrelated");
                state.views.input.setString(&NSString::from_str(draft));
                let sidebar = unsafe { state.views.chat_scope.superview() }.expect("chat scope sidebar");
                assert!(capture_view(&sidebar, &snapshot.with_extension("linked-sidebar.png")));
                state.chat.key()
            };
            verify_linked_archive(mac, snapshot.clone(), move |mac| {
                mac.toggle_pins(sel!(togglePinnedThreads:), None);
                fixture_search(&mac, "unrelated");
                wait_for_catalog(mac, 40, move |mac| {
                    assert!(mac.ivars().0.borrow().as_ref().unwrap().views.threads.fixture_linked_row(LINKED_FIXTURE_CHAT).is_none());
                    fixture_search(&mac, "linked installation");
                    wait_for_catalog(mac, 40, move |mac| {
                        pick(&mac, 1);
                        let missing = {
                            let ivars = mac.ivars().0.borrow();
                            let state = ivars.as_ref().unwrap();
                            assert_eq!(state.search, "linked installation");
                            assert!(state.pinned_only);
                            assert_eq!(state.chat.key(), selection);
                            assert_eq!(state.editor_prompt().text, draft);
                            state.views.threads.fixture_linked_row(MISSING_LINKED_FIXTURE_CHAT).expect("missing linked fixture")
                        };
                        unsafe { missing.performClick(None) };
                        wait_for_failed_linked_open(mac, remote, snapshot, selection, draft, 40);
                    });
                });
            });
        });
    });
}

#[cfg(debug_assertions)]
fn verify_linked_archive(mac: Retained<Controller>, snapshot: PathBuf, next: impl FnOnce(Retained<Controller>) + 'static) {
    let send = |mac: &Controller, name: &str| {
        let row = mac.ivars().0.borrow().as_ref().unwrap().views.threads.fixture_linked_row(LINKED_FIXTURE_CHAT)
            .expect("linked chat has a row");
        let menu = mac.row_chat_menu(&row).expect("linked chat has actions");
        assert!(menu.itemWithTitle(&NSString::from_str("Delete Chat…")).is_some());
        let item = menu.itemWithTitle(&NSString::from_str(name)).expect("linked chat lifecycle action");
        mac.perform_chat_action(&item);
    };
    let (actions, window) = {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        let row = state.views.threads.fixture_linked_row(LINKED_FIXTURE_CHAT).unwrap();
        (state.views.threads.fixture_actions(&row), state.views.window.clone())
    };
    let items = window_open_chats::record_chat_menu(&window, &snapshot.with_extension("linked-actions.png"), || unsafe {
        actions.performClick(None);
    });
    assert_eq!(items, [
        ("Archive Chat".into(), LINKED_FIXTURE_CHAT.into()),
        ("Delete Chat…".into(), LINKED_FIXTURE_CHAT.into()),
    ]);
    send(&mac, "Archive Chat");
    wait_for_linked_change(mac, "Thread archived", 40, move |mac| {
        mac.toggle_archives(sel!(toggleArchives:), None);
        wait_for_catalog(mac, 40, move |mac| {
            {
                let ivars = mac.ivars().0.borrow();
                let state = ivars.as_ref().unwrap();
                let sidebar = unsafe { state.views.chat_scope.superview() }.unwrap();
                assert!(capture_view(&sidebar, &snapshot.with_extension("linked-archive.png")));
                assert_eq!(state.editor_prompt().text, "Draft before opening the linked chat.");
            }
            send(&mac, "Restore from Archive");
            wait_for_linked_change(mac, "Thread restored", 40, move |mac| {
                mac.toggle_archives(sel!(toggleArchives:), None);
                wait_for_catalog(mac, 40, next);
            });
        });
    });
}

#[cfg(debug_assertions)]
fn wait_for_linked_change(mac: Retained<Controller>, status: &'static str, tries: u32,
    next: impl FnOnce(Retained<Controller>) + 'static,
) {
    let ready = mac.ivars().0.borrow().as_ref().is_some_and(|state| {
        state.status_text.borrow().as_str() == status
            && state.all_project_chats.as_ref().is_some_and(|all| !all.loading())
            && state.views.threads.fixture_linked_row(LINKED_FIXTURE_CHAT).is_none()
    });
    if ready {
        next(mac);
    } else {
        assert!(tries > 0, "linked sidebar did not settle after {status}");
        fixture_after(mac.mtm(), 0.25, move || wait_for_linked_change(mac, status, tries - 1, next));
    }
}

#[cfg(debug_assertions)]
fn wait_for_failed_linked_open(
    mac: Retained<Controller>, remote: Retained<Controller>, snapshot: PathBuf,
    selection: ChatKey, draft: &'static str, tries: u32,
) {
    let status = {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(state.views.window.isVisible(), "the source window stays visible");
        assert_eq!(state.chat.key(), selection);
        assert_eq!(state.editor_prompt().text, draft);
        assert_eq!(state.search, "linked installation");
        assert!(state.pinned_only);
        state.sidebar_open.as_ref().and_then(window_chat_loading::SidebarOpen::failure).map(str::to_owned)
    };
    assert!(!remote.ivars().0.borrow().as_ref().unwrap().views.window.isVisible());
    let Some(failure) = status else {
        assert!(tries > 0, "missing destination did not report a failure");
        fixture_after(mac.mtm(), 0.25, move || wait_for_failed_linked_open(mac, remote, snapshot, selection, draft, tries - 1));
        return;
    };
    assert!(failure.starts_with("Couldn’t load chat history."), "{failure}");
    let button = {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(capture(&state.views.window, &snapshot.with_extension("linked-open-unavailable.png")));
        state.views.threads.fixture_linked_row(LINKED_FIXTURE_CHAT).expect("matching pinned linked chat")
    };
    unsafe { button.performClick(None) };
    assert!(mac.ivars().0.borrow().as_ref().unwrap().views.window.isVisible(), "wait for the requested chat's history");
    wait_for_linked_chat(mac, remote, snapshot, draft, 40);
}

#[cfg(debug_assertions)]
fn wait_for_linked_chat(mac: Retained<Controller>, remote: Retained<Controller>, snapshot: PathBuf, draft: &'static str, tries: u32) {
    let window = mac.ivars().0.borrow().as_ref().unwrap().views.window.clone();
    let ready = remote.ivars().0.borrow().as_ref().is_some_and(|state| {
        state.active_thread.as_deref() == Some(LINKED_FIXTURE_CHAT) && !state.waiting && state.presentation_window() == window
    });
    if !ready {
        assert!(tries > 0, "the linked chat did not resume on its owner");
        fixture_after(mac.mtm(), 0.25, move || wait_for_linked_chat(mac, remote, snapshot, draft, tries - 1));
        return;
    }
    {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(state.views.window.isVisible() && state.views.chat_surface.isHidden());
        assert_eq!(state.editor_prompt().text, draft);
        assert_eq!(state.search, "linked installation");
        assert!(state.pinned_only);
        assert!(state.views.threads.fixture_linked_row(LINKED_FIXTURE_CHAT).unwrap().isAccessibilitySelected());
    }
    let (send, receipt) = {
        let ivars = remote.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(!state.views.window.isVisible(), "opening the linked chat should not show the owner window");
        assert!(state.views.send.isEnabled(), "linked send unavailable: connected={}, waiting={}, writer={:?}, status={}, provider={:?}, codex={:?}",
            state.connected, state.waiting, state.codex_writer,
            state.status_text.borrow().as_str(), state.provider_status, state.codex_down);
        state.views.input.setString(&NSString::from_str("Send from the shared Mac window."));
        assert!(capture(&window, &snapshot.with_extension("linked-same-window.png")));
        (state.views.send.clone(), state.projects.current().join(".fixture-linked-send"))
    };
    unsafe { send.performClick(None) };
    wait_for_embedded_send(mac, remote, snapshot, draft, receipt, 40);
}

#[cfg(debug_assertions)]
fn wait_for_embedded_send(
    mac: Retained<Controller>, remote: Retained<Controller>, snapshot: PathBuf,
    draft: &'static str, receipt: PathBuf, tries: u32,
) {
    if !receipt.is_file() {
        if tries == 0 {
            let ivars = remote.ivars().0.borrow();
            let state = ivars.as_ref().unwrap();
            panic!("the linked owner did not receive the embedded composer message: {}", state.status_text.borrow());
        }
        fixture_after(mac.mtm(), 0.25, move || wait_for_embedded_send(mac, remote, snapshot, draft, receipt, tries - 1));
        return;
    }
    assert_eq!(std::fs::read_to_string(&receipt).unwrap(), LINKED_FIXTURE_CHAT);
    let scope = {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert_eq!(state.editor_prompt().text, draft);
        assert_eq!(state.search, "linked installation");
        state.views.chat_scope.clone()
    };
    mac.toggle_pins(sel!(togglePinnedThreads:), None);
    fixture_search(&mac, "");
    fixture_search(&remote, "");
    scope.selectItemAtIndex(0);
    mac.select_chat_scope(sel!(selectChatScope:), &scope);
    assert!(mac.ivars().0.borrow().as_ref().unwrap().embedded_chat.is_none());
    assert!(remote.ivars().0.borrow().as_ref().unwrap().views.chat_surface.window()
        .is_some_and(|window| !window.isVisible()));
    pick(&mac, 0);
    fixture_after(mac.mtm(), 0.7, move || verify_open_on_owner(mac, remote, snapshot));
}

#[cfg(debug_assertions)]
fn verify_open_on_owner(mac: Retained<Controller>, remote: Retained<Controller>, snapshot: PathBuf) {
    let thread = "fixture-thread";
    let draft = "A draft on the source Mac.";
    let row = |handoff| ThreadSummary {
        id: thread.into(), title: "Handed-off fixture chat".into(), pinned: false,
        updated_at: Some(2_000_000_001), codex_handoff: Some(handoff),
    };
    mac.update(|state| {
        state.threads.retain(|chat| chat.id != thread);
        state.threads.push(row(CodexCatalogHandoff::Released));
        state.views.input.setString(&NSString::from_str(draft));
    });
    remote.update(|state| {
        state.threads.retain(|chat| chat.id != thread);
        state.threads.push(row(CodexCatalogHandoff::PendingPublication));
    });
    let (index, selection) = {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        let index = state.threads.iter().position(|row| row.id == thread).unwrap();
        state.show_threads();
        state.views.threads.fixture_row(index, "Read-only copy", false);
        (index, state.chat.key())
    };
    remote.update(|state| {
        state.threads.iter_mut().find(|chat| chat.id == thread).unwrap().codex_handoff = Some(CodexCatalogHandoff::Local);
    });
    refresh_chat_owners();
    fixture_after(mac.mtm(), 0.25, move || {
        let button = {
            let ivars = mac.ivars().0.borrow();
            let state = ivars.as_ref().unwrap();
            assert_eq!(state.threads[index].id, thread);
            assert_eq!(state.chat.key(), selection);
            assert_eq!(state.editor_prompt().text, draft);
            let sidebar = unsafe { state.views.chat_scope.superview() }.expect("chat scope sidebar");
            assert!(capture_view(&sidebar, &snapshot.with_extension("current-owner-row.png")));
            state.views.threads.fixture_row(index, "On Protobuf fixture", true)
        };
        mac.verify_open_on_owner_menu(thread);
        unsafe { button.performClick(None) };
        wait_for_owner_chat(mac, remote, snapshot, thread, draft, 40);
    });
}

#[cfg(debug_assertions)]
fn wait_for_owner_chat(
    mac: Retained<Controller>, remote: Retained<Controller>, snapshot: PathBuf,
    thread: &'static str, draft: &'static str, tries: u32,
) {
    let opened = {
        let ivars = remote.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        let opened = state.active_thread.as_deref() == Some(thread) && !state.waiting;
        if opened {
            assert!(state.views.window.isVisible(), "the current owner's chat is visible");
            assert!(capture(&state.views.window, &snapshot.with_extension("owner-chat.png")));
        }
        opened
    };
    if !opened {
        assert!(tries > 0, "The current owner did not open the chat");
        fixture_after(mac.mtm(), 0.25, move || wait_for_owner_chat(mac, remote, snapshot, thread, draft, tries - 1));
        return;
    }
    show_installation(&remote, &mac);
    assert_eq!(mac.ivars().0.borrow().as_ref().unwrap().editor_prompt().text, draft);
    println!("RUN-LOCATION MAC READY");
    verify_disconnected(mac, remote, snapshot, 80);
}

#[cfg(debug_assertions)]
fn fixture_after(mtm: MainThreadMarker, seconds: f64, work: impl FnOnce() + 'static) {
    let delay = dispatch2::DispatchTime::try_from(std::time::Duration::from_secs_f64(seconds)).unwrap();
    let work = MainThreadBound::new(work, mtm);
    DispatchQueue::main().after(delay, move || {
        work.into_inner(MainThreadMarker::new().expect("main queue"))();
    }).unwrap();
}

#[cfg(debug_assertions)]
fn verify_disconnected(mac: Retained<Controller>, remote: Retained<Controller>, snapshot: PathBuf, tries: u32) {
    if remote.ivars().0.borrow().as_ref().unwrap().connected {
        assert!(tries > 0, "The remote owner remained connected");
        fixture_after(mac.mtm(), 0.25, move || verify_disconnected(mac, remote, snapshot, tries - 1));
        return;
    }
    let draft = "Keep this draft on this Mac.";
    mac.update(|state| state.views.input.setString(&NSString::from_str(draft)));
    let selected = mac.ivars().0.borrow().as_ref().unwrap().chat.key();
    pick(&mac, 1);
    {
        let ivars = mac.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(state.views.window.isVisible(), "the source window stays visible");
        assert_eq!(state.chat.key(), selected, "the source selection is preserved");
        assert_eq!(state.editor_prompt().text, draft);
        assert!(state.status_text.borrow().starts_with("Destination offline"));
        assert!(capture(&state.views.window, &snapshot.with_extension("offline.png")));
    }
    assert!(!remote.ivars().0.borrow().as_ref().unwrap().views.window.isVisible());
    println!("RUN-LOCATION PASS");
    NSApplication::sharedApplication(mac.mtm()).terminate(None);
}
