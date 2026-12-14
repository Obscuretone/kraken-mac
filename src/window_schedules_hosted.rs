use super::{
    Controller, MainThreadMarker, NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSFont,
    NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSUUID, PathBuf, Retained, RunKey,
    Schedule, ScheduleAction, SchedulePane, ScheduleSpec, formatted_date, schedule_editor,
    scroll_preview, sel,
};
use crate::engine::{NativeDecision, NativeInteraction, ProjectChatDecision, Question};
use crate::schedules::management::{Change, Command, Denial, PendingWakeup, Reply, Request, Summary};
use crate::schedules::{RunPhase, ScheduleProvider};
use dispatch2::{DispatchQueue, MainThreadBound};
use kraken::desktop_bridge::{self, Operation, Reply as BridgeReply};
use objc2::{DefinedClass, MainThreadOnly};
#[cfg(debug_assertions)]
use objc2_app_kit::NSAppearanceCustomization;
use serde::Deserialize;
use std::io::Read;
use std::path::Path;
use std::{fs, io};

const LOCAL: &str = "local";
const WAKEUP_CANCELLED: &str = "Wakeup cancelled.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Machine {
    host: String,
    name: String,
    socket: PathBuf,
    projects: Vec<Project>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    name: String,
    workspace: PathBuf,
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    host: String,
    socket: PathBuf,
    workspace: PathBuf,
    title: String,
}

struct Snapshot {
    revision: u64,
    providers: Vec<ScheduleProvider>,
    rows: Vec<Schedule>,
    detailed: Option<String>,
    wakeups: Option<Vec<PendingWakeup>>,
}

#[derive(Clone)]
struct Pending {
    mutation_id: String,
    change: Change,
}

struct Draft {
    schedule: Option<String>,
    spec: ScheduleSpec,
    providers: Vec<ScheduleProvider>,
}

#[derive(Default)]
pub(in crate::window) struct HostedSchedules {
    machines: Vec<Machine>,
    machine: Option<usize>,
    project: usize,
    pub(super) rows: Vec<Schedule>,
    pub(super) providers: Vec<ScheduleProvider>,
    pub(super) wakeups: Option<Vec<PendingWakeup>>,
    pub(super) wakeup_message: Option<&'static str>,
    revision: u64,
    detailed: Option<String>,
    generation: u64,
    ready: bool,
    reading: bool,
    acting: bool,
    message: String,
    draft: Option<Draft>,
    pending: Option<Pending>,
    pub(in crate::window) timer: Option<Retained<NSTimer>>,
}

impl HostedSchedules {
    pub(in crate::window) fn load_snapshot(&mut self) {
        self.machine = (!self.machines.is_empty()).then_some(0);
        let scope = self
            .scope()
            .expect("hosted schedule snapshot needs a configured machine");
        let snapshot = scope
            .snapshot(None)
            .expect("hosted schedule snapshot needs an available service");
        self.revision = snapshot.revision;
        self.providers = snapshot.providers;
        self.rows = snapshot.rows;
        self.detailed = snapshot.detailed;
        self.wakeups = snapshot.wakeups;
        self.ready = true;
        self.message = "Connected · runs on this machine when viewers are closed.".into();
    }

    pub(in crate::window) fn snapshot_paused(&self) -> bool {
        self.ready() && self.rows.first().is_some_and(|row| !row.enabled)
    }

    pub(in crate::window) fn snapshot_wakeup_cancelled(&self) -> bool {
        self.wakeup_message == Some(WAKEUP_CANCELLED)
    }

    pub(super) fn load(ledger: Option<&Path>) -> Self {
        let config = std::env::var_os("KRAKEN_SCHEDULE_HOSTS_FILE")
            .map(PathBuf::from)
            .or_else(|| {
                ledger
                    .and_then(Path::parent)
                    .map(|parent| parent.join("schedule-hosts.json"))
            });
        let mut state = Self::default();
        if let Some(config) = config {
            let data = fs::File::open(config).and_then(|file| {
                let mut bytes = Vec::new();
                file.take(65_537).read_to_end(&mut bytes)?;
                if bytes.len() > 65_536 {
                    return Err(io::Error::other("Schedule host configuration is too large"));
                }
                Ok(bytes)
            });
            if let Ok(data) = data
                && let Ok(machines) = serde_json::from_slice::<Vec<Machine>>(&data)
            {
                state.machines = machines
                    .into_iter()
                    .filter(|machine| {
                        !machine.host.is_empty()
                            && !machine.name.is_empty()
                            && machine.socket.is_absolute()
                            && !machine.projects.is_empty()
                            && machine.projects.iter().all(|project| {
                                !project.name.is_empty() && project.workspace.is_absolute()
                            })
                    })
                    .collect();
            }
        }
        state
    }

    pub(super) fn selected(&self) -> bool {
        self.machine.is_some()
    }
    pub(super) fn ready(&self) -> bool {
        self.ready && !self.acting && self.pending.is_none()
    }
    pub(super) fn status(&self) -> &str {
        &self.message
    }
    pub(super) fn scope_label(&self) -> &str {
        self.machine
            .and_then(|index| self.machines[index].projects.get(self.project))
            .map_or("", |project| project.name.as_str())
    }

    pub(super) fn has_detail(&self, selected: Option<&str>) -> bool {
        selected.is_some() && selected == self.detailed.as_deref()
    }

    fn scope(&self) -> Option<Scope> {
        let machine = self.machines.get(self.machine?)?;
        let project = machine.projects.get(self.project)?;
        Some(Scope {
            host: machine.host.clone(),
            socket: machine.socket.clone(),
            workspace: project.workspace.clone(),
            title: machine.name.clone(),
        })
    }

    pub(super) fn render_scope(&self, pane: &SchedulePane) {
        pane.machine.control.setHidden(self.machines.is_empty());
        pane.hosted_project.control.setHidden(!self.selected());
        pane.discard_draft
            .setHidden(self.draft.is_none() || self.pending.is_some());
        pane.machine.update(
            std::iter::once((LOCAL.into(), "This app".into()))
                .chain(
                    self.machines
                        .iter()
                        .enumerate()
                        .map(|(index, host)| (index.to_string(), host.name.clone())),
                )
                .collect(),
            "No machines",
        );
        pane.machine.select(
            &self
                .machine
                .map_or_else(|| LOCAL.into(), |index| index.to_string()),
        );
        let projects = self.machine.map_or(Vec::new(), |index| {
            self.machines[index]
                .projects
                .iter()
                .enumerate()
                .map(|(index, project)| (index.to_string(), project.name.clone()))
                .collect()
        });
        pane.hosted_project.update(projects, "No projects");
        pane.hosted_project.select(&self.project.to_string());
        pane.machine
            .control
            .setEnabled(!self.acting && self.pending.is_none() && self.draft.is_none());
        pane.hosted_project
            .control
            .setEnabled(!self.acting && self.pending.is_none() && self.draft.is_none());
    }

    fn apply_scope(&mut self, pane: &SchedulePane, workspace: &Path) {
        if self.acting || self.pending.is_some() || self.draft.is_some() {
            return;
        }
        let machine = pane
            .machine
            .selected_key()
            .and_then(|key| key.parse::<usize>().ok())
            .filter(|index| *index < self.machines.len());
        let project = machine.map_or(0, |index| {
            let projects = &self.machines[index].projects;
            if machine != self.machine {
                projects
                    .iter()
                    .position(|project| project.workspace == workspace)
                    .unwrap_or(0)
            } else {
                pane.hosted_project
                    .selected_key()
                    .and_then(|key| key.parse::<usize>().ok())
                    .filter(|index| *index < projects.len())
                    .unwrap_or(0)
            }
        });
        if (self.machine, self.project) != (machine, project) {
            self.generation = self.generation.wrapping_add(1);
            self.machine = machine;
            self.project = project;
            self.rows.clear();
            self.providers.clear();
            self.detailed = None;
            self.wakeups = None;
            self.wakeup_message = None;
            self.ready = false;
            self.reading = false;
            self.message = "Connecting to the machine…".into();
        }
    }
}

impl Scope {
    fn call(&self, command: Command) -> Option<Reply> {
        let BridgeReply::Hello { engine } =
            desktop_bridge::call(&self.socket, Operation::Hello).ok()?
        else {
            return None;
        };
        let request = Request {
            host: self.host.clone(),
            workspace: self.workspace.clone(),
            command,
        };
        match desktop_bridge::call(&self.socket, Operation::Automation { engine, request }).ok()? {
            BridgeReply::Automation {
                result:
                    Reply::Denied {
                        code: Denial::Unavailable,
                    },
            } => None,
            BridgeReply::Automation { result } => Some(result),
            _ => None,
        }
    }

    fn snapshot(&self, selection: Option<&str>) -> Option<Snapshot> {
        let Reply::Listed {
            revision,
            allowed_providers,
            mut schedules,
            ..
        } = self.call(Command::List)?
        else {
            return None;
        };
        let detail_index = selection
            .and_then(|id| schedules.iter().position(|entry| entry.id == id))
            .or_else(|| (!schedules.is_empty()).then_some(0));
        let mut detailed = None;
        let mut selected_prompt = String::new();
        if let Some(index) = detail_index
            && let Some(Reply::Definition {
                schedule, prompt, ..
            }) = self.call(Command::Read {
                schedule: schedules[index].id.clone(),
            })
        {
            detailed = Some(schedule.id.clone());
            schedules[index] = schedule;
            selected_prompt = prompt;
        }
        let rows = schedules
            .into_iter()
            .map(|row| {
                let prompt = if detailed.as_ref() == Some(&row.id) {
                    std::mem::take(&mut selected_prompt)
                } else {
                    String::new()
                };
                as_schedule(row, prompt)
            })
            .collect();
        let wakeups = match self.call(Command::ListPendingWakeups) {
            Some(Reply::PendingWakeups { wakeups }) => Some(wakeups),
            _ => None,
        };
        Some(Snapshot {
            revision,
            providers: allowed_providers,
            rows,
            detailed,
            wakeups,
        })
    }
}

fn as_schedule(row: Summary, prompt: String) -> Schedule {
    Schedule {
        id: row.id,
        workspace: row.workspace,
        account: String::new(),
        providers: row.providers,
        spec: ScheduleSpec {
            title: row.title,
            prompt,
            cadence: row.cadence,
        },
        enabled: row.enabled,
        revision: row.revision,
        next: row.next_due_utc,
        history: row.history,
    }
}

pub(super) fn provider_label(choice: &ScheduleProvider) -> String {
    let name = choice.provider.name();
    choice
        .model
        .as_ref()
        .map_or_else(|| name.into(), |model| format!("{name} · {model}"))
}

pub(super) fn policy_label(choices: &[ScheduleProvider]) -> String {
    if choices.is_empty() {
        "Codex · pinned workspace".into()
    } else {
        choices
            .iter()
            .map(provider_label)
            .collect::<Vec<_>>()
            .join(" → ")
    }
}

impl Controller {
    pub(in crate::window) fn pause_hosted_snapshot(&self) {
        self.schedule_pane_action(ScheduleAction::Toggle as isize);
    }

    pub(in crate::window) fn hosted_wakeup_snapshot(&self, details: bool) {
        let button = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().expect("initialized fixture");
            let wakeups = state
                .schedules
                .hosted
                .wakeups
                .as_ref()
                .expect("fixture wakeups");
            assert!(wakeups.len() >= 2);
            let pane = &state.views.schedule_pane;
            pane.wakeups.select(&wakeups[1].id);
            if details {
                pane.wakeup_details.clone()
            } else {
                pane.cancel_wakeup.clone()
            }
        };
        unsafe { button.performClick(None) };
    }

    pub(in crate::window) fn hosted_schedule_selection(&self) {
        self.update(|state| {
            state
                .schedules
                .hosted
                .apply_scope(&state.views.schedule_pane, state.projects.current())
        });
        self.refresh_hosted_schedules();
    }

    pub(in crate::window) fn refresh_hosted_schedules(&self) {
        let snapshot = {
            let mut ivars = self.ivars().0.borrow_mut();
            let Some(state) = ivars
                .as_mut()
                .filter(|state| !state.views.schedule_pane.view.isHidden())
            else {
                return;
            };
            let hosted = &mut state.schedules.hosted;
            if hosted.timer.is_none() && !hosted.machines.is_empty() {
                let timer = unsafe {
                    NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                        3.0,
                        self,
                        sel!(hostedScheduleTimer:),
                        None,
                        true,
                    )
                };
                unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
                hosted.timer = Some(timer);
            }
            let Some(scope) = hosted.scope() else { return };
            if hosted.reading || hosted.acting {
                return;
            }
            if let Some(pending) = hosted.pending.clone() {
                drop(ivars);
                self.send_hosted_change(scope, pending);
                return;
            }
            hosted.reading = true;
            (
                scope,
                state.views.schedule_pane.schedules.selected_key(),
                hosted.generation,
            )
        };
        let (scope, selection, generation) = snapshot;
        self.hosted_worker(move || {
            let result = scope.snapshot(selection.as_deref());
            move |controller: &Controller| {
                controller.update(|state| {
                    let hosted = &mut state.schedules.hosted;
                    if hosted.generation != generation || hosted.scope().as_ref() != Some(&scope) {
                        return;
                    }
                    hosted.reading = false;
                    if let Some(result) = result {
                        hosted.revision = result.revision;
                        hosted.providers = result.providers;
                        hosted.rows = result.rows;
                        hosted.detailed = result.detailed;
                        hosted.wakeups = result.wakeups;
                        hosted.message = if hosted.draft.is_some() {
                            "Draft kept. Choose Edit to review and save."
                        } else {
                            "Connected · runs on this machine when viewers are closed."
                        }
                        .into();
                        hosted.ready = true;
                    } else {
                        hosted.ready = false;
                        hosted.wakeups = None;
                        hosted.message = if hosted.draft.is_some() {
                            "Machine unavailable · draft kept."
                        } else {
                            "Machine unavailable."
                        }
                        .into();
                    }
                })
            }
        });
    }

    fn hosted_worker<F, R>(&self, work: F)
    where
        F: FnOnce() -> R + Send + 'static,
        R: FnOnce(&Controller) + Send + 'static,
    {
        let target = MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm());
        super::super::window_transcript::image_worker().exec_async(move || {
            let complete = work();
            DispatchQueue::main().exec_async(move || {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                if let Some(controller) = target.get(mtm).load() {
                    complete(&controller);
                }
            });
        });
    }

    pub(super) fn edit_hosted_schedule(&self, existing: bool) {
        let (scope, revision, selected, spec, providers, current) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars
                .as_ref()
                .filter(|state| state.schedules.hosted.ready())
            else {
                return;
            };
            let hosted = &state.schedules.hosted;
            let Some(scope) = hosted.scope() else { return };
            let row = if existing {
                let Some(id) = state.views.schedule_pane.schedules.selected_key() else {
                    return;
                };
                if hosted.detailed.as_ref() != Some(&id) {
                    return;
                }
                hosted.rows.iter().find(|entry| entry.id == id)
            } else {
                None
            };
            let selected = row.map(|entry| entry.id.clone());
            let draft = hosted
                .draft
                .as_ref()
                .filter(|draft| draft.schedule == selected);
            (
                scope,
                row.map_or(hosted.revision, |entry| entry.revision),
                selected,
                draft
                    .map(|draft| draft.spec.clone())
                    .or_else(|| row.map(|entry| entry.spec.clone())),
                draft
                    .map(|draft| draft.providers.clone())
                    .or_else(|| row.map(|entry| entry.providers.clone()))
                    .unwrap_or_default(),
                hosted.providers.clone(),
            )
        };
        let Some((spec, providers)) =
            schedule_editor(self.mtm(), spec.as_ref(), Some((&current, &providers)))
        else {
            self.update(|state| {
                if state.schedules.hosted.scope().as_ref() == Some(&scope) {
                    state.schedules.hosted.draft = None;
                }
            });
            return;
        };
        let change = match selected.clone() {
            Some(schedule) => Change::Revise {
                schedule,
                revision,
                spec: spec.clone(),
                providers: providers.clone(),
            },
            None => Change::Create {
                revision,
                spec: spec.clone(),
                providers: providers.clone(),
            },
        };
        self.update(|state| {
            if state.schedules.hosted.scope().as_ref() == Some(&scope) {
                state.schedules.hosted.draft = Some(Draft {
                    schedule: selected,
                    spec,
                    providers,
                });
            }
        });
        self.new_hosted_change(scope, change);
    }

    fn new_hosted_change(&self, scope: Scope, change: Change) {
        let mutation_id = NSUUID::UUID().UUIDString().to_string();
        self.send_hosted_change(
            scope,
            Pending {
                mutation_id,
                change,
            },
        );
    }

    fn send_hosted_change(&self, scope: Scope, pending: Pending) {
        let mut send = false;
        self.update(|state| {
            let hosted = &mut state.schedules.hosted;
            if !hosted.acting && hosted.scope().as_ref() == Some(&scope) {
                hosted.generation = hosted.generation.wrapping_add(1);
                hosted.reading = false;
                hosted.acting = true;
                hosted.pending = Some(pending.clone());
                hosted.message = "Waiting for the machine to confirm…".into();
                send = true;
            }
        });
        if !send {
            return;
        }
        self.hosted_worker(move || {
            let reply = scope.call(Command::Change { mutation_id: pending.mutation_id, change: pending.change });
            let list = reply.as_ref().and_then(|result| {
                let picked = if let Reply::Changed { receipt } = result { Some(receipt.schedule.as_str()) }
                    else { None };
                scope.snapshot(picked)
            });
            move |controller: &Controller| {
                controller.update(|state| {
                    let hosted = &mut state.schedules.hosted;
                    if hosted.scope().as_ref() != Some(&scope) { return; }
                    hosted.acting = false;
                    hosted.ready = list.is_some();
                    if let Some(result) = reply {
                        hosted.pending = None;
                        match result {
                            Reply::Changed { .. } => {
                                hosted.draft = None;
                                hosted.message = "Saved on the machine.".into();
                            }
                            Reply::Conflict { .. } => {
                                hosted.message = if hosted.draft.is_some() {
                                    "Another viewer edited this schedule. Your draft is kept."
                                } else { "Another viewer changed this schedule. The latest version is shown." }.into();
                            }
                            Reply::Denied { code } => hosted.message = denial(code).into(),
                            _ => {}
                        }
                    } else {
                        hosted.ready = false;
                        hosted.message = "Machine unavailable · waiting to confirm the change.".into();
                    }
                    if let Some(list) = list {
                        hosted.ready = true;
                        hosted.revision = list.revision;
                        hosted.providers = list.providers;
                        let selected = hosted.draft.as_ref().and_then(|draft| draft.schedule.as_deref())
                            .or(list.detailed.as_deref());
                        state.views.schedule_pane.schedules.update(list.rows.iter().map(|entry| (entry.id.clone(), entry.spec.title.clone())).collect(), "No automations");
                        if let Some(selected) = selected { state.views.schedule_pane.schedules.select(selected); }
                        hosted.detailed = list.detailed;
                        hosted.rows = list.rows;
                        hosted.wakeups = list.wakeups;
                    }
                });
                if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("hosted-scheduled-pause") {
                    controller.tick();
                }
            }
        });
    }

    pub(super) fn hosted_schedule_action(&self, action: ScheduleAction) {
        if matches!(action, ScheduleAction::CancelWakeup) {
            self.cancel_hosted_wakeup();
            return;
        }
        if matches!(action, ScheduleAction::WakeupDetails) {
            self.show_hosted_wakeup_details();
            return;
        }
        if matches!(action, ScheduleAction::DiscardDraft) {
            self.update(|state| {
                let hosted = &mut state.schedules.hosted;
                if hosted.pending.is_none() {
                    hosted.draft = None;
                }
            });
            self.refresh_hosted_schedules();
            return;
        }
        if matches!(action, ScheduleAction::Edit) {
            self.edit_hosted_schedule(true);
            return;
        }
        let (scope, id, revision, enabled, run) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars
                .as_ref()
                .filter(|state| state.schedules.hosted.ready())
            else {
                return;
            };
            let hosted = &state.schedules.hosted;
            let pane = &state.views.schedule_pane;
            let Some((scope, id)) = hosted.scope().zip(pane.schedules.selected_key()) else {
                return;
            };
            let Some(entry) = hosted.rows.iter().find(|row| row.id == id) else {
                return;
            };
            let run = pane
                .runs
                .selected_index()
                .and_then(|index| entry.history.iter().rev().nth(index))
                .filter(|run| run.phase.active())
                .map(|run| RunKey {
                    schedule: id.clone(),
                    due: run.due,
                });
            (scope, id, entry.revision, entry.enabled, run)
        };
        match action {
            ScheduleAction::Toggle => self.new_hosted_change(
                scope,
                Change::SetEnabled {
                    schedule: id,
                    revision,
                    enabled: !enabled,
                },
            ),
            ScheduleAction::Remove => {
                let alert = NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str("Remove this automation?"));
                alert.setInformativeText(&NSString::from_str("The machine removes the schedule and its run list. Saved chats stay on the machine."));
                alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                alert.addButtonWithTitle(&NSString::from_str("Remove"));
                if alert.runModal() == NSAlertSecondButtonReturn {
                    self.new_hosted_change(
                        scope,
                        Change::Remove {
                            schedule: id,
                            revision,
                        },
                    );
                }
            }
            ScheduleAction::Stop if let Some(run) = run => {
                self.hosted_run_command(
                    scope,
                    Command::Stop {
                        schedule: run.schedule,
                        due: run.due,
                    },
                );
            }
            ScheduleAction::Open if let Some(run) = run => self.inspect_hosted_run(scope, run),
            _ => {}
        }
    }

    fn show_hosted_wakeup_details(&self) {
        let request = {
            let ivars = self.ivars().0.borrow();
            ivars.as_ref().and_then(|state| {
                let hosted = &state.schedules.hosted;
                let pane = &state.views.schedule_pane;
                if pane.view.isHidden() || !hosted.ready() {
                    return None;
                }
                Some((hosted.scope()?, pane.wakeups.selected_key()?, hosted.generation))
            })
        };
        let Some((scope, id, generation)) = request else { return };
        self.hosted_worker(move || {
            let reply = scope.call(Command::ReadWakeup { id: id.clone() });
            move |controller: &Controller| {
                let parent = {
                    let ivars = controller.ivars().0.borrow();
                    ivars.as_ref().and_then(|state| {
                        let hosted = &state.schedules.hosted;
                        let pane = &state.views.schedule_pane;
                        (!pane.view.isHidden()
                            && hosted.scope().as_ref() == Some(&scope)
                            && hosted.generation == generation
                            && pane.wakeups.selected_key().as_deref() == Some(id.as_str())
                            && state.views.window.attachedSheet().is_none())
                        .then(|| state.views.window.clone())
                    })
                };
                let Some(parent) = parent else { return };
                let message = match reply {
                    Some(Reply::WakeupDetails { wakeup, chat_title })
                        if wakeup.id == id && wakeup.workspace == scope.workspace =>
                    {
                        let mtm = controller.mtm();
                        let target = chat_title.filter(|title| !title.is_empty()).map_or_else(
                            || wakeup.spec.thread.clone(),
                            |title| format!("{title}\n{}", wakeup.spec.thread),
                        );
                        let due = formatted_date(None, wakeup.spec.due);
                        let timing = match wakeup.monitor {
                            Some(wait) => match wait.completed_at {
                                Some(at) => format!("Monitor {} completed\nReady since {}",
                                    wait.target.task_id, formatted_date(None, at)),
                                None => format!("After Monitor {} completes\nExpires {due}", wait.target.task_id),
                            },
                            None => format!("Scheduled for {due}"),
                        };
                        let alert = NSAlert::new(mtm);
                        alert.setMessageText(&NSString::from_str("Wakeup Details"));
                        alert.setInformativeText(&NSString::from_str(&format!(
                            "Chat\n{target}\n\n{timing}\n\nPrompt"
                        )));
                        let preview = scroll_preview(
                            mtm, &wakeup.spec.prompt, 459., 170., &NSFont::systemFontOfSize(13.),
                        );
                        alert.setAccessoryView(Some(&preview));
                        alert.addButtonWithTitle(&NSString::from_str("Done"));

                        #[cfg(debug_assertions)]
                        if super::super::hosted_wakeup_details_fixture() {
                            let path = controller.ivars().0.borrow().as_ref()
                                .filter(|state| state.demo)
                                .and_then(|state| state.snapshot.clone());
                            if let Some(path) = path {
                                alert.layout();
                                let window = alert.window();
                                window.setAppearance(Some(&parent.effectiveAppearance()));
                                window.makeKeyAndOrderFront(None);
                                assert!(super::super::window_copy_fixture::capture_popup_fixture(
                                    &window, &path,
                                ));
                                window.orderOut(None);
                                super::super::NSApplication::sharedApplication(mtm).terminate(None);
                                return;
                            }
                        }

                        alert.beginSheetModalForWindow_completionHandler(&parent, None);
                        return;
                    }
                    Some(Reply::Denied { code: Denial::Busy }) => "This wakeup has already started or finished.",
                    Some(Reply::Denied { code: Denial::NotFound }) => "This wakeup is no longer available.",
                    Some(Reply::Denied { code }) => denial(code),
                    _ => "Couldn’t load wakeup details.",
                };
                controller.update(|state| state.schedules.hosted.wakeup_message = Some(message));
                controller.refresh_hosted_schedules();
            }
        });
    }

    fn cancel_hosted_wakeup(&self) {
        let mut selected = None;
        self.update(|state| {
            let hosted = &mut state.schedules.hosted;
            let pane = &state.views.schedule_pane;
            if pane.view.isHidden() || !hosted.ready() {
                return;
            }
            let Some((scope, id)) = hosted.scope().zip(pane.wakeups.selected_key()) else {
                return;
            };
            if !hosted
                .wakeups
                .as_ref()
                .is_some_and(|wakeups| wakeups.iter().any(|wakeup| wakeup.id == id))
            {
                return;
            }
            // Discard any list read started before this cancellation.
            hosted.generation = hosted.generation.wrapping_add(1);
            hosted.reading = false;
            hosted.acting = true;
            hosted.wakeup_message = Some("Cancelling wakeup…");
            selected = Some((scope, id));
        });
        let Some((scope, id)) = selected else { return };
        self.hosted_worker(move || {
            let reply = scope.call(Command::CancelWakeup { id: id.clone() });
            move |controller: &Controller| {
                controller.update(|state| {
                    let hosted = &mut state.schedules.hosted;
                    if hosted.scope().as_ref() != Some(&scope) {
                        return;
                    }
                    let (message, resolved) = match reply {
                        Some(Reply::WakeupChanged { wakeup })
                            if wakeup.id == id
                                && wakeup.workspace == scope.workspace
                                && wakeup
                                    .run
                                    .as_ref()
                                    .is_some_and(|run| run.phase == RunPhase::Cancelled) =>
                        {
                            (WAKEUP_CANCELLED, true)
                        }
                        Some(Reply::Denied { code: Denial::Busy }) => {
                            ("This wakeup has already started or finished.", true)
                        }
                        Some(Reply::Denied { code: Denial::NotFound }) => {
                            ("This wakeup is no longer available.", true)
                        }
                        Some(Reply::Denied { code }) => (denial(code), false),
                        _ => ("Cancellation unconfirmed. Check the pending wakeups.", false),
                    };
                    if resolved
                        && let Some(wakeups) = &mut hosted.wakeups
                    {
                        wakeups.retain(|wakeup| wakeup.id != id);
                    }
                    hosted.acting = false;
                    hosted.wakeup_message = Some(message);
                });
                controller.refresh_hosted_schedules();
                if cfg!(debug_assertions)
                    && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref()
                        == Ok("hosted-scheduled-cancel-wakeup")
                {
                    controller.tick();
                }
            }
        });
    }

    fn hosted_run_command(&self, scope: Scope, command: Command) {
        self.hosted_worker(move || {
            let reply = scope.call(command);
            move |controller: &Controller| {
                controller.update(|state| {
                    let hosted = &mut state.schedules.hosted;
                    if hosted.scope().as_ref() != Some(&scope) {
                        return;
                    }
                    hosted.message = match reply {
                        Some(Reply::StopAccepted) => "Stop requested.",
                        Some(Reply::InputAccepted) => "Response sent.",
                        Some(Reply::Denied { code }) => denial(code),
                        _ => "Machine unavailable. Check the run before retrying.",
                    }
                    .into();
                });
                controller.refresh_hosted_schedules();
            }
        });
    }

    fn inspect_hosted_run(&self, scope: Scope, run: RunKey) {
        self.hosted_worker(move || {
            let reply = scope.call(Command::InspectRun {
                schedule: run.schedule.clone(),
                due: run.due,
            });
            move |controller: &Controller| {
                let visible = controller.ivars().0.borrow().as_ref().is_some_and(|state| {
                    !state.views.schedule_pane.view.isHidden()
                        && state.schedules.hosted.scope().as_ref() == Some(&scope)
                });
                if visible
                    && let Some(Reply::RunView { view }) = reply
                    && let Some(prompt) = view.interaction
                {
                    let Some((request, decision)) = native_response(controller.mtm(), prompt)
                    else {
                        return;
                    };
                    controller.hosted_run_command(
                        scope,
                        Command::ResolveRun {
                            schedule: run.schedule,
                            due: run.due,
                            request,
                            decision,
                        },
                    );
                }
            }
        });
    }
}

fn native_response(
    mtm: MainThreadMarker,
    prompt: NativeInteraction,
) -> Option<(u64, NativeDecision)> {
    use super::super::{allow_for_session, approval_alert, permission_choice, permission_prompt, question_alert, question_answer};
    match prompt {
        NativeInteraction::Command {
            request,
            details,
            command,
            choices,
        } => {
            let response = approval_alert(mtm, &details, command.as_deref(), choices).runModal();
            let decision = if allow_for_session(choices, response) {
                NativeDecision::CommandForSession
            } else {
                NativeDecision::Command { accepted: choices.once && response == NSAlertSecondButtonReturn }
            };
            Some((request, decision))
        }
        NativeInteraction::McpElicitation { request, prompt } => {
            let editor = super::super::window_mcp::Editor::new(mtm, prompt, None);
            loop {
                if let Some(response) = editor.response(editor.surface.run_modal()) {
                    break Some((request, NativeDecision::McpElicitation { response }));
                }
                editor.show_invalid();
            }
        }
        NativeInteraction::Questions { request, questions } => {
            let mut answers = Vec::new();
            for question in questions {
                let question = Question {
                    id: question.id,
                    title: question.header,
                    text: question.question,
                    other: question.other,
                    secret: question.secret,
                    options: question
                        .options
                        .into_iter()
                        .map(|option| (option.label, option.description))
                        .collect(),
                };
                let (alert, field, menu) = question_alert(mtm, &question);
                if alert.runModal() != NSAlertFirstButtonReturn {
                    return None;
                }
                answers.push((
                    question.id.clone(),
                    question_answer(&question, field.as_deref(), menu.as_deref())?,
                ));
            }
            Some((request, NativeDecision::Questions { answers }))
        }
        NativeInteraction::Permissions {
            request,
            details,
            filesystem,
            network,
            can_allow_for_session,
        } => {
            let (alert, choices, session) =
                permission_prompt(mtm, &details, filesystem, network, can_allow_for_session);
            let (filesystem, network, scope) = permission_choice(&choices, session.as_deref(), alert.runModal());
            Some((
                request,
                NativeDecision::Permissions {
                    filesystem,
                    network,
                    scope,
                },
            ))
        }
        NativeInteraction::ProjectChat {
            request,
            details,
            prompt_start,
            can_allow_for_turn,
        } => {
            let alert =
                super::super::project_chat_approval_alert(mtm, &details, prompt_start, can_allow_for_turn);
            let answer = alert.runModal();
            let decision = if answer == NSAlertSecondButtonReturn {
                ProjectChatDecision::AllowOnce
            } else if can_allow_for_turn && answer == super::super::NSAlertThirdButtonReturn {
                ProjectChatDecision::AllowForTurn
            } else {
                ProjectChatDecision::Deny
            };
            Some((request, NativeDecision::ProjectChat { decision }))
        }
    }
}

fn denial(code: Denial) -> &'static str {
    match code {
        Denial::WrongProvider => {
            "The provider is unavailable or is not authorized for this project."
        }
        Denial::WrongWorkspace | Denial::WrongHost => "This machine or project is unavailable.",
        Denial::NotFound => "This automation was removed.",
        Denial::Busy => "The selected run or machine is busy.",
        Denial::InvalidRequest => "Check the schedule fields and provider choices.",
        Denial::Unavailable => "Machine unavailable.",
    }
}
