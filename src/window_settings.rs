use super::*;

pub(super) struct SettingsWindow {
    pub(super) window: Retained<NSWindow>,
    model: Retained<NSPopUpButton>,
    keep_awake: Retained<NSButton>,
    guard: Retained<NSButton>,
    auto_approve: Retained<NSButton>,
    threshold: Retained<NSTextField>,
    compaction_value: Retained<NSTextField>,
    compaction_lookup: RefCell<CompactionLookup>,
}

#[derive(Default)]
struct CompactionLookup {
    workspace: Option<PathBuf>,
    request: u64,
}

impl SettingsWindow {
    pub(super) fn new(mtm: MainThreadMarker, controller: &Controller) -> Self {
        let frame = rect(0., 0., 548., 497.);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str(&format!(
            "{} Settings",
            crate::app_name()
        )));
        unsafe { window.setReleasedWhenClosed(false) };
        let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
        panel(
            mtm,
            view.bounds(),
            &NSColor::windowBackgroundColor(),
            0.,
            &view,
        );
        let section = |title: &str, y| {
            let heading = label(mtm, title, rect(24., y, 500., 19.), &view);
            heading.setFont(Some(&semibold(13.)));
            heading.setTextColor(Some(&appearance_color(0x59416e, 0xc7a9e0)));
        };
        let group = |y, height| {
            panel(
                mtm,
                rect(20., y, 508., height),
                &appearance_color(0xf6f1fa, 0x2c2333),
                10.,
                &view,
            );
        };
        section("Context", 460.);
        group(404., 50.);
        label(mtm, "Auto-compact at", rect(33., 427., 170., 18.), &view);
        let threshold = text_input(mtm, rect(206., 424., 54., 25.));
        threshold.setStringValue(&NSString::from_str(&auto_compaction_percent().to_string()));
        threshold.setAccessibilityLabel(Some(&NSString::from_str("Auto-compaction percentage")));
        threshold.setToolTip(Some(&NSString::from_str("Enter a whole percentage from 1 to 100.")));
        if let Some(cell) = threshold.cell() {
            cell.setSendsActionOnEndEditing(true);
        }
        unsafe {
            threshold.setTarget(Some(controller));
            threshold.setAction(Some(sel!(setAutoCompactionPercent:)));
        }
        view.addSubview(&threshold);
        label(mtm, "% of context window", rect(265., 427., 210., 18.), &view);
        detail(mtm, &view, "Runs after a turn finishes in Codex or Claude.", 410.);

        section("New chats", 377.);
        group(307., 61.);
        label(
            mtm,
            "Start new chats with",
            rect(33., 339., 173., 18.),
            &view,
        );
        let model = popup(
            mtm,
            &["Automatic"],
            rect(212., 330., 304., 31.),
            controller,
            sel!(setPreferredNewChatModel:),
            &view,
        );
        model.setAccessibilityLabel(Some(&NSString::from_str("Model for new chats")));
        detail(
            mtm,
            &view,
            "Kraken remembers the model used to start the latest chat.",
            315.,
        );

        section("Agent", 272.);
        group(110., 151.);
        for y in [211., 160.] {
            panel(
                mtm,
                rect(33., y, 482., 1.),
                &NSColor::separatorColor(),
                0.,
                &view,
            );
        }
        let checkbox = |title, help, y, action| {
            let control = unsafe {
                NSButton::checkboxWithTitle_target_action(
                    &NSString::from_str(title),
                    Some(controller),
                    Some(action),
                    mtm,
                )
            };
            control.setFrame(rect(33., y, 475., 20.));
            view.addSubview(&control);
            detail(mtm, &view, help, y - 17.);
            control
        };
        let keep_awake = checkbox(
            "Keep Mac Awake While Working",
            "Prevents idle sleep during active turns.",
            232.,
            sel!(toggleKeepAwake:),
        );
        let guard = checkbox(
            "Screen Tool Output for Prompt Injection",
            "Checks tool output through Claude Code and uses your Claude plan.",
            181.,
            sel!(toggleInjectionGuard:),
        );
        let auto_approve = checkbox(
            "Auto-Approve Tool Requests (YOLO)",
            "Runs eligible tool requests without asking each time.",
            130.,
            sel!(toggleAutoApprove:),
        );
        section("Active project", 72.);
        group(19., 44.);
        label(
            mtm,
            "Codex provider threshold",
            rect(33., 40., 286., 18.),
            &view,
        );
        let compaction_value = label(mtm, "Unavailable", rect(321., 40., 193., 18.), &view);
        compaction_value.setAlignment(NSTextAlignment::Right);
        detail(
            mtm,
            &view,
            "Read from the active project’s Codex configuration.",
            23.,
        );

        window.setContentView(Some(&view));
        window.center();
        Self {
            window,
            model,
            keep_awake,
            guard,
            auto_approve,
            threshold,
            compaction_value,
            compaction_lookup: RefCell::default(),
        }
    }

    pub(super) fn show_auto_compaction(&self, percent: Option<u8>) {
        let value = percent.map_or_else(|| "…".into(), |percent| percent.to_string());
        self.threshold.setStringValue(&NSString::from_str(&value));
        self.threshold.setEnabled(percent.is_some());
    }

    pub(super) fn auto_compaction_snapshot_field(&self) -> Retained<NSTextField> {
        self.threshold.clone()
    }

    pub(super) fn compaction_snapshot_value(&self) -> String {
        self.compaction_value.stringValue().to_string()
    }

    pub(super) fn verify_compaction_snapshot_scope(&self, workspace: &Path) {
        let request = self.compaction_lookup.borrow().request;
        let current = self.compaction_snapshot_value();
        assert!(request > 0);
        self.show_compaction(workspace, request - 1, Ok(Some(999)));
        self.show_compaction(&workspace.join("other"), request, Ok(Some(999)));
        assert_eq!(self.compaction_snapshot_value(), current);
        self.read_compaction(workspace, None, false);
        self.show_compaction(workspace, request, Ok(Some(999)));
        assert_eq!(self.compaction_snapshot_value(), "Unavailable");
    }

    pub(super) fn read_compaction(&self, workspace: &Path, engine: Option<&Engine>, force: bool) {
        let mut lookup = self.compaction_lookup.borrow_mut();
        let Some(engine) = engine else {
            lookup.workspace = None;
            self.compaction_value
                .setStringValue(&NSString::from_str("Unavailable"));
            return;
        };
        if !force && lookup.workspace.as_deref() == Some(workspace) {
            return;
        }
        lookup.workspace = Some(workspace.to_owned());
        lookup.request += 1;
        let request = lookup.request;
        let action = Action::ReadCompactionThreshold {
            workspace: workspace.to_owned(),
            request,
        };
        let value = if engine.send(action).is_ok() {
            "Loading…"
        } else {
            "Unavailable"
        };
        self.compaction_value.setStringValue(&NSString::from_str(value));
    }

    pub(super) fn show_compaction(
        &self,
        workspace: &Path,
        request: u64,
        result: Result<Option<i64>, ()>,
    ) {
        let lookup = self.compaction_lookup.borrow();
        if lookup.request != request || lookup.workspace.as_deref() != Some(workspace) {
            return;
        }
        let value = match result {
            Ok(Some(limit)) => {
                let formatted = NSNumberFormatter::localizedStringFromNumber_numberStyle(
                    &NSNumber::new_i64(limit),
                    NSNumberFormatterStyle::DecimalStyle,
                );
                format!("{formatted} tokens")
            }
            Ok(None) => "Model default".into(),
            Err(()) => "Unavailable".into(),
        };
        self.compaction_value.setStringValue(&NSString::from_str(&value));
    }

    pub(super) fn set_models(&self, models: &[ModelChoice]) {
        self.model.removeAllItems();
        self.model
            .addItemWithTitle(&NSString::from_str("Automatic"));
        for model in models {
            let title = NSString::from_str(&model.name);
            let title = if self.model.indexOfItemWithTitle(&title) >= 0 {
                NSString::from_str(&format!("{} · {}", model.name, model.id))
            } else {
                title
            };
            self.model.addItemWithTitle(&title);
        }
        self.model
            .addItemWithTitle(&NSString::from_str("Saved model unavailable"));
    }

    pub(super) fn refresh(&self, models: &[ModelChoice], engine_available: bool) {
        let saved = preferred_new_chat_model();
        let index = saved
            .as_ref()
            .and_then(|id| models.iter().position(|model| model.id == *id));
        let missing = saved.is_some() && index.is_none();
        let unavailable = models.len() as isize + 1;
        if let Some(item) = self.model.itemAtIndex(unavailable) {
            item.setHidden(!missing);
            item.setEnabled(false);
        }
        self.model.selectItemAtIndex(
            index.map_or(if missing { unavailable } else { 0 }, |index| {
                index as isize + 1
            }),
        );
        self.model.setEnabled(!models.is_empty() || missing);

        let (auto_approve, guard) = safety_settings();
        for (control, checked) in [
            (&self.keep_awake, keep_awake_setting()),
            (&self.guard, guard),
            (&self.auto_approve, auto_approve),
        ] {
            control.setState(if checked {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        self.guard.setEnabled(engine_available);
        self.auto_approve.setEnabled(engine_available);
    }
}

fn detail(mtm: MainThreadMarker, view: &NSView, text: &str, y: f64) {
    let description = label(mtm, text, rect(35., y, 478., 16.), view);
    description.setFont(Some(&NSFont::systemFontOfSize(11.)));
    description.setTextColor(Some(&NSColor::secondaryLabelColor()));
}
