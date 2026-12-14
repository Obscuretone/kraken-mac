use super::*;
use window_installations::LinkedChat;

#[derive(Clone)]
pub(super) enum SidebarTarget {
    Saved(PathBuf, ThreadSummary, bool),
    Linked(LinkedChat),
}

impl SidebarTarget {
    fn chat(&self) -> &ThreadSummary {
        match self {
            Self::Saved(_, chat, _) => chat,
            Self::Linked(row) => &row.chat,
        }
    }

    pub(super) fn title(&self) -> &str {
        &self.chat().title
    }

    pub(super) fn matches(
        &self,
        thread: Option<&str>,
        workspace: &Path,
        socket: Option<&Path>,
    ) -> bool {
        thread == Some(&self.chat().id)
            && match self {
                Self::Saved(folder, _, _) => socket.is_none() && folder == workspace,
                Self::Linked(row) => {
                    socket == Some(&row.catalog.socket) && row.catalog.project.folder == workspace
                }
            }
    }

    fn same_chat(&self, other: &Self) -> bool {
        match other {
            Self::Saved(workspace, chat, _) => self.matches(Some(&chat.id), workspace, None),
            Self::Linked(row) => self.matches(
                Some(&row.chat.id),
                &row.catalog.project.folder,
                Some(&row.catalog.socket),
            ),
        }
    }
}

enum LoadPhase {
    Queued,
    Loading,
    Failed(String),
}

pub(super) struct SidebarOpen {
    pub(super) target: SidebarTarget,
    phase: LoadPhase,
    local_chat: Option<u64>,
}

impl SidebarOpen {
    #[cfg(debug_assertions)]
    pub(super) fn failure(&self) -> Option<&str> {
        match &self.phase {
            LoadPhase::Failed(reason) => Some(reason),
            _ => None,
        }
    }
}

pub(super) struct ChatLoadingView {
    panel: Retained<NSBox>,
    heading: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    retry: Retained<NSButton>,
}

impl ChatLoadingView {
    pub(super) fn new(controller: &Controller, root: &NSView) -> Self {
        let mtm = controller.mtm();
        let size = root.bounds().size;
        let top = size.height - 108.;
        let color = chat_background_color();
        let panel = panel(mtm, rect(0., 0., size.width, top), &color, 0., root);
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        let top_margin = NSAutoresizingMaskOptions::ViewMinYMargin;
        panel.setAutoresizingMask(width | height);
        panel.setHidden(true);
        let content = panel.contentView().expect("chat loading panel");
        let heading = label(
            mtm,
            "",
            rect(278., top - 60., size.width - 316., 27.),
            &content,
        );
        heading.setFont(Some(&semibold(17.)));
        heading.setAutoresizingMask(top_margin | width);
        let detail = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
        detail.setFrame(rect(280., top - 151., size.width - 320., 80.));
        detail.setAutoresizingMask(top_margin | width);
        detail.setTextColor(Some(&NSColor::secondaryLabelColor()));
        detail.setSelectable(true);
        content.addSubview(&detail);
        let retry = button(
            mtm,
            "Retry",
            rect(274., top - 124., 76., 30.),
            controller,
            sel!(retrySidebarChat:),
            &content,
        );
        retry.setAutoresizingMask(top_margin);
        Self {
            panel,
            heading,
            detail,
            retry,
        }
    }

    pub(super) fn show(&self, open: Option<&SidebarOpen>) {
        self.panel.setHidden(open.is_none());
        let Some(open) = open else {
            return;
        };
        let (title, detail) = match &open.phase {
            LoadPhase::Queued => (
                "Loading chat…",
                "Waiting for the current request to finish.",
            ),
            LoadPhase::Loading => ("Loading chat…", ""),
            LoadPhase::Failed(reason) => ("Couldn’t open chat", reason.as_str()),
        };
        self.heading.setStringValue(&NSString::from_str(title));
        self.detail.setStringValue(&NSString::from_str(detail));
        self.detail.setToolTip(
            (!detail.is_empty())
                .then(|| NSString::from_str(detail))
                .as_deref(),
        );
        // Size the detail from its top edge so short errors keep Retry nearby.
        let top = self.heading.frame().origin.y - 7.;
        let mut frame = self.detail.frame();
        let bounds = NSSize::new(frame.size.width, 160.);
        frame.size.height = self
            .detail
            .cell()
            .expect("chat load detail")
            .cellSizeForBounds(NSRect::new(NSPoint::ZERO, bounds))
            .height
            .ceil();
        frame.origin.y = top - frame.size.height;
        self.detail.setFrame(frame);
        let mut retry = self.retry.frame();
        retry.origin.y = frame.origin.y - 41.;
        self.retry.setFrame(retry);
        self.retry
            .setHidden(!matches!(open.phase, LoadPhase::Failed(_)));
    }
}

impl State {
    pub(super) fn cancel_sidebar_open(&mut self) {
        if self.sidebar_open.take().is_some() {
            self.owner_open_request += 1;
            self.show_chat_header();
        }
    }

    pub(super) fn sidebar_open_failed(&mut self, message: &str) {
        if let Some(open) = &mut self.sidebar_open {
            open.phase = LoadPhase::Failed(message.to_owned());
            self.show_chat_header();
        }
    }

    pub(super) fn sidebar_local_loading(&self) -> bool {
        self.sidebar_open.as_ref().is_some_and(|open| {
            open.local_chat == Some(self.chat.id) && matches!(open.phase, LoadPhase::Loading)
        })
    }

    pub(super) fn finish_sidebar_history(&mut self) {
        if self
            .sidebar_open
            .as_ref()
            .is_some_and(|open| open.local_chat == Some(self.chat.id))
        {
            self.cancel_sidebar_open();
        }
    }

    pub(super) fn sidebar_disconnect_reason(&self) -> String {
        self.projects.remote_host().map_or_else(
            || "The Kraken backend is disconnected. Retry when it reconnects.".into(),
            |host| format!("Kraken is disconnected from {host}. Reconnect and retry."),
        )
    }
}

impl Controller {
    pub(super) fn select_sidebar_saved(&self, sender: &NSButton, on_owner: bool) {
        let Ok(index) = usize::try_from(sender.tag()) else {
            return;
        };
        let target = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars.as_ref() else {
                return;
            };
            let Some((workspace, chat)) = state.sidebar_thread(index) else {
                return;
            };
            if state.archived {
                state.views.threads.select_saved(Some(index));
                state.show_threads();
                state.status("Choose Restore from Archive in the chat’s ••• menu to reopen it.");
                return;
            }
            SidebarTarget::Saved(workspace.to_owned(), chat.clone(), on_owner)
        };
        self.queue_sidebar_chat(target);
    }

    pub(super) fn queue_sidebar_chat(&self, target: SidebarTarget) {
        if self
            .ivars()
            .0
            .borrow()
            .as_ref()
            .and_then(|state| state.sidebar_open.as_ref())
            .is_some_and(|open| {
                !matches!(open.phase, LoadPhase::Failed(_)) && open.target.same_chat(&target)
            })
        {
            return;
        }
        window_installations::dismiss_embedded_chat(self);
        self.update(|state| {
            state.owner_open_request += 1;
            state.sidebar_open = Some(SidebarOpen {
                target,
                phase: LoadPhase::Queued,
                local_chat: None,
            });
            state.show_scheduled(false);
            state.show_chat_header();
        });
        self.advance_sidebar_chat();
    }

    pub(super) fn retry_sidebar_chat(&self) {
        self.update(|state| {
            if let Some(open) = &mut state.sidebar_open {
                open.phase = LoadPhase::Queued;
                open.local_chat = None;
                state.owner_open_request += 1;
                state.show_chat_header();
            }
        });
        self.advance_sidebar_chat();
    }

    pub(super) fn advance_sidebar_chat(&self) {
        if !self.ivars().0.borrow().as_ref().is_some_and(|state| {
            state
                .sidebar_open
                .as_ref()
                .is_some_and(|open| matches!(open.phase, LoadPhase::Queued))
                && !state.waiting
                && state.pending_prompt.is_none()
        }) {
            return;
        }
        let mut remote = None;
        self.update(|state| {
            let open = state.sidebar_open.as_mut().expect("queued sidebar chat");
            open.phase = LoadPhase::Loading;
            match open.target.clone() {
                SidebarTarget::Saved(workspace, chat, false) => {
                    if !state.connected {
                        state.sidebar_open_failed(&state.sidebar_disconnect_reason());
                    } else if state.open_chat_in(workspace, chat) {
                        if state.waiting {
                            state.sidebar_open.as_mut().expect("queued chat").local_chat =
                                Some(state.chat.id);
                            state.show_chat_header();
                        } else {
                            state.cancel_sidebar_open();
                        }
                    } else {
                        let reason = state.status_text.borrow().clone();
                        state.sidebar_open_failed(&reason);
                    }
                }
                target => {
                    remote = Some(target);
                    state.show_chat_header();
                }
            }
        });
        if let Some(target) = remote {
            window_installations::open_sidebar_chat(self, target);
        }
    }
}

#[cfg(debug_assertions)]
pub(super) fn verify_fixture(controller: &Controller) {
    let wait = |condition: &dyn Fn(&State) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            controller.update(|state| assert!(state.poll(controller).is_none()));
            controller.advance_sidebar_chat();
            let ivars = controller.ivars().0.borrow();
            let state = ivars.as_ref().expect("sidebar fixture");
            if condition(state) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "sidebar load stalled: {}",
                state.status_text.borrow()
            );
            drop(ivars);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&|state| state.connected && !state.waiting && state.threads.len() == 2);
    let row = |id: &str| {
        let ivars = controller.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        let index = state.threads.iter().position(|chat| chat.id == id).unwrap();
        state.views.threads.fixture_row(index, "", false)
    };
    let click = |id| {
        let row = row(id);
        assert!(row.isEnabled());
        unsafe { row.performClick(None) };
    };
    let check = |title, heading| {
        let ivars = controller.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert_eq!(state.views.chat_title.stringValue().to_string(), title);
        assert!(state.views.window.title().to_string().starts_with(title));
        assert_eq!(
            state.views.chat_loading.heading.stringValue().to_string(),
            heading,
            "{}",
            state.views.chat_loading.detail.stringValue()
        );
        assert!(!state.views.chat_loading.panel.isHidden());
        assert!(!state.can_send());
    };
    let (window, output, workspace) = {
        let mut ivars = controller.ivars().0.borrow_mut();
        let state = ivars.as_mut().unwrap();
        state
            .views
            .threads
            .fixture_hit_row(&row_for_fixture(state, "fixture-older"));
        state
            .views
            .input
            .setString(&NSString::from_str("Keep this draft while browsing"));
        (
            state.views.window.clone(),
            state.snapshot.take().unwrap(),
            state.projects.current().to_owned(),
        )
    };
    click("fixture-older");
    check("Bravo sidebar chat", "Loading chat…");
    assert!(capture(&window, &output.with_extension("loading.png")));
    std::fs::write(workspace.join(".fixture-sidebar-first-respond"), "").unwrap();
    wait(&|state| {
        state
            .sidebar_open
            .as_ref()
            .and_then(SidebarOpen::failure)
            .is_some()
    });
    check("Bravo sidebar chat", "Couldn’t open chat");
    let retry = {
        let ivars = controller.ivars().0.borrow();
        let state = ivars.as_ref().unwrap();
        assert!(
            state
                .views
                .chat_loading
                .detail
                .stringValue()
                .to_string()
                .contains("The saved chat history file is temporarily unavailable.")
        );
        assert!(row_for_fixture(state, "fixture-older").isAccessibilitySelected());
        state.views.chat_loading.retry.clone()
    };
    assert!(capture(&window, &output));
    std::fs::write(workspace.join(".fixture-sidebar-ready"), "").unwrap();
    unsafe { retry.performClick(None) };
    check("Bravo sidebar chat", "Loading chat…");
    // Select another row before the retry finishes.
    click("fixture-thread");
    check("Alpha sidebar chat", "Loading chat…");
    std::fs::write(workspace.join(".fixture-sidebar-retry-respond"), "").unwrap();
    wait(&|state| {
        state.sidebar_open.is_none() && state.active_thread.as_deref() == Some("fixture-thread")
    });
    click("fixture-older");
    wait(&|state| {
        state.sidebar_open.is_none() && state.active_thread.as_deref() == Some("fixture-older")
    });
    assert!(capture(&window, &output.with_extension("loaded.png")));
    controller.update(|state| state.connected = false);
    click("fixture-thread");
    check("Alpha sidebar chat", "Couldn’t open chat");
    controller.update(|state| state.connected = true);
    unsafe { retry.performClick(None) };
    wait(&|state| {
        state.sidebar_open.is_none() && state.active_thread.as_deref() == Some("fixture-thread")
    });
    controller.show_chat(sel!(showChat:), None);
    let ivars = controller.ivars().0.borrow();
    let state = ivars.as_ref().unwrap();
    assert_eq!(
        state.parked.get(&(workspace, None)).unwrap().draft.text,
        "Keep this draft while browsing"
    );
    println!(
        "Verified sidebar hit targets, loading, provider refusal, rapid selection, retry and disconnect."
    );
}

#[cfg(debug_assertions)]
fn row_for_fixture(state: &State, id: &str) -> Retained<NSButton> {
    let index = state.threads.iter().position(|chat| chat.id == id).unwrap();
    state.views.threads.fixture_row(index, "", false)
}
