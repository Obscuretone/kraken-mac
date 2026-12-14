use super::{
    Action, Controller, MainThreadMarker, NSAlert, NSAlertFirstButtonReturn,
    NSAlertSecondButtonReturn, NSAutoresizingMaskOptions, NSBorderType, NSButton, NSColor, NSFont,
    NSLineBreakMode, NSPopUpButton, NSScrollView, NSSize, NSString, NSTextField, NSTextView,
    NSTimer, NSUUID, NSView, PathBuf, Retained, SIDEBAR_WIDTH, State, button, label, panel, popup,
    rect, scroll_preview, sel, semibold,
};
use crate::engine::ThreadSummary;
use crate::schedules::management::PendingWakeup;
use crate::schedules::{
    self, Cadence, RunKey, RunPhase, RunUpdate, Schedule, ScheduleBook, ScheduleSpec,
};
use objc2::{DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSAccessibility, NSAlertStyle};
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSPoint, NSRunLoop, NSRunLoopCommonModes,
    NSTimeZone,
};
use std::cell::RefCell;

#[path = "window_schedules_hosted.rs"]
mod hosted;
use hosted::HostedSchedules;

const WEEKDAYS: [&str; 8] = [
    "Every day",
    "Every Sunday",
    "Every Monday",
    "Every Tuesday",
    "Every Wednesday",
    "Every Thursday",
    "Every Friday",
    "Every Saturday",
];

pub(super) struct SchedulePane {
    pub(super) view: Retained<NSView>,
    project: Retained<NSTextField>,
    connection: Retained<NSTextField>,
    machine: SchedulePicker,
    hosted_project: SchedulePicker,
    timing: Retained<NSTextField>,
    create: Retained<NSButton>,
    schedules: SchedulePicker,
    runs: SchedulePicker,
    details: Retained<NSTextView>,
    run_details_scroll: Retained<NSScrollView>,
    wakeup_heading: Retained<NSTextField>,
    wakeup_status: Retained<NSTextField>,
    wakeups: SchedulePicker,
    wakeup_details: Retained<NSButton>,
    cancel_wakeup: Retained<NSButton>,
    edit: Retained<NSButton>,
    toggle: Retained<NSButton>,
    remove: Retained<NSButton>,
    discard_draft: Retained<NSButton>,
    open: Retained<NSButton>,
    stop: Retained<NSButton>,
}

impl SchedulePane {
    pub(super) fn new(mtm: MainThreadMarker, controller: &Controller, parent: &NSView) -> Self {
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        let right = NSAutoresizingMaskOptions::ViewMinXMargin;
        let view = NSView::initWithFrame(NSView::alloc(mtm), parent.bounds());
        view.setAutoresizingMask(width | height);
        let left = SIDEBAR_WIDTH + 30.;
        let project = label(mtm, "", rect(left, 647., 460., 18.), &view);
        project.setFont(Some(&semibold(12.)));
        project.setTextColor(Some(&NSColor::secondaryLabelColor()));
        project.setAutoresizingMask(top | width);
        let heading = label(mtm, "Scheduled", rect(left, 607., 460., 35.), &view);
        heading.setFont(Some(&semibold(27.)));
        heading.setAutoresizingMask(top);
        let back = button(
            mtm,
            "Back to Chat",
            rect(907., 612., 122., 30.),
            controller,
            sel!(showChat:),
            &view,
        );
        back.setAutoresizingMask(top | right);
        let connection = label(
            mtm,
            "Schedules run while Kraken is open.",
            rect(left, 571., 462., 20.),
            &view,
        );
        connection.setTextColor(Some(&NSColor::secondaryLabelColor()));
        connection.setAutoresizingMask(top | width);
        let machine = SchedulePicker::new(
            mtm,
            controller,
            "Schedule machine",
            rect(568., 640., 223., 31.),
            &view,
        );
        machine.control.setAutoresizingMask(top | right);
        machine.control.setHidden(true);
        let hosted_project = SchedulePicker::new(
            mtm,
            controller,
            "Host project",
            rect(802., 640., 226., 31.),
            &view,
        );
        hosted_project.control.setAutoresizingMask(top | right);
        hosted_project.control.setHidden(true);
        let create = button(
            mtm,
            "New Schedule…",
            rect(882., 566., 147., 30.),
            controller,
            sel!(createSchedule:),
            &view,
        );
        create.setAutoresizingMask(top | right);
        let line = panel(
            mtm,
            rect(left, 547., 750., 1.),
            &NSColor::separatorColor(),
            0.,
            &view,
        );
        line.setAutoresizingMask(top | width);

        let schedules = SchedulePicker::new(
            mtm,
            controller,
            "Schedules",
            rect(left, 497., 750., 32.),
            &view,
        );
        let timing = label(mtm, "", rect(left + 4., 472., 745., 19.), &view);
        timing.setTextColor(Some(&NSColor::secondaryLabelColor()));
        timing.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        timing.setAutoresizingMask(top | width);
        let action = |title: &str, x, y, button_width, action: ScheduleAction| {
            let control = button(
                mtm,
                title,
                rect(x, y, button_width, 29.),
                controller,
                sel!(scheduleAction:),
                &view,
            );
            control.setTag(action as isize);
            control.setAutoresizingMask(top);
            control
        };
        let edit = action("Edit…", left, 420., 86., ScheduleAction::Edit);
        let toggle = action(
            "Pause Schedule",
            left + 92.,
            420.,
            134.,
            ScheduleAction::Toggle,
        );
        let remove = action("Remove…", left + 232., 420., 103., ScheduleAction::Remove);
        let discard_draft = action(
            "Discard Draft",
            left + 341.,
            420.,
            117.,
            ScheduleAction::DiscardDraft,
        );
        discard_draft.setHidden(true);

        let recent = label(mtm, "Run History", rect(left, 357., 225., 26.), &view);
        recent.setFont(Some(&semibold(17.)));
        recent.setAutoresizingMask(top);
        let stop = action("Stop Run", 759., 357., 123., ScheduleAction::Stop);
        stop.setAutoresizingMask(top | right);
        let open = action("Open Run Chat", 887., 357., 142., ScheduleAction::Open);
        open.setAutoresizingMask(top | right);
        let runs = SchedulePicker::new(
            mtm,
            controller,
            "Run history",
            rect(left, 310., 750., 31.),
            &view,
        );
        let scroll = scroll_preview(mtm, "", 750., 250., &NSFont::systemFontOfSize(13.));
        scroll.setFrameOrigin(NSPoint::new(left, 53.));
        scroll.setAutoresizingMask(width | height);
        scroll.setAutohidesScrollers(true);
        let details = scroll
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
            .expect("schedule run preview uses a text view");
        details.setTextContainerInset(NSSize::new(12., 11.));
        details.setAccessibilityLabel(Some(&NSString::from_str("Run details")));
        view.addSubview(&scroll);

        let wakeup_heading = label(mtm, "Pending Wakeups", rect(left, 45., 175., 24.), &view);
        wakeup_heading.setFont(Some(&semibold(17.)));
        let wakeup_status = label(mtm, "", rect(left + 182., 45., 567., 22.), &view);
        wakeup_status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        wakeup_status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        wakeup_status.setAutoresizingMask(width);
        let wakeups = SchedulePicker::new(
            mtm,
            controller,
            "Pending wakeups",
            rect(left, 11., 480., 31.),
            &view,
        );
        wakeups.control.setAutoresizingMask(width);
        let wakeup_details = action("Details…", 767., 11., 107., ScheduleAction::WakeupDetails);
        wakeup_details.setAccessibilityLabel(Some(&NSString::from_str("Wakeup details")));
        wakeup_details.setAutoresizingMask(right);
        let cancel_wakeup = action("Cancel Wakeup", 881., 11., 148., ScheduleAction::CancelWakeup);
        cancel_wakeup.setAutoresizingMask(right);
        view.setHidden(true);
        parent.addSubview(&view);
        Self {
            view,
            project,
            connection,
            machine,
            hosted_project,
            timing,
            create,
            schedules,
            runs,
            details,
            run_details_scroll: scroll,
            wakeup_heading,
            wakeup_status,
            wakeups,
            wakeup_details,
            cancel_wakeup,
            edit,
            toggle,
            remove,
            discard_draft,
            open,
            stop,
        }
    }

    fn render_wakeups(
        &self,
        hosted: bool,
        ready: bool,
        wakeups: Option<&[PendingWakeup]>,
        status: Option<&str>,
    ) {
        self.wakeup_heading.setHidden(!hosted);
        self.wakeup_status.setHidden(!hosted);
        self.wakeups.control.setHidden(!hosted);
        self.wakeup_details.setHidden(!hosted);
        self.cancel_wakeup.setHidden(!hosted);
        let bottom = if hosted { 78. } else { 53. };
        let mut frame = self.run_details_scroll.frame();
        if frame.origin.y != bottom {
            frame.size.height += frame.origin.y - bottom;
            frame.origin.y = bottom;
            self.run_details_scroll.setFrame(frame);
        }
        self.wakeups.update(
            wakeups
                .unwrap_or_default()
                .iter()
                .map(|wakeup| {
                    let timing = if wakeup.monitor.is_some() {
                        "Monitor completion".into()
                    } else {
                        formatted_date(None, wakeup.due)
                    };
                    (
                        wakeup.id.clone(),
                        format!("{} · {timing}", wakeup.reason),
                    )
                })
                .collect(),
            if wakeups.is_some() {
                "No pending wakeups"
            } else {
                "Wakeups unavailable"
            },
        );
        let has_wakeup = ready && self.wakeups.selected_index().is_some();
        self.wakeups.control.setEnabled(has_wakeup);
        self.wakeup_details.setEnabled(has_wakeup);
        self.cancel_wakeup.setEnabled(has_wakeup);
        self.wakeup_status
            .setStringValue(&NSString::from_str(status.unwrap_or_default()));
    }

    fn render(
        &self,
        project: &str,
        entries: &[&Schedule],
        status: &str,
        ready: bool,
        preview: bool,
        hosted: bool,
        hosted_input: bool,
        available_providers: bool,
    ) {
        self.project.setStringValue(&NSString::from_str(project));
        self.create.setEnabled(ready && available_providers);
        self.schedules.update(
            entries
                .iter()
                .map(|entry| (entry.id.clone(), entry.spec.title.clone()))
                .collect(),
            "No schedules",
        );
        let entry = self
            .schedules
            .selected_index()
            .and_then(|index| entries.get(index))
            .copied();
        let timing = entry.map_or_else(
            || status.to_owned(),
            |entry| {
                let next = if entry.enabled {
                    format!("Next run {}", date_label(&entry.spec.cadence, entry.next))
                } else {
                    "Paused".into()
                };
                let provider = if hosted {
                    format!(" · {}", hosted::policy_label(&entry.providers))
                } else {
                    String::new()
                };
                format!("{} · {next}{provider}", entry.spec.cadence.label())
            },
        );
        self.timing.setStringValue(&NSString::from_str(&timing));
        let editable = ready && entry.is_some();
        self.edit.setEnabled(editable);
        self.toggle.setEnabled(editable);
        self.remove.setEnabled(
            editable
                && entry.is_some_and(|entry| !entry.history.iter().any(|run| run.phase.active())),
        );
        self.toggle.setTitle(&NSString::from_str(
            if entry.is_some_and(|entry| !entry.enabled) {
                "Resume Schedule"
            } else {
                "Pause Schedule"
            },
        ));
        let runs = entry.map_or(Vec::new(), |entry| {
            entry
                .history
                .iter()
                .rev()
                .map(|run| {
                    (
                        format!("{}:{}", entry.id, run.due),
                        format!(
                            "{} · {}",
                            date_label(&entry.spec.cadence, run.due),
                            run.phase.label()
                        ),
                    )
                })
                .collect()
        });
        self.runs.update(runs, "No runs yet");
        let selected = entry
            .zip(self.runs.selected_index())
            .and_then(|(entry, index)| entry.history.iter().rev().nth(index));
        let skill_review = selected.and_then(|run| run.pending_input_kind())
            == Some(schedules::InputKind::SkillConsent);
        self.open
            .setTitle(&NSString::from_str(if hosted || skill_review {
                "Review Input…"
            } else {
                "Open Run Chat"
            }));
        self.open.setEnabled(
            ready
                && selected.is_some_and(|run| {
                    if hosted {
                        hosted_input && run.phase == RunPhase::NeedsInput
                    } else {
                        run.thread.is_some()
                    }
                }),
        );
        self.stop.setTitle(&NSString::from_str(if hosted {
            "Stop Run"
        } else {
            "Stop Active Run"
        }));
        let stoppable = if hosted {
            selected.is_some_and(|run| run.phase.active() && run.phase != RunPhase::Cancelling)
        } else {
            entry.is_some_and(|entry| {
                entry
                    .history
                    .iter()
                    .any(|run| run.phase.active() && run.phase != RunPhase::Cancelling)
            })
        };
        self.stop.setEnabled(ready && stoppable);
        let details = match selected {
            Some(run) if !run.detail.is_empty() => run.detail.as_str(),
            Some(_) if hosted => "Select a run to check its status.",
            Some(run) if run.thread.is_some() => "Open the run’s chat to see the transcript.",
            Some(_) => "This run has no saved chat.",
            None if preview => "Example run history.",
            None => "Run details will appear here.",
        };
        let providers = selected.map_or(String::new(), |run| {
            run.provider_history
                .iter()
                .map(|choice| {
                    format!(
                        "{} · {}",
                        hosted::provider_label(&choice.choice),
                        choice.reason
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        });
        let details = NSString::from_str(
            &[details, &providers]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
        if self.details.string() != details {
            self.details.setString(&details);
        }
    }
}

struct SchedulePicker {
    control: Retained<NSPopUpButton>,
    items: RefCell<Vec<(String, String)>>,
}

impl SchedulePicker {
    fn new(
        mtm: MainThreadMarker,
        controller: &Controller,
        name: &str,
        frame: super::NSRect,
        view: &NSView,
    ) -> Self {
        let control = popup(
            mtm,
            &[],
            frame,
            controller,
            sel!(selectScheduleEntry:),
            view,
        );
        control.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewMinYMargin | NSAutoresizingMaskOptions::ViewWidthSizable,
        );
        control.setAccessibilityLabel(Some(&NSString::from_str(name)));
        Self {
            control,
            items: RefCell::new(Vec::new()),
        }
    }

    fn selected_index(&self) -> Option<usize> {
        usize::try_from(self.control.indexOfSelectedItem())
            .ok()
            .filter(|index| *index < self.items.borrow().len())
    }

    fn selected_key(&self) -> Option<String> {
        let index = self.selected_index()?;
        Some(self.items.borrow()[index].0.clone())
    }

    fn update(&self, items: Vec<(String, String)>, empty: &str) {
        let unchanged = *self.items.borrow() == items
            && (!items.is_empty()
                || self
                    .control
                    .titleOfSelectedItem()
                    .is_some_and(|title| title.to_string() == empty));
        if unchanged {
            return;
        }
        let selected_key = self.selected_key();
        self.control.removeAllItems();
        if items.is_empty() {
            self.control.addItemWithTitle(&NSString::from_str(empty));
        }
        // Popup buttons deduplicate by title. Keep every schedule and run selectable.
        for (_, label) in &items {
            let title = NSString::from_str(label);
            let mut display = title.clone();
            let mut suffix = 2;
            while self.control.indexOfItemWithTitle(&display) >= 0 {
                display = NSString::from_str(&format!("{label} ({suffix})"));
                suffix += 1;
            }
            self.control.addItemWithTitle(&display);
        }
        let index = items
            .iter()
            .position(|(key, _)| Some(key) == selected_key.as_ref())
            .unwrap_or(0);
        self.control.selectItemAtIndex(index as isize);
        self.control.setEnabled(!items.is_empty());
        self.items.replace(items);
    }

    fn select(&self, key: &str) {
        if let Some(index) = self.items.borrow().iter().position(|(id, _)| id == key) {
            self.control.selectItemAtIndex(index as isize);
        }
    }
}

pub(super) struct ScheduleUi {
    book: Result<ScheduleBook, String>,
    pub(super) preview: Option<Schedule>,
    pub(super) account: Option<String>,
    pub(super) loading_account: bool,
    pub(super) timer: Option<Retained<NSTimer>>,
    pub(super) timer_due: Option<i64>,
    retry_at: i64,
    pub(super) hosted: HostedSchedules,
}

impl ScheduleUi {
    pub(super) fn open(file: Option<PathBuf>, suspended: Option<&str>) -> Self {
        let hosted = HostedSchedules::load(file.as_deref());
        let book = if let Some(notice) = suspended {
            Err(notice.into())
        } else {
            file.ok_or_else(|| "There is no local schedule store for this app instance.".to_owned())
                .and_then(|file| {
                    ScheduleBook::open(file, schedules::now()).map_err(|err| err.to_string())
                })
        };
        Self {
            book,
            preview: None,
            account: None,
            loading_account: false,
            timer: None,
            timer_due: None,
            retry_at: 0,
            hosted,
        }
    }

    pub(super) fn has_entries(&self) -> bool {
        self.book
            .as_ref()
            .is_ok_and(|book| book.next_due().is_some())
    }

    pub(super) fn load_preview(&mut self, workspace: PathBuf) {
        let now = schedules::now();
        let cadence = Cadence {
            timezone: "America/Toronto".into(),
            hour: 9,
            minute: 0,
            weekday: None,
        };
        let next = cadence.next_after(now).unwrap_or(now + 86_400);
        self.preview = Some(Schedule {
            id: "demo-branch-check".into(),
            workspace,
            account: String::new(),
            providers: Vec::new(),
            spec: ScheduleSpec {
                title: "Daily branch check".into(),
                prompt: "Check the review branch and summarize outstanding work.".into(),
                cadence,
            },
            enabled: true,
            revision: 0,
            next,
            history: vec![
                schedules::Run {
                    due: next - 172_800,
                    thread: None,
                    phase: RunPhase::Missed,
                    last_confirmed_phase: None,
                    provider_history: Vec::new(),
                    input_history: Vec::new(),
                    detail: "The client was closed when this run was due.".into(),
                },
                schedules::Run {
                    due: next - 86_400,
                    thread: Some("fixture-thread".into()),
                    phase: RunPhase::Completed,
                    last_confirmed_phase: None,
                    provider_history: Vec::new(),
                    input_history: Vec::new(),
                    detail: "The review branch is up to date. Both fixture checks passed.".into(),
                },
            ],
        });
    }
}

impl State {
    fn schedule_entries(&self) -> Vec<&Schedule> {
        if let Some(entry) = &self.schedules.preview {
            return vec![entry];
        }
        if self.schedules.hosted.selected() {
            return self.schedules.hosted.rows.iter().collect();
        }
        match (&self.schedules.book, &self.schedules.account) {
            (Ok(book), Some(account)) => book
                .entries()
                .iter()
                .filter(|entry| {
                    entry.workspace == self.projects.current() && entry.account == *account
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn refresh_schedule_pane(&self) {
        let pane = &self.views.schedule_pane;
        let hosted = &self.schedules.hosted;
        hosted.render_scope(pane);
        pane.render_wakeups(
            hosted.selected(),
            hosted.ready(),
            hosted.wakeups.as_deref(),
            hosted.wakeup_message,
        );
        pane.project.setHidden(hosted.selected());
        if hosted.selected() {
            let entries = self.schedule_entries();
            pane.render(
                hosted.scope_label(),
                &entries,
                "No automations",
                hosted.ready(),
                false,
                true,
                true,
                !hosted.providers.is_empty(),
            );
            pane.edit.setEnabled(
                hosted.ready() && hosted.has_detail(pane.schedules.selected_key().as_deref()),
            );
            pane.connection
                .setStringValue(&NSString::from_str(hosted.status()));
            return;
        }
        pane.connection
            .setStringValue(&NSString::from_str("Schedules run while Kraken is open."));
        let preview = self.schedules.preview.is_some();
        let account_ready = self.schedules.book.is_ok() && self.schedules.account.is_some();
        let empty_state = match &self.schedules.book {
            Err(error) => error,
            Ok(_) if self.schedules.loading_account => "Checking your ChatGPT workspace…",
            Ok(_) if self.account == "ChatGPT" && !account_ready => {
                "Select Scheduled to retry the workspace check."
            }
            Ok(_) if !account_ready => {
                "Sign in to a ChatGPT workspace from a chat to manage schedules."
            }
            Ok(_) => "Create a schedule for this project.",
        };
        let entries = self.schedule_entries();
        let project = self.views.project_name.stringValue().to_string();
        let project = if preview {
            format!("{project} · Demo schedule")
        } else {
            project
        };
        self.views.schedule_pane.render(
            &project,
            &entries,
            empty_state,
            account_ready && self.connected && !self.waiting,
            preview,
            false,
            false,
            true,
        );
    }

    pub(super) fn resolve_schedule_account(&mut self) {
        if self.schedules.loading_account {
            return;
        }
        if self
            .engine
            .as_ref()
            .is_some_and(|engine| engine.send(Action::ResolveScheduleAccount).is_ok())
        {
            self.schedules.loading_account = true;
        }
    }

    pub(super) fn dispatch_due_schedules(&mut self) {
        let now = schedules::now();
        if self.schedules.retry_at > now {
            return;
        }
        let Ok(book) = self.schedules.book.as_mut() else {
            return;
        };
        let Some(due) = book.next_due().filter(|due| *due <= now) else {
            return;
        };
        if (self.schedules.loading_account || !self.connected && self.account.is_empty())
            && now.saturating_sub(due) < 90
        {
            self.schedules.retry_at = now + 2;
            return;
        }
        let account = self
            .connected
            .then_some(self.schedules.account.as_deref())
            .flatten();
        let known = |path: &std::path::Path| {
            self.projects
                .entries()
                .iter()
                .any(|project| project.folder == path)
        };
        match book.claim_due(now, account, known) {
            Ok(Some(work)) => {
                let key = work.key.clone();
                let title = work.title.clone();
                let sent = self
                    .engine
                    .as_ref()
                    .is_some_and(|engine| engine.send(Action::RunSchedule(work)).is_ok());
                if sent {
                    self.status(&format!("Scheduled task started · {title}"));
                } else {
                    self.apply_scheduled_update(
                        &key,
                        RunUpdate::Phase(
                            RunPhase::Failed,
                            "The App Server did not accept the local dispatch.".into(),
                        ),
                    );
                }
            }
            Ok(None) => {}
            Err(error) => {
                self.schedules.retry_at = now + 60;
                self.notice(&format!("Could not record the next schedule · {error}"));
            }
        }
        if !self.views.schedule_pane.view.isHidden() {
            self.refresh_schedule_pane();
        }
    }

    pub(super) fn apply_scheduled_update(&mut self, key: &RunKey, update: RunUpdate) {
        let Ok(book) = self.schedules.book.as_mut() else {
            return;
        };
        let announcement = match update.announced_phase() {
            Some(phase)
                if matches!(
                    phase,
                    RunPhase::NeedsInput
                        | RunPhase::Completed
                        | RunPhase::Failed
                        | RunPhase::Cancelled
                        | RunPhase::Unknown
                ) =>
            {
                book.get(&key.schedule).map(|entry| {
                    format!("Scheduled task · {} · {}", entry.spec.title, phase.label())
                })
            }
            _ => None,
        };
        match book.update(key, update) {
            Ok(()) => {
                if let Some(status) = announcement {
                    self.status(&status);
                }
            }
            Err(error) => self.notice(&format!("Could not save scheduled run status · {error}")),
        }
    }

    pub(super) fn schedules_disconnected(&mut self) {
        self.schedules.account = None;
        self.schedules.loading_account = false;
        if let Some(key) = self
            .schedules
            .book
            .as_ref()
            .ok()
            .and_then(ScheduleBook::active)
        {
            self.apply_scheduled_update(
                &key,
                RunUpdate::Phase(
                    RunPhase::Unknown,
                    "The App Server disconnected before confirming the outcome.".into(),
                ),
            );
        }
    }

    pub(super) fn arm_schedule_timer(&mut self, controller: &Controller) {
        let now = schedules::now();
        let next = self
            .schedules
            .book
            .as_ref()
            .ok()
            .and_then(ScheduleBook::next_due)
            .map(|due| due.max(self.schedules.retry_at).max(now).min(now + 900));
        // Avoid rebuilding the timer on every App Server event.
        if self.schedules.timer_due == next
            || self
                .schedules
                .timer_due
                .zip(next)
                .is_some_and(|(existing, proposed)| existing > now && existing <= proposed)
        {
            return;
        }
        if let Some(timer) = self.schedules.timer.take() {
            timer.invalidate();
        }
        self.schedules.timer_due = next;
        if let Some(due) = next {
            let interval = (due - now) as f64;
            self.schedules.timer = Some(unsafe {
                // The callback is defined on this main-thread controller and the timer is one-shot.
                let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                    interval.max(0.15),
                    controller,
                    sel!(windowTimerFired:),
                    None,
                    false,
                );
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                timer
            });
        }
    }
}

impl Controller {
    pub(super) fn open_schedule_manager(&self) {
        self.update(|state| {
            state.show_scheduled(true);
            state
                .views
                .window
                .makeFirstResponder(Some(&state.views.schedule_button));
            if state.schedules.book.is_ok()
                && state.account == "ChatGPT"
                && state.schedules.account.is_none()
            {
                state.resolve_schedule_account();
            }
        });
        self.refresh_hosted_schedules();
    }

    pub(super) fn create_schedule_from_pane(&self) {
        if self
            .ivars()
            .0
            .borrow()
            .as_ref()
            .is_some_and(|state| state.schedules.hosted.selected())
        {
            self.edit_hosted_schedule(false);
            return;
        }
        let (workspace, account) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars
                .as_ref()
                .filter(|state| state.views.schedule_pane.create.isEnabled())
            else {
                return;
            };
            let Some(account) = state.schedules.account.clone() else {
                return;
            };
            (state.projects.current().to_owned(), account)
        };
        let Some(spec) = edit_schedule(self.mtm(), None) else {
            return;
        };
        self.change_schedule(&workspace, &account, |book| {
            book.create(
                NSUUID::UUID().UUIDString().to_string(),
                workspace.clone(),
                account.clone(),
                spec,
                schedules::now(),
            )
        });
    }

    pub(super) fn schedule_pane_action(&self, tag: isize) {
        if self
            .ivars()
            .0
            .borrow()
            .as_ref()
            .is_some_and(|state| state.schedules.hosted.selected())
        {
            if let Some(action) = ScheduleAction::from_tag(tag) {
                self.hosted_schedule_action(action);
            }
            return;
        }
        let (entry, selected_run) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars
                .as_ref()
                .filter(|state| state.connected && !state.waiting)
            else {
                return;
            };
            let pane = &state.views.schedule_pane;
            if pane.view.isHidden() || state.schedules.preview.is_some() {
                return;
            }
            let Some(entry) = state
                .schedule_entries()
                .into_iter()
                .find(|entry| pane.schedules.selected_key().as_deref() == Some(&entry.id))
            else {
                return;
            };
            (entry.clone(), pane.runs.selected_index())
        };
        let account = entry.account.as_str();
        let Some(action) = ScheduleAction::from_tag(tag) else {
            return;
        };
        match action {
            ScheduleAction::Edit => {
                let Some(spec) = edit_schedule(self.mtm(), Some(&entry.spec)) else {
                    return;
                };
                self.change_schedule(&entry.workspace, account, |book| {
                    book.revise(&entry.id, spec, schedules::now())
                });
            }
            ScheduleAction::Toggle => {
                self.change_schedule(&entry.workspace, account, |book| {
                    book.enable(&entry.id, !entry.enabled, schedules::now())
                });
            }
            ScheduleAction::Open => {
                let Some(run) =
                    selected_run.and_then(|index| entry.history.iter().rev().nth(index))
                else {
                    return;
                };
                let Some(thread) = run.thread.clone() else {
                    return;
                };
                self.update(|state| {
                    if !state.waiting
                        && state.schedules.account.as_deref() == Some(account)
                        && state.projects.current() == entry.workspace
                    {
                        if run.pending_input_kind() == Some(schedules::InputKind::SkillConsent) {
                            state.request(
                                Action::ReviewScheduledSkills(RunKey {
                                    schedule: entry.id.clone(),
                                    due: run.due,
                                }),
                                "Reviewing the scheduled skill…",
                            );
                            return;
                        }
                        state.show_scheduled(false);
                        state.open_chat(ThreadSummary {
                            id: thread,
                            title: entry.spec.title.clone(),
                            pinned: false,
                            updated_at: None,
                            codex_handoff: None,
                        });
                    }
                });
            }
            ScheduleAction::Stop => {
                let Some(run) = entry.history.iter().find(|run| run.phase.active()) else {
                    return;
                };
                self.update(|state| {
                    if state.schedules.account.as_deref() == Some(account)
                        && state.projects.current() == entry.workspace
                    {
                        state.request(
                            Action::StopSchedule(RunKey {
                                schedule: entry.id.clone(),
                                due: run.due,
                            }),
                            "Stopping scheduled run…",
                        );
                    }
                });
            }
            ScheduleAction::Remove => {
                let alert = NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str("Remove this schedule?"));
                alert.setInformativeText(&NSString::from_str(
                    "This removes its local schedule and run list. Saved chats stay in Codex.",
                ));
                alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                alert.addButtonWithTitle(&NSString::from_str("Remove Schedule"));
                if alert.runModal() == NSAlertSecondButtonReturn {
                    self.change_schedule(&entry.workspace, account, |book| book.remove(&entry.id));
                }
            }
            ScheduleAction::DiscardDraft | ScheduleAction::CancelWakeup | ScheduleAction::WakeupDetails => {}
        }
    }

    fn change_schedule(
        &self,
        workspace: &std::path::Path,
        account: &str,
        change: impl FnOnce(&mut ScheduleBook) -> std::io::Result<()>,
    ) {
        let mut error = None;
        self.update(|state| {
            if state.schedules.account.as_deref() != Some(account)
                || state.projects.current() != workspace
            {
                error = Some("The schedule’s project or ChatGPT workspace changed.".into());
                return;
            }
            let book = match state.schedules.book.as_mut() {
                Ok(book) => book,
                Err(reason) => {
                    error = Some(reason.to_owned());
                    return;
                }
            };
            match change(book) {
                Ok(()) => {
                    state.schedules.retry_at = 0;
                    state.status("Scheduled tasks updated");
                }
                Err(reason) => error = Some(reason.to_string()),
            }
            state.arm_schedule_timer(self);
        });
        if let Some(error) = error {
            schedule_error(self.mtm(), "Couldn’t update the schedule", &error);
        }
    }
}

#[derive(Clone, Copy)]
#[repr(isize)]
enum ScheduleAction {
    Edit,
    Toggle,
    Open,
    Stop,
    Remove,
    DiscardDraft,
    CancelWakeup,
    WakeupDetails,
}

impl ScheduleAction {
    fn from_tag(tag: isize) -> Option<Self> {
        [
            Self::Edit,
            Self::Toggle,
            Self::Open,
            Self::Stop,
            Self::Remove,
            Self::DiscardDraft,
            Self::CancelWakeup,
            Self::WakeupDetails,
        ]
        .into_iter()
        .find(|action| *action as isize == tag)
    }
}

fn edit_schedule(mtm: MainThreadMarker, spec: Option<&ScheduleSpec>) -> Option<ScheduleSpec> {
    schedule_editor(mtm, spec, None).map(|(spec, _)| spec)
}

fn schedule_editor(
    mtm: MainThreadMarker,
    spec: Option<&ScheduleSpec>,
    provider_policy: Option<(
        &[schedules::ScheduleProvider],
        &[schedules::ScheduleProvider],
    )>,
) -> Option<(ScheduleSpec, Vec<schedules::ScheduleProvider>)> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(if spec.is_some() {
        "Edit Schedule"
    } else {
        "New Schedule"
    }));
    let heading = if provider_policy.is_some() {
        "The selected machine owns this schedule."
    } else {
        "Each run opens a new read-only chat in this project."
    };
    alert.setInformativeText(&NSString::from_str(heading));
    let extra = if provider_policy.is_some() { 57. } else { 0. };
    let form = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 470., 270. + extra));
    let field = |caption: &str, x, y, width, initial: &str| {
        label(mtm, caption, rect(x, y + 29., width, 17.), &form);
        let value = super::text_input(mtm, rect(x, y, width, 24.));
        value.setStringValue(&NSString::from_str(initial));
        value.setAccessibilityLabel(Some(&NSString::from_str(caption)));
        form.addSubview(&value);
        value
    };
    let title = field(
        "Name",
        0.,
        217. + extra,
        470.,
        spec.map_or("", |s| &s.title),
    );
    let initial = spec
        .map(|s| format!("{:02}:{:02}", s.cadence.hour, s.cadence.minute))
        .unwrap_or_else(|| "09:00".into());
    let time = field("Time (24-hour)", 180., 159. + extra, 101., &initial);
    let default_zone = NSTimeZone::localTimeZone().name().to_string();
    let zone = field(
        "Time zone",
        292.,
        159. + extra,
        178.,
        spec.map_or(default_zone.as_str(), |s| &s.cadence.timezone),
    );
    label(mtm, "Repeats", rect(0., 188. + extra, 162., 17.), &form);
    let cadence = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(0., 157. + extra, 166., 28.),
        false,
    );
    for day in WEEKDAYS {
        cadence.addItemWithTitle(&NSString::from_str(day));
    }
    cadence.selectItemAtIndex(spec.and_then(|s| s.cadence.weekday).unwrap_or(0).into());
    cadence.setAccessibilityLabel(Some(&NSString::from_str("Repeats")));
    form.addSubview(&cadence);
    let provider_controls = provider_policy.map(|(allowed, selected)| {
        let choose = |caption, x, first, default: Option<&schedules::ScheduleProvider>| {
            label(mtm, caption, rect(x, 188., 226., 17.), &form);
            let picker = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                rect(x, 157., 226., 28.),
                false,
            );
            picker.setAccessibilityLabel(Some(&NSString::from_str(caption)));
            picker.addItemWithTitle(&NSString::from_str(first));
            for item in allowed {
                picker.addItemWithTitle(&NSString::from_str(&hosted::provider_label(item)));
            }
            let index = default
                .and_then(|choice| allowed.iter().position(|allowed| allowed == choice))
                .map_or(0, |index| index as isize + 1);
            picker.selectItemAtIndex(index);
            form.addSubview(&picker);
            picker
        };
        let legacy = spec.is_some() && selected.is_empty();
        let primary = choose(
            "Provider",
            0.,
            if legacy {
                "Codex · pinned workspace"
            } else {
                "Choose a provider"
            },
            selected.first(),
        );
        let fallback = choose("Fallback provider", 244., "None", selected.get(1));
        (allowed, primary, fallback, legacy)
    });
    label(mtm, "Task instructions", rect(0., 133., 470., 17.), &form);
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., 470., 127.));
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setHasVerticalScroller(true);
    let prompt = NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(0., 0., 460., 127.));
    prompt.setFont(Some(&NSFont::systemFontOfSize(13.)));
    prompt.setRichText(false);
    prompt.setVerticallyResizable(true);
    prompt.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    prompt.setTextContainerInset(NSSize::new(6., 6.));
    prompt.setString(&NSString::from_str(spec.map_or("", |s| &s.prompt)));
    prompt.setAccessibilityLabel(Some(&NSString::from_str("Task instructions")));
    scroll.setDocumentView(Some(&prompt));
    form.addSubview(&scroll);
    alert.setAccessoryView(Some(&form));
    alert.addButtonWithTitle(&NSString::from_str(if spec.is_some() {
        "Save Changes"
    } else {
        "Save and Enable"
    }));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let parse = |value: &str| {
        let (hours, minutes) = value.trim().split_once(':')?;
        if (1..=2).contains(&hours.len()) && minutes.len() == 2 {
            Some((hours.parse::<u8>().ok()?, minutes.parse::<u8>().ok()?))
        } else {
            None
        }
    };
    loop {
        if alert.runModal() != NSAlertFirstButtonReturn {
            return None;
        }
        let Some((hour, minute)) = parse(&time.stringValue().to_string()) else {
            schedule_error(
                mtm,
                "Check the schedule details",
                "Enter a time such as 09:00 or 16:30.",
            );
            continue;
        };
        let spec = ScheduleSpec {
            title: title.stringValue().to_string().trim().into(),
            prompt: prompt.string().to_string(),
            cadence: Cadence {
                hour,
                minute,
                weekday: u8::try_from(cadence.indexOfSelectedItem())
                    .ok()
                    .filter(|day| *day != 0),
                timezone: zone.stringValue().to_string().trim().into(),
            },
        };
        match schedules::validate_spec(&spec)
            .and_then(|()| spec.cadence.next_after(schedules::now()))
        {
            Ok(_) => {
                let mut providers = Vec::new();
                if let Some((allowed, primary, fallback, legacy)) = &provider_controls {
                    let choose = |control: &NSPopUpButton| {
                        usize::try_from(control.indexOfSelectedItem())
                            .ok()
                            .and_then(|index| index.checked_sub(1))
                            .and_then(|index| allowed.get(index))
                    };
                    let first = choose(primary);
                    let second = choose(fallback);
                    if first.is_none() && (!legacy || second.is_some())
                        || first
                            .zip(second)
                            .is_some_and(|(a, b)| a.provider == b.provider)
                    {
                        schedule_error(
                            mtm,
                            "Check the provider choices",
                            "Choose an authorized provider and a different fallback provider.",
                        );
                        continue;
                    }
                    providers.extend([first, second].into_iter().flatten().cloned());
                }
                return Some((spec, providers));
            }
            Err(error) => schedule_error(mtm, "Check the schedule details", &error.to_string()),
        }
    }
}

fn schedule_error(mtm: MainThreadMarker, title: &str, message: &str) {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.runModal();
}

fn date_label(cadence: &Cadence, epoch: i64) -> String {
    formatted_date(Some(&cadence.timezone), epoch)
}

fn formatted_date(timezone: Option<&str>, epoch: i64) -> String {
    let formatter = NSDateFormatter::new();
    formatter.setDateStyle(NSDateFormatterStyle::MediumStyle);
    formatter.setTimeStyle(NSDateFormatterStyle::ShortStyle);
    if let Some(zone) =
        timezone.and_then(|name| NSTimeZone::timeZoneWithName(&NSString::from_str(name)))
    {
        formatter.setTimeZone(Some(&zone));
    }
    formatter
        .stringFromDate(&NSDate::dateWithTimeIntervalSince1970(epoch as f64))
        .to_string()
}
