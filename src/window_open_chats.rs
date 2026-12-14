//! The sidebar's Chats list: saved chats, plus the chat on screen until it's saved.

use super::window_chat_status::ChatStatuses;
use super::window_installations::{LinkedCatalog, LinkedChat};
use super::{
    Action, ChatState, Controller, Engine, MainThreadMarker, NSAutoresizingMaskOptions, NSBorderType, NSBox,
    NSButton, NSCellImagePosition, NSColor, NSFont, NSLineBreakMode, NSPoint, NSRect, NSScrollView,
    NSScrollerStyle, NSSize, NSString, NSTextField, NSView, Retained,
    SidebarDocument, ThreadSummary, appearance_color, label, panel, rect, sel,
};
use crate::engine::{CodexCatalogHandoff, ThreadCursor, ThreadPage, ThreadQuery};
use crate::projects::Project;
use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::rc::Weak;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSControlSize, NSEvent, NSMenu, NSProgressIndicator, NSProgressIndicatorStyle,
    NSViewBoundsDidChangeNotification, NSViewFrameDidChangeNotification,
};
use objc2_foundation::NSNotificationCenter;
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::path::Path;
use std::time::Duration;

const ROW: f64 = 32.;
const VISIBLE_PAGE: usize = 40;
const PROJECT_REQUESTS: usize = 4;

enum PageState {
    Queued(Option<ThreadCursor>),
    Loading(u64),
    More(ThreadCursor),
    Done,
    Failed,
}

struct ProjectPage {
    project: Project,
    catalog: Option<LinkedCatalog>,
    rows: Vec<ThreadSummary>,
    state: PageState,
}

pub(super) struct AllProjectChats {
    projects: Vec<ProjectPage>,
    visible: usize,
}

impl AllProjectChats {
    pub(super) fn new(projects: &[Project]) -> Self {
        Self {
            projects: projects.iter().cloned().map(|project| ProjectPage {
                project, catalog: None, rows: Vec::new(), state: PageState::Queued(None),
            }).collect(),
            visible: VISIBLE_PAGE,
        }
    }

    pub(super) fn sync_linked(&mut self, catalogs: Vec<LinkedCatalog>) {
        self.projects.retain(|project| project.catalog.as_ref()
            .is_none_or(|current| catalogs.iter().any(|catalog| current.same_revision(catalog))));
        for catalog in catalogs {
            if !self.projects.iter().any(|project| project.catalog.as_ref()
                .is_some_and(|current| current.same_revision(&catalog)))
            {
                self.projects.push(ProjectPage {
                    project: catalog.project.clone(), catalog: Some(catalog),
                    rows: Vec::new(), state: PageState::Queued(None),
                });
            }
        }
    }

    pub(super) fn request_pages(&mut self, engine: &Engine, sequence: &mut u64, search: &str, archived: bool, pinned_only: bool, view: &ThreadRows) {
        let loading = self.projects.iter().filter(|project| matches!(project.state, PageState::Loading(_))).count();
        for project in self.projects.iter_mut().filter(|project| matches!(project.state, PageState::Queued(_))).take(PROJECT_REQUESTS - loading) {
            let PageState::Queued(cursor) = &project.state else { unreachable!() };
            let query = ThreadQuery {
                workspace: project.project.folder.clone(), search: search.to_owned(), archived, pinned_only, cursor: cursor.clone(),
            };
            *sequence += 1;
            if let Some(catalog) = &project.catalog {
                if !view.request_linked_page(catalog.clone(), *sequence, query) {
                    continue;
                }
            } else if engine.send(Action::ListProjectThreads { query, request: *sequence }).is_err() {
                continue;
            }
            project.state = PageState::Loading(*sequence);
        }
    }

    pub(super) fn requested_workspace(&self, request: u64) -> Option<&Path> {
        self.projects.iter().find(|project| project.catalog.is_none() && matches!(project.state, PageState::Loading(id) if id == request))
            .map(|project| project.project.folder.as_path())
    }

    pub(super) fn apply(&mut self, request: u64, result: Result<ThreadPage, String>) -> bool {
        let Some(project) = self.projects.iter_mut().find(|project| matches!(project.state, PageState::Loading(id) if id == request)) else { return false };
        project.state = match result {
            Ok(page) => page.apply(&mut project.rows).map_or(PageState::Done, PageState::More),
            Err(_) => PageState::Failed,
        };
        true
    }

    pub(super) fn show_more(&mut self, linked: usize) -> bool {
        if self.rows().count() + linked > self.visible {
            self.visible += VISIBLE_PAGE;
            return true;
        }
        if self.loading() {
            return false;
        }
        for project in &mut self.projects {
            if let PageState::More(cursor) = &project.state {
                project.state = PageState::Queued(Some(cursor.clone()));
            }
        }
        false
    }

    pub(super) fn loading(&self) -> bool {
        self.projects.iter().any(|project| matches!(project.state, PageState::Queued(_) | PageState::Loading(_)))
    }

    fn status(&self, connected: bool) -> Option<String> {
        if !connected {
            return Some("Projects disconnected".to_owned());
        }
        if self.loading() {
            return Some("Loading projects…".to_owned());
        }
        let failures = self.projects.iter().filter(|project| matches!(project.state, PageState::Failed)).count();
        (failures > 0).then(|| format!("{failures} project{} unavailable", if failures == 1 { "" } else { "s" }))
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = (&Project, &ThreadSummary)> {
        self.projects.iter().filter(|page| page.catalog.is_none())
            .flat_map(|page| page.rows.iter().map(|row| (&page.project, row)))
    }

    pub(super) fn linked_rows(&self) -> impl Iterator<Item = (&LinkedCatalog, &ThreadSummary)> {
        self.projects.iter().filter_map(|page| page.catalog.as_ref().map(|catalog| (catalog, &page.rows)))
            .flat_map(|(catalog, rows)| rows.iter().map(move |row| (catalog, row)))
    }

    pub(super) fn project_rows(&self, workspace: &Path) -> &[ThreadSummary] {
        self.projects.iter().find(|page| page.catalog.is_none() && page.project.folder == workspace).map_or(&[], |page| &page.rows)
    }

    pub(super) fn project_rows_mut(&mut self, workspace: &Path) -> Option<&mut Vec<ThreadSummary>> {
        self.projects.iter_mut().find(|page| page.catalog.is_none() && page.project.folder == workspace).map(|page| &mut page.rows)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    /// The chat on screen, while it isn't among the saved rows.
    Current,
    Saved(usize),
    Linked(usize),
}

struct ChatRow<'a> {
    target: Target,
    title: &'a str,
    thread: Option<&'a str>,
    pinned: bool,
    updated_at: Option<i64>,
    project: Option<&'a Project>,
    handoff: Option<CodexCatalogHandoff>,
}

impl ChatRow<'_> {
    fn handoff_label(&self) -> Option<&'static str> {
        match self.handoff {
            Some(CodexCatalogHandoff::Released) => Some("Read-only copy"),
            Some(CodexCatalogHandoff::PendingPublication) => Some("Moving chat"),
            _ => None,
        }
    }
}

fn chat_rows<'a>(
    current: &'a ChatState,
    threads: &'a [ThreadSummary],
    statuses: &ChatStatuses,
    archived: bool,
    pinned_only: bool,
    search: &str,
    all_projects: Option<&'a AllProjectChats>,
    linked: &'a [LinkedChat],
) -> Vec<ChatRow<'a>> {
    let mut rows = Vec::new();
    let current_thread = current.thread.as_deref();
    let mut add = |index, thread: &'a ThreadSummary, project| rows.push(ChatRow {
        target: Target::Saved(index), title: &thread.title, thread: Some(&thread.id), pinned: thread.pinned,
        updated_at: thread.updated_at, project, handoff: thread.codex_handoff,
    });
    if let Some(all) = all_projects {
        for (index, (project, thread)) in all.rows().enumerate() {
            add(index, thread, Some(project));
        }
    } else {
        for (index, thread) in threads.iter().enumerate() {
            add(index, thread, None);
        }
    }
    let listed = current_thread.is_some_and(|id| rows.iter().any(|row| row.thread == Some(id)
        && row.project.is_none_or(|project| project.folder == current.workspace)));
    let search = search.to_lowercase();
    if !archived
        && !listed
        && !pinned_only
        && (search.is_empty() || current.title.to_lowercase().contains(&search))
    {
        rows.insert(0, ChatRow {
            target: Target::Current,
            title: &current.title,
            thread: current_thread,
            pinned: false,
            updated_at: None,
            project: None,
            handoff: None,
        });
    }
    rows.extend(linked.iter().enumerate().map(|(index, row)| ChatRow {
        target: Target::Linked(index), title: &row.chat.title, thread: Some(&row.chat.id),
        pinned: row.chat.pinned, updated_at: row.chat.updated_at, project: Some(&row.catalog.project),
        handoff: row.chat.codex_handoff,
    }));
    if !archived || all_projects.is_some() {
        rows.sort_by_key(|row| {
            let saved = row.updated_at.and_then(|seconds| u64::try_from(seconds).ok()).map(Duration::from_secs);
            let live = (!archived).then(|| row.thread.and_then(|thread| statuses.last_activity(thread))).flatten();
            Reverse((row.thread.is_none(), saved.max(live)))
        });
    }
    if let Some(all) = all_projects {
        let current_draft = rows.iter().any(|row| row.target == Target::Current);
        rows.truncate(all.visible + usize::from(current_draft));
    }
    rows
}

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Weak<Controller>]
    struct RowButton;

    impl RowButton {
        #[unsafe(method_id(menuForEvent:))]
        fn context_menu(&self, _event: &NSEvent) -> Option<Retained<NSMenu>> {
            self.chat_menu()
        }

        #[unsafe(method(accessibilityPerformShowMenu))]
        fn show_accessible_menu(&self) -> bool {
            self.chat_menu().is_some_and(|menu| {
                menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0., 0.), Some(self));
                true
            })
        }
    }
);

impl RowButton {
    fn chat_menu(&self) -> Option<Retained<NSMenu>> {
        if !self.isEnabled() || self.isHiddenOrHasHiddenAncestor() || self.window().is_none() {
            return None;
        }
        self.ivars().load().and_then(|controller| controller.row_chat_menu(self))
    }
}

struct Row {
    fill: Retained<NSBox>,
    status_dot: Retained<NSBox>,
    spinner: Retained<NSProgressIndicator>,
    title: Retained<NSButton>,
    name: Retained<NSTextField>,
    project: Retained<NSTextField>,
    actions: Retained<NSButton>,
}

impl Row {
    fn new(controller: &Controller, document: &SidebarDocument, index: usize) -> Self {
        let mtm = controller.mtm();
        let width = document.bounds().size.width;
        let y = ROW * index as f64;
        let fill = panel(
            mtm,
            rect(0., y, width, ROW - 2.),
            &appearance_color(0xdfd1ef, 0x503c61),
            7.,
            document,
        );
        fill.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        let status_dot = panel(
            mtm,
            rect(9., y + 11., 8., 8.),
            &appearance_color(0x70449c, 0xdaadfc),
            4.,
            document,
        );
        let spinner = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            rect(6., y + 8., 14., 14.),
        );
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setIndeterminate(true);
        spinner.setDisplayedWhenStopped(false);
        document.addSubview(&spinner);
        let title: Retained<RowButton> = unsafe {
            msg_send![
                super(RowButton::alloc(mtm).set_ivars(Weak::new(controller))),
                initWithFrame: rect(0., y, width, ROW - 2.),
            ]
        };
        unsafe {
            title.setTarget(Some(controller));
            title.setAction(Some(sel!(selectThread:)));
        }
        title.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        title.setBordered(false);
        title.setTransparent(true);
        title.setAccessibilityElement(true);
        title.setAccessibilityRole(Some(unsafe { NSAccessibilityButtonRole }));
        let name = label(mtm, "", rect(24., y, width - 32., 18.), document);
        name.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        name.setFont(Some(&NSFont::systemFontOfSize(13.)));
        name.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        name.setAccessibilityElement(false);
        let project = label(mtm, "", rect(24., y + 16., width - 32., 14.), document);
        project.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        project.setFont(Some(&NSFont::systemFontOfSize(10.)));
        project.setTextColor(Some(&NSColor::secondaryLabelColor()));
        project.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        project.setAccessibilityElement(false);
        document.addSubview(&title);
        let actions = super::button(
            mtm, "Chat Actions", rect(width - 29., y + 1., 25., ROW - 4.),
            controller, sel!(showRowChatActions:), document,
        );
        actions.setBordered(false);
        actions.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        super::symbol(&actions, "ellipsis", "Chat actions", NSCellImagePosition::ImageOnly);
        Self { fill, status_dot, spinner, title: Retained::into_super(title), name, project, actions }
    }
}

pub(super) struct ThreadRows {
    scroll: Retained<NSScrollView>,
    document: Retained<SidebarDocument>,
    controller: Weak<Controller>,
    rows: RefCell<Vec<Row>>,
    empty: Retained<NSTextField>,
    status: Retained<NSTextField>,
    selected_saved: Cell<Option<usize>>,
    linked: RefCell<Vec<LinkedChat>>,
    linked_in_flight: Cell<usize>,
    revealed: Cell<Option<u64>>,
}

impl ThreadRows {
    pub(super) fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        controller: &Controller,
        parent: &NSView,
    ) -> Self {
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        scroll.setAutoresizingMask(width | NSAutoresizingMaskOptions::ViewHeightSizable);
        let document: Retained<SidebarDocument> = unsafe {
            msg_send![SidebarDocument::alloc(mtm), initWithFrame: rect(0., 0., frame.size.width, ROW)]
        };
        document.setAutoresizingMask(width);
        let empty = label(mtm, "", rect(9., 7., 184., 19.), &document);
        empty.setAutoresizingMask(width);
        empty.setFont(Some(&NSFont::systemFontOfSize(12.)));
        empty.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let status = label(mtm, "", rect(9., 7., 184., 19.), &document);
        status.setAutoresizingMask(width);
        status.setFont(Some(&NSFont::systemFontOfSize(12.)));
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setHidden(true);
        scroll.setDocumentView(Some(&document));
        parent.addSubview(&scroll);
        let clip = scroll.contentView();
        clip.setPostsBoundsChangedNotifications(true);
        clip.setPostsFrameChangedNotifications(true);
        unsafe {
            for name in [NSViewBoundsDidChangeNotification, NSViewFrameDidChangeNotification] {
                NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                    controller,
                    sel!(chatsViewportChanged:),
                    Some(name),
                    Some(&clip),
                );
            }
        }
        Self {
            scroll,
            document,
            controller: Weak::new(controller),
            rows: RefCell::new(Vec::new()),
            empty,
            status,
            selected_saved: Cell::new(None),
            linked: RefCell::new(Vec::new()),
            linked_in_flight: Cell::new(0),
            revealed: Cell::new(None),
        }
    }

    pub(super) fn update(&self, state: &super::State, placeholder: &str) {
        let linked = state.all_project_chats.as_ref()
            .map(|all| super::window_installations::linked_chats(state, all)).unwrap_or_default();
        let chats = chat_rows(
            &state.chat,
            &state.threads,
            &state.chat_statuses,
            state.archived,
            state.pinned_only,
            &state.search,
            state.all_project_chats.as_ref(),
            &linked,
        );
        let count = chats.len();
        let width = self.document.bounds().size.width;
        let mut rows = self.rows.borrow_mut();
        if rows.len() < count {
            let Some(controller) = self.controller.load() else {
                return;
            };
            for index in rows.len()..count {
                rows.push(Row::new(&controller, &self.document, index));
            }
        }
        for row in rows.drain(count..) {
            row.fill.removeFromSuperview();
            row.status_dot.removeFromSuperview();
            row.spinner.removeFromSuperview();
            row.title.removeFromSuperview();
            row.name.removeFromSuperview();
            row.project.removeFromSuperview();
            row.actions.removeFromSuperview();
        }
        let status = state.all_project_chats.as_ref().and_then(|all| all.status(state.connected));
        self.document
            .setFrameSize(NSSize::new(width, ROW * (count + usize::from(status.is_some())).max(1) as f64));
        self.empty.setHidden(count != 0 || status.is_some());
        self.empty.setStringValue(&NSString::from_str(placeholder));
        self.status.setHidden(status.is_none());
        if let Some(status) = status {
            self.status.setFrame(rect(9., ROW * count as f64 + 7., width - 18., 19.));
            self.status.setStringValue(&NSString::from_str(&status));
        }
        let mut selected = None;
        let embedded = state.embedded_chat.as_ref().and_then(super::window_installations::EmbeddedChat::selection);
        for (position, (row, chat)) in rows.iter().zip(chats).enumerate() {
            let is_current = state.embedded_chat.is_none() && !state.archived && chat.thread == state.chat.thread.as_deref()
                && chat.project.is_none_or(|project| project.folder == state.chat.workspace);
            let moved_here = embedded.as_ref().filter(|(_, thread, _, _)| {
                chat.handoff == Some(CodexCatalogHandoff::Released) && chat.thread == Some(thread)
            });
            let owner = (!state.archived && moved_here.is_none() && chat.handoff == Some(CodexCatalogHandoff::Released))
                .then(|| chat.thread.and_then(|id| super::window_installations::current_chat_owner(state, id)))
                .flatten();
            let (index, action, current) = match chat.target {
                Target::Current => (0, sel!(showChat:), state.embedded_chat.is_none()),
                Target::Linked(index) => (index, sel!(selectLinkedThread:), embedded.as_ref()
                    .is_some_and(|(socket, thread, _, _)| linked[index].catalog.socket == *socket && chat.thread == Some(thread))),
                Target::Saved(index) => (
                    index,
                    if owner.is_some() || moved_here.is_some() { sel!(selectThreadOnOwner:) } else { sel!(selectThread:) },
                    if state.archived {
                        self.selected_saved.get() == Some(index)
                    } else {
                        is_current || moved_here.is_some()
                    },
                ),
            };
            let active = state.sidebar_open.as_ref().map_or(current, |open| {
                let linked_socket = match chat.target {
                    Target::Linked(index) => Some(linked[index].catalog.socket.as_path()),
                    _ => None,
                };
                open.target.matches(chat.thread, chat.project.map_or(state.projects.current(), |project| &project.folder), linked_socket)
            });
            if current && active && !state.archived {
                selected = Some((position, embedded.as_ref().map_or(state.chat.id, |(_, _, view, _)| *view)));
            }
            row.title.setTag(index as isize);
            unsafe { row.title.setAction(Some(action)) };
            let title = chat.title.split_whitespace().collect::<Vec<_>>().join(" ");
            let status = chat.thread.filter(|_| !matches!(chat.target, Target::Linked(_)))
                .map(|id| state.chat_statuses.status(id)).unwrap_or_default();
            status.update_dot(&row.status_dot, &row.spinner);
            let prefix = if chat.pinned { "★  " } else { "" };
            row.name.setStringValue(&NSString::from_str(&format!("{prefix}{title}")));
            let mut description = title.clone();
            let location = match chat.target {
                Target::Linked(index) => Some(format!("On {}", linked[index].catalog.host)),
                _ => moved_here.map(|(_, _, _, host)| format!("On {host}"))
                    .or_else(|| owner.as_ref().map(|owner| format!("On {}", owner.name))),
            };
            let subtitle = match (chat.project, location.as_deref().or_else(|| chat.handoff_label())) {
                (Some(project), Some(handoff)) => Some(format!("{handoff} · {}", project.name)),
                (Some(project), None) => Some(project.name.clone()),
                (None, Some(handoff)) => Some(handoff.to_owned()),
                (None, None) => None,
            };
            row.project.setHidden(subtitle.is_none());
            let y = ROW * position as f64;
            let actions_visible = chat.thread.is_some();
            let title_width = width - if actions_visible { 57. } else { 32. };
            row.actions.setFrame(rect(width - 29., y + 1., 25., ROW - 4.));
            row.actions.setTag(position as isize);
            row.actions.setHidden(!actions_visible);
            row.actions.setAccessibilityLabel(Some(&NSString::from_str(&format!("Actions for {title}"))));
            row.project.setFrame(rect(24., y + 16., title_width, 14.));
            row.title.setFrame(rect(0., y, width, ROW - 2.));
            row.name.setFrame(rect(24., y + if subtitle.is_some() { 0. } else { 6. }, title_width, 18.));
            if let Some(subtitle) = subtitle {
                row.project.setStringValue(&NSString::from_str(&subtitle));
                description.push_str(", ");
                description.push_str(&subtitle);
            }
            if chat.pinned {
                description.push_str(", pinned");
            }
            if let Some(label) = status.label() {
                description.push_str(", ");
                description.push_str(label);
            }
            let tip = chat.project.map(|project| format!("{description}\n{}", project.folder.display()));
            row.title.setToolTip(Some(&NSString::from_str(tip.as_deref().unwrap_or(&description))));
            row.title
                .setAccessibilityLabel(Some(&NSString::from_str(&description)));
            row.title.setAccessibilitySelected(active);
            row.fill.setHidden(!active);
        }
        drop(rows);
        *self.linked.borrow_mut() = linked;
        self.set_actions_enabled(state.connected && !state.waiting);
        let selected_id = selected.map(|(_, id)| id);
        if self.revealed.replace(selected_id) != selected_id
            && let Some((index, _)) = selected
        {
            self.document
                .scrollRectToVisible(rect(0., ROW * index as f64, width, ROW));
        }
    }

    pub(super) fn select_saved(&self, selected: Option<usize>) {
        self.selected_saved.set(selected);
    }

    pub(super) fn selected_saved(&self) -> Option<usize> {
        self.selected_saved.get()
    }

    pub(super) fn linked_chat(&self, index: usize) -> Option<LinkedChat> {
        self.linked.borrow().get(index).cloned()
    }

    pub(super) fn linked_chat_count(&self) -> usize {
        self.linked.borrow().len()
    }

    pub(super) fn row_title(&self, position: usize) -> Option<Retained<NSButton>> {
        self.rows.borrow().get(position).map(|row| row.title.clone())
    }

    fn request_linked_page(&self, catalog: LinkedCatalog, request: u64, query: ThreadQuery) -> bool {
        if self.linked_in_flight.get() >= PROJECT_REQUESTS { return false; }
        let Some(controller) = self.controller.load() else { return false; };
        let target = MainThreadBound::new(Weak::new(&*controller), controller.mtm());
        let started = std::thread::Builder::new().name("kraken-linked-catalog".into()).spawn(move || {
            let result = catalog.page(query);
            DispatchQueue::main().exec_async(move || {
                let main = MainThreadMarker::new().expect("main dispatch queue");
                if let Some(controller) = target.get(main).load() {
                    controller.update(|state| {
                        let in_flight = &state.views.threads.linked_in_flight;
                        in_flight.set(in_flight.get() - 1);
                        let applied = state.all_project_chats.as_mut().is_some_and(|all| all.apply(request, result));
                        state.request_project_chat_pages();
                        if applied { state.show_threads(); }
                    });
                }
            });
        }).is_ok();
        if started {
            self.linked_in_flight.set(self.linked_in_flight.get() + 1);
        }
        started
    }

    pub(super) fn set_actions_enabled(&self, enabled: bool) {
        for row in self.rows.borrow().iter() {
            row.actions.setEnabled(enabled);
        }
    }

    pub(super) fn is_near_end(&self) -> bool {
        let visible = self.scroll.documentVisibleRect();
        visible.size.height > 0. && self.document.bounds().max().y - visible.max().y <= ROW
    }

    pub(super) fn scroll_to_top(&self) {
        let clip = self.scroll.contentView();
        clip.scrollToPoint(NSPoint::new(0., 0.));
        self.scroll.reflectScrolledClipView(&clip);
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_row(&self, index: usize, subtitle: &str, routes_to_owner: bool) -> Retained<NSButton> {
        let rows = self.rows.borrow();
        let mut matching = rows.iter().filter(|row| row.title.tag() == index as isize
            && row.title.action() != Some(sel!(showChat:)));
        let row = matching.next().expect("saved chat sidebar row");
        assert!(matching.next().is_none(), "the chat should have one row");
        assert_eq!(row.project.isHidden(), subtitle.is_empty());
        if !subtitle.is_empty() {
            assert_eq!(row.project.stringValue().to_string(), subtitle);
        }
        let action = if routes_to_owner { sel!(selectThreadOnOwner:) } else { sel!(selectThread:) };
        assert_eq!(row.title.action(), Some(action));
        row.title.clone()
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_linked_row(&self, thread: &str) -> Option<Retained<NSButton>> {
        let linked = self.linked.borrow();
        let mut matches = linked.iter().enumerate().filter(|(_, row)| row.chat.id == thread);
        let (index, _) = matches.next()?;
        assert!(matches.next().is_none(), "the linked chat should have one row");
        self.rows.borrow().iter().find(|row| row.title.tag() == index as isize
            && row.title.action() == Some(sel!(selectLinkedThread:)))
            .map(|row| row.title.clone())
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_actions(&self, title: &NSButton) -> Retained<NSButton> {
        let rows = self.rows.borrow();
        let actions = &rows.iter().find(|row| std::ptr::eq(&*row.title, title)).unwrap().actions;
        assert!(!actions.isHidden() && actions.isEnabled());
        actions.clone()
    }

    #[cfg(debug_assertions)]
    pub(super) fn fixture_hit_row(&self, title: &NSButton) {
        let frame = title.frame();
        let parent = unsafe { self.document.superview() }.expect("sidebar clip view");
        for point in [
            NSPoint::new(2., frame.origin.y + 14.),
            NSPoint::new(38., frame.origin.y + 23.),
            NSPoint::new(frame.max().x - 2., frame.origin.y + 14.),
        ] {
            let point = self.document.convertPoint_toView(point, Some(&parent));
            let hit = self.document.hitTest(point).expect("sidebar row hit");
            assert_eq!(&*hit, title.as_ref());
        }
        let actions = self.fixture_actions(title);
        let frame = actions.frame();
        let point = self.document.convertPoint_toView(NSPoint::new(frame.mid().x, frame.mid().y), Some(&parent));
        let hit = self.document.hitTest(point).expect("sidebar actions hit");
        assert_eq!(&*hit, actions.as_ref());
    }
}

#[cfg(debug_assertions)]
pub(super) fn record_chat_menu(window: &super::NSWindow, path: &Path, open: impl FnOnce()) -> Vec<(String, String)> {
    use super::{MainThreadBound, NSEventTrackingRunLoopMode, NSMenuDidBeginTrackingNotification, NSTimer};
    use objc2_foundation::NSRunLoop;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};

    let menu_items = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&menu_items);
    let menu_image = path.with_extension("menu.png");
    let window_level = window.level();
    let observer = block2::RcBlock::new(move |notification: NonNull<super::NSNotification>| {
        let Some(main) = MainThreadMarker::new() else { return };
        let Some(menu) = unsafe { notification.as_ref() }.object().and_then(|object| object.downcast::<NSMenu>().ok()) else { return };
        recorded.lock().expect("fixture menu items").extend(menu.itemArray().iter().filter_map(|item| {
            Controller::fixture_chat_action_thread(&item)
                .map(|target| (item.title().to_string(), target))
        }));
        let menu = MainThreadBound::new(menu, main);
        let menu_image = menu_image.clone();
        let close = block2::RcBlock::new(move |_: NonNull<NSTimer>| {
            if let Some(main) = MainThreadMarker::new() {
                if let Some(popup) = super::NSApplication::sharedApplication(main).windows().iter()
                    .find(|window| window.isVisible() && window.level() > window_level)
                {
                    super::capture(&popup, &menu_image);
                }
                menu.get(main).cancelTrackingWithoutAnimation();
            }
        });
        // Wait until AppKit has entered its menu-tracking loop before canceling.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(0.2, false, &close);
            let run_loop = NSRunLoop::currentRunLoop();
            run_loop.addTimer_forMode(&timer, NSEventTrackingRunLoopMode);
            if let Some(mode) = run_loop.currentMode() {
                run_loop.addTimer_forMode(&timer, &mode);
            }
        }
    });
    let center = NSNotificationCenter::defaultCenter();
    let observation = unsafe { center.addObserverForName_object_queue_usingBlock(
        Some(NSMenuDidBeginTrackingNotification), None, None, &observer,
    ) };
    open();
    unsafe { center.removeObserver((*observation).as_ref()) };
    std::mem::take(&mut *menu_items.lock().expect("fixture menu items"))
}

#[cfg(debug_assertions)]
pub(super) fn verify_accessible_chat_menu(controller: &Controller, window: &super::NSWindow, path: &Path) {
    use serde_json::json;
    let (row, thread) = {
        let ivars = controller.ivars().0.borrow();
        let state = ivars.as_ref().expect("fixture window");
        let rows = state.views.threads.rows.borrow();
        let row = rows.iter().find(|row| row.title.isAccessibilitySelected())
            .expect("the opened chat has a selected row").title.clone();
        (row, state.active_thread.clone().expect("fixture chat"))
    };
    assert!(controller.row_chat_menu(&row).is_some(), "the same row offers a pointer menu");
    let can_focus = window.makeFirstResponder(Some(&row));
    let allowed = unsafe { row.isAccessibilitySelectorAllowed(sel!(accessibilityPerformShowMenu)) };
    let mut opened = false;
    let menu = record_chat_menu(window, path, || opened = row.accessibilityPerformShowMenu());
    row.setEnabled(false);
    let disabled_opens_menu = row.accessibilityPerformShowMenu();
    row.setEnabled(true);
    let report = json!({
        "label": row.accessibilityLabel().map(|value| value.to_string()),
        "role": row.accessibilityRole().map(|value| value.to_string()),
        "selected": row.isAccessibilitySelected(),
        "can_focus": can_focus,
        "show_menu_allowed": allowed,
        "show_menu_performed": opened,
        "disabled_row_can_open_menu": disabled_opens_menu,
        "all_actions_target_the_selected_chat": !menu.is_empty() && menu.iter().all(|entry| entry.1 == thread),
        "menu": menu,
    });
    std::fs::write(path.with_extension("json"), serde_json::to_vec_pretty(&report).unwrap()).expect("accessibility report");
    assert!(can_focus && allowed && opened && !disabled_opens_menu);
    assert_eq!(report["role"], "AXButton");
    assert_eq!(report["all_actions_target_the_selected_chat"], true);
    assert!(menu.iter().any(|(name, _)| name == "Rename Chat…"));
}

#[cfg(debug_assertions)]
pub(super) fn capture_all_projects_fixture(controller: &Controller) {
    use super::State;
    use std::time::Instant;

    let wait = |step: &str, ready: &dyn Fn(&State) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            {
                let mut ivars = controller.ivars().0.borrow_mut();
                let state = ivars.as_mut().expect("fixture window");
                assert!(state.poll(controller).is_none());
                if ready(state) { return; }
                assert!(Instant::now() < deadline, "{step} stalled with chat {:?}, active {:?}, waiting {}, status {}",
                    state.chat.thread, state.active_thread, state.waiting, state.status_text.borrow().as_str());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait("Opening Studio", &|state| state.connected && !state.waiting && state.chat.thread.as_deref() == Some("studio-recent"));
    let (scope, output, window) = {
        let mut ivars = controller.ivars().0.borrow_mut();
        let state = ivars.as_mut().unwrap();
        state.views.input.setString(&NSString::from_str("Keep this Studio draft"));
        (state.views.chat_scope.clone(), state.snapshot.take().unwrap(), state.views.window.clone())
    };
    scope.selectItemAtIndex(1);
    controller.select_chat_scope(sel!(selectChatScope:), &scope);
    wait("Loading all projects", &|state| state.all_project_chats.as_ref().is_some_and(|all| !all.loading() && all.rows().count() == 4));
    assert!(super::capture(&window, &output));
    let sidebar = unsafe { scope.superview() }.expect("chat scope sidebar");
    assert!(super::capture_view(&sidebar, &output.with_extension("sidebar.png")));

    let search = |text: &str| {
        let ivars = controller.ivars().0.borrow();
        ivars.as_ref().unwrap().views.search.setStringValue(&NSString::from_str(text));
        drop(ivars);
        controller.search_threads(sel!(searchThreads:), None);
    };
    search("older Codex");
    wait("Searching first pages", &|state| state.all_project_chats.as_ref().is_some_and(|all| !all.loading() && all.rows().count() == 0));
    controller.update(State::load_more_chats);
    wait("Loading next project pages", &|state| state.all_project_chats.as_ref().is_some_and(|all| !all.loading() && all.rows().count() == 2));
    let open = |id: &str, from_menu: bool| {
        let ivars = controller.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        let all = state.all_project_chats.as_ref().unwrap();
        let index = all.rows().position(|(_, row)| row.id == id).expect("listed saved chat") as isize;
        let rows = state.views.threads.rows.borrow();
        let button = rows.iter().find(|row| row.title.tag() == index && row.title.action() == Some(sel!(selectThread:)))
            .expect("native saved chat row").title.clone();
        drop(rows);
        drop(ivars);
        if from_menu {
            let menu = controller.row_chat_menu(&button).expect("native chat context menu");
            let item = menu.itemWithTitle(&NSString::from_str("Open Chat")).expect("Open Chat action");
            controller.perform_chat_action(&item);
        } else {
            unsafe { button.performClick(None) };
        }
        wait(id, &|state| !state.waiting && state.active_thread.as_deref() == Some(id));
    };
    open("lab-older", false);
    {
        let ivars = controller.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(state.projects.current().ends_with("lab"));
        assert_eq!(state.views.input.string().to_string(), "Lab draft saved earlier");
        assert_eq!(state.search, "older Codex");
        assert!(state.views.transcript.string().to_string().contains("Saved response for lab-older."));
    }
    assert!(super::capture(&window, &output.with_extension("lab.png")));
    search("Claude");
    wait("Finding Claude history", &|state| state.all_project_chats.as_ref().is_some_and(|all| !all.loading() && all.rows().count() == 2));
    let claude_id = {
        let ivars = controller.ivars().0.borrow();
        let all = ivars.as_ref().unwrap().all_project_chats.as_ref().unwrap();
        all.rows().find(|(project, _)| project.folder.ends_with("studio")).unwrap().1.id.clone()
    };
    let change = |name: &str| {
        let (title, actions) = {
            let ivars = controller.ivars().0.borrow();
            let state = ivars.as_ref().unwrap();
            let index = state.all_project_chats.as_ref().unwrap().rows().position(|(_, row)| row.id == claude_id).unwrap();
            let title = state.views.threads.fixture_row(index, "Studio", false);
            let actions = state.views.threads.fixture_actions(&title);
            (title, actions)
        };
        if name == "Archive Chat" {
            let items = record_chat_menu(&window, &output.with_extension("archive.png"), || unsafe { actions.performClick(None) });
            assert!(items.iter().any(|(label, id)| label == name && *id == claude_id));
            assert!(items.iter().all(|(label, id)| label != "Delete Chat…" && *id == claude_id));
        }
        let menu = controller.row_chat_menu(&title).unwrap();
        let item = menu.itemWithTitle(&NSString::from_str(name)).expect("Claude lifecycle action");
        controller.perform_chat_action(&item);
    };
    change("Archive Chat");
    wait("Archiving another project's Claude chat", &|state| !state.waiting && state.all_project_chats.as_ref()
        .is_some_and(|all| !all.loading() && all.rows().all(|(_, row)| row.id != claude_id)));
    controller.toggle_archives(sel!(toggleArchives:), None);
    wait("Finding the archived Claude chat", &|state| state.all_project_chats.as_ref()
        .is_some_and(|all| !all.loading() && all.rows().any(|(_, row)| row.id == claude_id)));
    assert!(super::capture_view(&sidebar, &output.with_extension("archived-sidebar.png")));
    change("Restore from Archive");
    wait("Restoring the Claude chat", &|state| !state.waiting && state.all_project_chats.as_ref()
        .is_some_and(|all| !all.loading() && all.rows().all(|(_, row)| row.id != claude_id)));
    controller.toggle_archives(sel!(toggleArchives:), None);
    wait("Finding the restored Claude chat", &|state| state.all_project_chats.as_ref()
        .is_some_and(|all| !all.loading() && all.rows().any(|(_, row)| row.id == claude_id)));
    assert_eq!(controller.ivars().0.borrow().as_ref().unwrap().views.input.string().to_string(), "Lab draft saved earlier");
    open(&claude_id, false);
    search("studio recent");
    wait("Finding Studio chat", &|state| state.all_project_chats.as_ref().is_some_and(|all| !all.loading() && all.rows().count() == 1));
    open("studio-recent", true);
    assert_eq!(controller.ivars().0.borrow().as_ref().unwrap().views.input.string().to_string(), "Keep this Studio draft");
    controller.update(|state| {
        let source = "studio-recent";
        state.current_project_threads_mut().unwrap().iter_mut().find(|row| row.id == source).unwrap().pinned = true;
        state.accept_provider_switch(source.into(), "fixture-new-provider-chat", state.chat.options.clone());
        assert!(state.current_project_threads().iter().any(|row| row.id == "fixture-new-provider-chat" && row.pinned));
        assert_eq!(state.pin_after_switch.get("fixture-new-provider-chat").map(|workspace| workspace.as_path()), Some(state.projects.current()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::window_chat_status::ChatStatus;

    fn saved(id: &str, pinned: bool) -> ThreadSummary {
        ThreadSummary { id: id.into(), title: format!("{id} chat"), pinned, updated_at: None, codex_handoff: None }
    }

    #[test]
    fn lists_the_current_chat_only_until_it_is_saved() {
        let mut current = ChatState::blank("/fixture".into());
        let threads = [saved("shared", true), saved("saved", false)];
        let statuses = ChatStatuses::default();
        let rows = chat_rows(&current, &threads, &statuses, false, false, "", None, &[]);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].target, Target::Current);
        assert_eq!(rows[1].target, Target::Saved(0));
        current.thread = Some("shared".into());
        let rows = chat_rows(&current, &threads, &statuses, false, false, "", None, &[]);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.target != Target::Current));
        assert_eq!(
            chat_rows(&current, &threads, &statuses, true, false, "", None, &[])[0].target,
            Target::Saved(0)
        );
    }

    #[test]
    fn an_unsaved_chat_does_not_hide_the_last_saved_chat_on_a_full_project_page() {
        let current = ChatState::blank("/fixture".into());
        let mut all = AllProjectChats::new(&[Project { folder: "/fixture".into(), name: "Fixture".into() }]);
        let page = &mut all.projects[0];
        page.rows = (0..VISIBLE_PAGE).map(|index| saved(&format!("thread-{index}"), false)).collect();
        page.state = PageState::Done;
        let rows = chat_rows(&current, &[], &ChatStatuses::default(), false, false, "", Some(&all), &[]);
        assert_eq!(rows.len(), VISIBLE_PAGE + 1);
        assert_eq!(rows.last().unwrap().target, Target::Saved(VISIBLE_PAGE - 1));
    }

    #[test]
    fn live_activity_preserves_row_targets_and_archive_order() {
        let mut current = ChatState::blank("/fixture".into());
        let mut threads = [saved("claude-newer", false), saved("codex-older", false)];
        threads[0].updated_at = Some(200);
        threads[1].updated_at = Some(100);
        current.thread = Some(threads[0].id.clone());
        let mut statuses = ChatStatuses::default();
        let first = |statuses: &ChatStatuses, archived| {
            chat_rows(&current, &threads, statuses, archived, false, "", None, &[])[0].target
        };
        assert_eq!(first(&statuses, false), Target::Saved(0));
        statuses.start(threads[1].id.clone());
        assert_eq!(first(&statuses, false), Target::Saved(1));
        statuses.finish(&threads[1].id, false);
        assert_eq!(statuses.status(&threads[1].id), ChatStatus::FinishedUnread);
        assert_eq!(first(&statuses, false), Target::Saved(1));
        assert!(statuses.mark_viewed(&threads[1].id));
        assert_eq!(first(&statuses, false), Target::Saved(1));
        assert_eq!(first(&statuses, true), Target::Saved(0));
    }
}
