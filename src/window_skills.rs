use super::*;
use crate::engine::{ManagedSkill, ManagedSkillsUpdate, active_skill_overlaps};

pub(super) struct SkillsWindow {
    pub(super) window: Retained<NSWindow>,
    workspace: PathBuf,
    scroll: Retained<NSScrollView>,
    document: Retained<NSView>,
    reload: Retained<NSButton>,
    library: Retained<NSButton>,
    check: Retained<NSButton>,
    checked_chat: RefCell<Option<String>>,
    status: Retained<NSTextField>,
    rows: Vec<SkillRow>,
    pending: bool,
}

struct SkillRow {
    skill: ManagedSkill,
    toggle: Retained<NSButton>,
    overlap: Retained<NSTextField>,
    detail: Retained<NSTextField>,
}

impl SkillsWindow {
    fn new(controller: &Controller, workspace: PathBuf) -> Self {
        let mtm = controller.mtm();
        let frame = rect(0., 0., 556., 464.);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Codex Skills"));
        let content = NSView::initWithFrame(NSView::alloc(mtm), frame);
        window.setContentView(Some(&content));
        let project = workspace
            .file_name()
            .unwrap_or(workspace.as_os_str())
            .to_string_lossy();
        let heading = label(mtm, &project, rect(16., 425., 194., 22.), &content);
        heading.setFont(Some(&semibold(17.)));
        heading.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        heading.setToolTip(Some(&NSString::from_str(&workspace.to_string_lossy())));
        let scope = label(
            mtm,
            "Changes apply to your Codex settings.",
            rect(16., 398., 276., 18.),
            &content,
        );
        scope.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let library = button(mtm, "Library…", rect(218., 416., 76., 30.), controller, sel!(openSkillLibrary:), &content);
        let reload = button(
            mtm,
            "Reload",
            rect(454., 416., 86., 30.),
            controller,
            sel!(reloadSkills:),
            &content,
        );
        let check = button(
            mtm,
            "Check connections",
            rect(300., 416., 146., 30.),
            controller,
            sel!(checkSkillConnections:),
            &content,
        );
        check.setEnabled(false);
        check.setToolTip(Some(&NSString::from_str(
            "Check dependency connections in the selected Codex chat.",
        )));
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(16., 48., 524., 342.));
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        let document = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 522., 340.));
        scroll.setDocumentView(Some(&document));
        content.addSubview(&scroll);
        let status = label(mtm, "", rect(16., 16., 524., 20.), &content);
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        window.center();
        Self {
            window,
            workspace,
            scroll,
            document,
            reload,
            library,
            check,
            checked_chat: RefCell::new(None),
            status,
            rows: Vec::new(),
            pending: false,
        }
    }

    fn message(&self, message: &str) {
        let message = NSString::from_str(message);
        self.status.setStringValue(&message);
        self.status.setToolTip(Some(&message));
    }

    fn set_pending(&mut self, pending: bool, editable: bool) {
        self.pending = pending;
        self.reload.setEnabled(!pending);
        self.library.setEnabled(!pending);
        self.check.setEnabled(false);
        for row in &self.rows {
            row.toggle.setEnabled(editable);
            set_checked(&row.toggle, row.skill.enabled);
        }
    }

    fn show_catalog(
        &mut self,
        controller: &Controller,
        skills: Vec<ManagedSkill>,
        unreadable: usize,
        overlaps_unreadable: bool,
    ) {
        let mtm = controller.mtm();
        let size = self.scroll.contentSize();
        let rows: Vec<_> = skills.into_iter().map(|skill| {
            let description = (!skill.description.trim().is_empty()).then(|| {
                fitted_markdown_preview(
                    mtm, &skill.description, size.width - 46., 120., "Skill description",
                )
            });
            let height = 74. + description.as_ref().map_or(0., |view| view.frame().size.height);
            (skill, description, height)
        }).collect();
        let height = rows.iter().map(|(_, _, height)| height).sum::<f64>().max(size.height);
        for view in self.document.subviews().iter() {
            view.removeFromSuperview();
        }
        self.rows.clear();
        self.document.setFrameSize(NSSize::new(size.width, height));
        let mut offset = height;
        for (index, (skill, description, row_height)) in rows.into_iter().enumerate() {
            offset -= row_height;
            let toggle = button(
                mtm,
                &skill.name,
                rect(12., offset + row_height - 27., size.width - 24., 23.),
                controller,
                sel!(toggleInstalledSkill:),
                &self.document,
            );
            toggle.setButtonType(NSButtonType::Switch);
            toggle.setFont(Some(&semibold(13.)));
            toggle.setTag(index as isize);
            toggle.setToolTip(Some(&NSString::from_str(&skill.path.to_string_lossy())));
            set_checked(&toggle, skill.enabled);
            if let Some(description) = description {
                description.setFrameOrigin(NSPoint::new(26., offset + 43.));
                self.document.addSubview(&description);
            }
            let detail = label(
                mtm,
                "",
                rect(32., offset + 21., size.width - 46., 17.),
                &self.document,
            );
            detail.setFont(Some(&NSFont::systemFontOfSize(11.)));
            detail.setTextColor(Some(&NSColor::secondaryLabelColor()));
            detail.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            if index > 0 {
                panel(
                    mtm,
                    rect(12., offset + row_height, size.width - 24., 1.),
                    &NSColor::separatorColor(),
                    0.,
                    &self.document,
                );
            }
            let overlap = label(
                mtm,
                "",
                rect(32., offset + 4., size.width - 46., 16.),
                &self.document,
            );
            overlap.setFont(Some(&semibold(11.)));
            overlap.setTextColor(Some(&NSColor::labelColor()));
            overlap.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            self.rows.push(SkillRow {
                skill,
                toggle,
                overlap,
                detail,
            });
        }
        self.show_connection_labels(false);
        let clip = self.scroll.contentView();
        clip.scrollToPoint(NSPoint::new(0., height - size.height));
        self.scroll.reflectScrolledClipView(&clip);
        self.set_pending(false, true);
        let has_overlap = self.update_overlaps();
        let mut notices = Vec::new();
        match (self.rows.is_empty(), unreadable) {
            (true, 0) => notices.push("No installed skills found for this project.".into()),
            (_, 0) => {}
            (_, 1) => notices.push("Codex could not load one skill.".into()),
            (_, count) => notices.push(format!("Codex could not load {count} skills.")),
        }
        if overlaps_unreadable {
            notices.push("Check .kraken-skill-overlaps.json.".into());
        }
        if has_overlap {
            notices.push("Turn off one of the skills to resolve an overlap.".into());
        }
        self.message(&notices.join(" "));
    }

    fn show_connection_labels(&self, checked: bool) {
        for row in &self.rows {
            let dependencies = row
                .skill
                .checked_dependencies
                .as_ref()
                .filter(|_| checked)
                .unwrap_or(&row.skill.dependencies);
            let dependencies = if dependencies.is_empty() {
                "No tool dependencies declared".into()
            } else {
                dependencies.join("  •  ")
            };
            let metadata = NSString::from_str(&format!("{} · {dependencies}", row.skill.scope));
            row.detail.setStringValue(&metadata);
            row.detail.setToolTip(Some(&metadata));
        }
    }

    fn clear_connection_check(&self) {
        if self.checked_chat.borrow_mut().take().is_some() {
            self.show_connection_labels(false);
            if !self.pending {
                self.message("");
            }
        }
    }

    fn update_overlaps(&self) -> bool {
        let labels = active_skill_overlaps(self.rows.iter().map(|row| &row.skill));
        let has_overlap = labels.iter().any(|label| !label.is_empty());
        for (row, label) in self.rows.iter().zip(labels) {
            let hint = NSString::from_str(&label);
            row.overlap.setStringValue(&hint);
            row.overlap.setToolTip(Some(&hint));
            row.overlap.setHidden(label.is_empty());
        }
        has_overlap
    }

    fn finish(&mut self, controller: &Controller, result: Result<ManagedSkillsUpdate, String>) {
        match result {
            Ok(ManagedSkillsUpdate::Catalog {
                skills,
                unreadable,
                overlaps_unreadable,
                checked_thread,
            }) => {
                let previous_check = self.checked_chat.borrow_mut().take();
                let checked = checked_thread.is_some() && previous_check == checked_thread;
                self.show_catalog(controller, skills, unreadable, overlaps_unreadable);
                if checked {
                    self.checked_chat.replace(checked_thread);
                    self.show_connection_labels(true);
                    self.message(
                        if self
                            .rows
                            .iter()
                            .any(|row| row.skill.checked_dependencies.is_some())
                        {
                            "Last connection check for the selected Codex chat."
                        } else {
                            "Codex did not report a connection status for these dependencies."
                        },
                    );
                } else if previous_check.is_some() {
                    self.message("Connections could not be verified. Check again to refresh.");
                }
            }
            Ok(ManagedSkillsUpdate::Changed {
                path,
                requested,
                effective,
            }) => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.skill.path == path) {
                    row.skill.enabled = effective;
                }
                self.set_pending(false, true);
                self.update_overlaps();
                self.message(match (requested == effective, effective) {
                    (true, true) => "Skill enabled.",
                    (true, false) => "Skill disabled.",
                    (false, true) => "Codex kept the skill enabled.",
                    (false, false) => "Codex kept the skill disabled.",
                });
            }
            Err(error) => {
                self.clear_connection_check();
                self.set_pending(false, false);
                self.message(&format!("{error} Reload to check the current settings."));
            }
        }
    }
}

fn set_checked(button: &NSButton, on: bool) {
    button.setState(if on {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
}

pub(super) fn capture_catalog(
    mtm: MainThreadMarker,
    workspace: &Path,
    skills: Vec<ManagedSkill>,
    unreadable: usize,
    overlaps_unreadable: bool,
    path: &Path,
) {
    let controller: Retained<Controller> = unsafe {
        msg_send![super(Controller::alloc(mtm).set_ivars(Ivars(RefCell::new(None)))), init]
    };
    let mut catalog = SkillsWindow::new(&controller, workspace.to_owned());
    catalog.window.setAppearance(
        NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }).as_deref(),
    );
    catalog.show_catalog(&controller, skills, unreadable, overlaps_unreadable);
    let description = catalog.document.subviews().iter()
        .find_map(|view| view.clone().downcast::<NSScrollView>().ok())
        .unwrap().documentView().unwrap().downcast::<NSTextView>().unwrap();
    assert!(description.string().to_string().contains("Run cargo check."));
    window_copy_fixture::verify_description(&description, "Verify", "setup", "guide");
    assert_eq!(catalog.rows[0].toggle.title().to_string(), "fixture-skill");
    assert_eq!(catalog.rows[0].toggle.state(), NSControlStateValueOn);
    assert!(catalog.rows[0].toggle.isEnabled());
    assert!(catalog.rows[0].skill.dependencies[0].contains("Matching server configured"));
    assert!(catalog.rows[1].skill.dependencies[0].contains("Fix skill declaration"));
    assert_eq!(catalog.rows[0].overlap.stringValue().to_string(), "Multiple enabled skills share this name");
    catalog.window.orderBack(None);
    assert!(window_copy_fixture::capture_popup_fixture(&catalog.window, path));
    catalog.window.orderOut(None);
}

impl State {
    fn skill_connection_thread(&self, workspace: &Path) -> Option<&str> {
        if !self.connected
            || self.codex_down.is_some()
            || self.archived
            || self.projects.current() != workspace
            || self.chat.workspace != workspace
            || self.active_thread != self.chat.thread
            || self.engine.as_ref().and_then(Engine::owner_workspace).is_some()
        {
            return None;
        }
        self.active_thread
            .as_deref()
            .filter(|thread| !claude_store::is_thread(thread))
    }

    pub(super) fn skill_library_workspace(&self) -> Option<PathBuf> {
        self.skills_window.as_ref()
            .filter(|panel| !panel.pending && self.projects.current() == panel.workspace)
            .map(|panel| panel.workspace.clone())
    }

    pub(super) fn add_skill_package(&mut self, workspace: PathBuf, package: kraken::skill_library::SkillPackage) {
        if self.skill_library_workspace().as_ref() != Some(&workspace) {
            self.status("Open the current project’s Skills window to add a package.");
            return;
        }
        let sent = self.request(Action::OwnerSkills {
            workspace,
            command: crate::engine::OwnerSkillsCommand::AddPackage { package: Box::new(package) },
            reply: None,
        }, "Adding skill package…");
        if let Some(panel) = &mut self.skills_window {
            panel.set_pending(sent, !sent);
            panel.message(if sent { "Adding skill package…" } else { "Could not add the package to this project." });
        }
    }

    pub(super) fn refresh_skill_connections(&self) {
        let Some(panel) = &self.skills_window else {
            return;
        };
        let thread = self.skill_connection_thread(&panel.workspace);
        if panel.checked_chat.borrow().as_deref() != thread {
            panel.clear_connection_check();
        }
        panel.check.setEnabled(
            thread.is_some() && !self.waiting && !panel.pending && !panel.rows.is_empty(),
        );
    }

    pub(super) fn clear_skill_connections(&self) {
        if let Some(panel) = &self.skills_window {
            panel.clear_connection_check();
        }
    }

    pub(super) fn check_skill_connections(&mut self) {
        let Some(panel) = self
            .skills_window
            .as_ref()
            .filter(|panel| panel.check.isEnabled())
        else {
            return;
        };
        let Some(thread) = self
            .skill_connection_thread(&panel.workspace)
            .map(str::to_owned)
        else {
            return;
        };
        panel.clear_connection_check();
        let workspace = panel.workspace.clone();
        let action = Action::CheckSkillConnections {
            workspace,
            thread: thread.clone(),
        };
        let sent = self.request(action, "Checking skill connections…");
        if let Some(panel) = &mut self.skills_window {
            panel.set_pending(sent, !sent);
            if sent {
                panel.checked_chat.replace(Some(thread));
            }
            panel.message(if sent {
                "Checking connections…"
            } else {
                "Could not check connections."
            });
        }
    }

    pub(super) fn open_skills(&mut self, controller: &Controller) {
        let workspace = self.projects.current().to_owned();
        if let Some(panel) = self.skills_window.as_ref().filter(|panel| panel.pending) {
            panel.window.makeKeyAndOrderFront(None);
            return;
        }
        if self
            .skills_window
            .as_ref()
            .is_none_or(|panel| panel.workspace != workspace)
        {
            if let Some(panel) = self.skills_window.take() {
                panel.window.orderOut(None);
            }
            self.skills_window = Some(SkillsWindow::new(controller, workspace));
        }
        let panel = self.skills_window.as_ref().expect("skills window");
        panel.window.makeKeyAndOrderFront(None);
        self.reload_skills();
    }

    pub(super) fn reload_skills(&mut self) {
        let Some(panel) = self.skills_window.as_ref().filter(|panel| !panel.pending) else {
            return;
        };
        let workspace = panel.workspace.clone();
        if self.projects.current() != workspace {
            panel.message("Open Skills from the current project to see its catalog.");
            return;
        }
        panel.clear_connection_check();
        let sent = self.request(Action::ManageSkills(workspace), "Loading Codex skills…");
        if let Some(panel) = &mut self.skills_window {
            panel.set_pending(sent, false);
            panel.message(if sent {
                "Loading skills…"
            } else {
                "Codex skills are unavailable."
            });
        }
    }

    pub(super) fn toggle_installed_skill(&mut self, sender: &NSButton) {
        let Some(panel) = self.skills_window.as_ref().filter(|panel| !panel.pending) else {
            return;
        };
        let Some(row) = usize::try_from(sender.tag())
            .ok()
            .and_then(|index| panel.rows.get(index))
            .filter(|row| std::ptr::eq(&*row.toggle, sender))
        else {
            return;
        };
        if self.projects.current() != panel.workspace {
            set_checked(sender, row.skill.enabled);
            panel.message("Open Skills from the current project to change a skill.");
            return;
        }
        panel.clear_connection_check();
        let enabled = sender.state() == NSControlStateValueOn;
        let action = Action::SetSkillEnabled {
            workspace: panel.workspace.clone(),
            path: row.skill.path.clone(),
            enabled,
        };
        let sent = self.request(action, "Saving Codex skill setting…");
        if let Some(panel) = &mut self.skills_window {
            panel.set_pending(sent, !sent);
            panel.message(if sent {
                "Saving skill setting…"
            } else {
                "Could not send the skill setting."
            });
        }
    }

    pub(super) fn finish_skills(
        &mut self,
        controller: &Controller,
        workspace: PathBuf,
        result: Result<ManagedSkillsUpdate, String>,
    ) {
        self.refresh_skill_connections();
        if let Some(panel) = self
            .skills_window
            .as_mut()
            .filter(|panel| panel.workspace == workspace)
        {
            panel.finish(controller, result);
        }
    }
}

/// Drives the real Project Actions item and per-path switches in the signed fixture.
pub(super) fn capture_fixture(controller: &Controller, path: &Path, connections: bool) {
    use std::time::{Duration, Instant};

    let wait_for = |ready: &dyn Fn(&State) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(18);
        loop {
            controller.tick();
            if controller.ivars().0.borrow().as_ref().is_some_and(ready) {
                break;
            }
            if Instant::now() >= deadline {
                let ivars = controller.ivars().0.borrow();
                let state = ivars.as_ref().unwrap();
                panic!(
                    "skill fixture timed out: {}",
                    state.views.status.stringValue()
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for(&|state| state.connected && !state.waiting);
    let menu = {
        let ivars = controller.ivars().0.borrow();
        ivars.as_ref().unwrap().views.project_actions.clone()
    };
    menu.selectItemWithTitle(&NSString::from_str("Manage Codex Skills…"));
    controller.project_action(sel!(projectAction:), None);
    let catalog_ready = |state: &State| {
        state
            .skills_window
            .as_ref()
            .is_some_and(|panel| !panel.pending && !panel.rows.is_empty())
    };
    wait_for(&catalog_ready);
    let snapshot = |path: &Path| {
        let ivars = controller.ivars().0.borrow();
        let window = &ivars
            .as_ref()
            .unwrap()
            .skills_window
            .as_ref()
            .unwrap()
            .window;
        let appearance = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua })
            .expect("Aqua appearance");
        window.setAppearance(Some(&appearance));
        let draw = block2::RcBlock::new(|| {
            let content = window.contentView().unwrap();
            content.setWantsLayer(true);
            let layer = content.layer().unwrap();
            let background = NSColor::windowBackgroundColor().CGColor();
            unsafe {
                let _: () = msg_send![&*layer, setBackgroundColor: &*background];
            }
            assert!(capture(window, path));
        });
        appearance.performAsCurrentDrawingAppearance(&draw);
    };
    if connections {
        capture_connections_fixture(controller, path, &wait_for, &snapshot);
        return;
    }
    let skill = |name: &str, scope: &str| {
        let ivars = controller.ivars().0.borrow();
        let panel = ivars.as_ref().unwrap().skills_window.as_ref().unwrap();
        let row = panel
            .rows
            .iter()
            .find(|row| row.skill.name == name && row.skill.scope == scope)
            .expect("skill fixture row");
        (
            row.toggle.clone(),
            row.overlap.stringValue().to_string(),
            row.skill.dependencies.join(" "),
        )
    };
    let (design, warnings, dependencies) = skill("kraken-fixture-design", "Project");
    assert_eq!(design.state(), NSControlStateValueOn);
    assert!(warnings.contains("share this name") && warnings.contains("Design guidance"));
    assert!(dependencies.contains("Matching server configured"));
    let (alternate, warnings, dependencies) = skill("kraken-fixture-alt-design", "Project");
    assert!(warnings.contains("Design guidance"));
    assert!(dependencies.contains("No matching server in Codex settings"));
    let (duplicate, warnings, _) = skill("kraken-fixture-design", "User");
    assert!(warnings.contains("share this name"));
    let (disabled, warnings, _) = skill("kraken-fixture-standby", "Project");
    assert_eq!(disabled.state(), NSControlStateValueOff);
    assert!(warnings.is_empty());

    snapshot(path);
    unsafe { duplicate.performClick(None) };
    wait_for(&catalog_ready);
    assert_eq!(duplicate.state(), NSControlStateValueOff);
    assert_eq!(
        skill("kraken-fixture-design", "Project").1,
        "Declared overlap: Design guidance"
    );
    unsafe { alternate.performClick(None) };
    wait_for(&catalog_ready);
    assert!(skill("kraken-fixture-design", "Project").1.is_empty());
    let reload = {
        let ivars = controller.ivars().0.borrow();
        ivars
            .as_ref()
            .unwrap()
            .skills_window
            .as_ref()
            .unwrap()
            .reload
            .clone()
    };
    unsafe { reload.performClick(None) };
    wait_for(&catalog_ready);
    assert_eq!(
        skill("kraken-fixture-design", "User").0.state(),
        NSControlStateValueOff
    );
    assert_eq!(
        skill("kraken-fixture-alt-design", "Project").0.state(),
        NSControlStateValueOff
    );
    assert_eq!(
        skill("kraken-fixture-standby", "Project").0.state(),
        NSControlStateValueOff
    );
    let (retained, warnings, _) = skill("kraken-fixture-design", "Project");
    assert_eq!(retained.state(), NSControlStateValueOn);
    assert!(warnings.is_empty());
    snapshot(&path.with_file_name("codex-skills-resolved.png"));
    eprintln!(
        "Native skill fixture checked dependency and conflict labels, clicked two per-path switches, and verified both on Reload."
    );
}

fn capture_connections_fixture(
    controller: &Controller,
    path: &Path,
    wait_for: &dyn Fn(&dyn Fn(&State) -> bool),
    snapshot: &dyn Fn(&Path),
) {
    let in_panel = |callback: &dyn Fn(&SkillsWindow)| {
        let ivars = controller.ivars().0.borrow();
        callback(ivars.as_ref().unwrap().skills_window.as_ref().unwrap());
    };
    let row_label = |panel: &SkillsWindow, name: &str| {
        panel
            .rows
            .iter()
            .find(|row| row.skill.name == name)
            .unwrap()
            .detail
            .stringValue()
            .to_string()
    };
    let click_check = || {
        let button = {
            let ivars = controller.ivars().0.borrow();
            ivars
                .as_ref()
                .unwrap()
                .skills_window
                .as_ref()
                .unwrap()
                .check
                .clone()
        };
        assert!(button.isEnabled());
        unsafe { button.performClick(None) };
        wait_for(&|state| {
            state
                .skills_window
                .as_ref()
                .is_some_and(|panel| !panel.pending)
        });
    };
    let open_chat = |thread: &str| {
        controller.update(|state| {
            let workspace = state.projects.current().to_owned();
            assert!(
                state.open_key((workspace.clone(), Some(thread.to_owned())), || {
                    let mut chat = ChatState::blank(workspace);
                    chat.thread = Some(thread.to_owned());
                    chat
                })
            );
        });
        wait_for(&|state| !state.waiting && state.active_thread.as_deref() == Some(thread));
    };

    in_panel(&|panel| assert!(!panel.check.isEnabled()));
    let threads = std::env::var("KRAKEN_FIXTURE_RUNTIME_THREADS").expect("seeded Codex chats");
    let (first, second) = threads.split_once(',').expect("two seeded Codex chats");
    assert_ne!(first, second);
    open_chat(first);
    click_check();
    in_panel(&|panel| {
        assert!(
            row_label(panel, "kraken-fixture-connected").contains("available_server connected")
        );
        assert!(row_label(panel, "kraken-fixture-failed").contains("broken_server failed"));
        assert!(row_label(panel, "kraken-fixture-unmatched").contains("No matching server"));
    });
    snapshot(path);

    open_chat(second);
    in_panel(&|panel| {
        assert!(row_label(panel, "kraken-fixture-connected").contains("Connection unverified"))
    });
    open_chat(first);
    in_panel(&|panel| {
        assert!(row_label(panel, "kraken-fixture-connected").contains("Connection unverified"))
    });
    click_check();

    let config = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let updated = text.replace(
        "[mcp_servers.available_server]\n",
        "[mcp_servers.available_server]\nenabled = false\n",
    );
    assert_ne!(updated, text);
    std::fs::write(config, updated).unwrap();
    controller.update(State::reload_skills);
    wait_for(&|state| {
        state
            .skills_window
            .as_ref()
            .is_some_and(|panel| !panel.pending)
    });
    in_panel(&|panel| {
        assert!(row_label(panel, "kraken-fixture-connected").contains("Matching server disabled"))
    });
    click_check();
    in_panel(&|panel| {
        assert!(row_label(panel, "kraken-fixture-failed").contains("broken_server failed"))
    });

    let second_project = path.with_file_name("Second Project");
    std::fs::create_dir(&second_project).unwrap();
    controller.update(|state| state.switch_project(&second_project));
    in_panel(&|panel| {
        assert!(!panel.check.isEnabled());
        assert!(row_label(panel, "kraken-fixture-failed").contains("Connection unverified"));
    });
    eprintln!(
        "Verified real selected-chat MCP status, chat switches, config reload and project switch."
    );
}
