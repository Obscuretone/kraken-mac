use super::window_workspace_transfer::{Target, on_main};
use super::*;
use kraken::cloud_inventory::{Inventory, ResourcePage};
use kraken::desktop_bridge::{Operation, Reply, call};
use kraken::managed_file_edits;
use kraken::managed_jobs::{self, ProfileName, Request, Response, Review, Run, Status, Summary};
use std::io;

pub(super) struct Owner {
    workspace: PathBuf,
    host: String,
    socket: PathBuf,
}

impl Owner {
    pub(super) fn from_state(state: &State) -> Option<Self> {
        if !state.inspection_only() || !state.connected || state.managed_jobs_busy {
            return None;
        }
        Some(Self {
            workspace: state.projects.current().to_owned(),
            host: state.projects.remote_host()?.into(),
            socket: state.owner_link.as_ref()?.socket().to_owned(),
        })
    }

    pub(super) fn session(&self) -> io::Result<String> {
        match call(
            &self.socket,
            Operation::OwnerHello {
                workspace: self.workspace.clone(),
            },
        )? {
            Reply::InspectionOwner { engine } => Ok(engine),
            _ => Err(io::Error::other(
                "Reconnect to the managed workspace owner.",
            )),
        }
    }

    fn request(&self, engine: &str, key: &str, job: Request) -> io::Result<Response> {
        match call(
            &self.socket,
            Operation::ManagedJob {
                engine: engine.into(),
                workspace: self.workspace.clone(),
                key: key.into(),
                job,
            },
        )? {
            Reply::ManagedJob { result } => result.map_err(io::Error::other),
            Reply::ManagedJobDenied => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "This job key is not authorized for the workspace owner.",
            )),
            Reply::EngineChanged => Err(io::Error::other(
                "The workspace owner restarted. Open Workspace Jobs again.",
            )),
            Reply::InspectionOnly | Reply::Unavailable => Err(io::Error::other(
                "Jobs are unavailable on this workspace owner.",
            )),
            _ => Err(io::Error::other(
                "The workspace owner could not complete the job request.",
            )),
        }
    }

    pub(super) fn edit(
        &self,
        engine: &str,
        key: &str,
        edit: managed_file_edits::Request,
    ) -> io::Result<managed_file_edits::Response> {
        match call(
            &self.socket,
            Operation::ManagedEdit {
                engine: engine.into(),
                workspace: self.workspace.clone(),
                key: key.into(),
                edit,
            },
        )? {
            Reply::ManagedEdit { result } => result.map_err(io::Error::other),
            Reply::ManagedJobDenied => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "This key is not authorized for the workspace owner.",
            )),
            Reply::EngineChanged => Err(io::Error::other(
                "The workspace owner restarted. Reopen the file.",
            )),
            Reply::InspectionOnly | Reply::Unavailable => Err(io::Error::other(
                "File edits are unavailable on this workspace owner.",
            )),
            _ => Err(io::Error::other(
                "The workspace owner could not complete the edit.",
            )),
        }
    }

    pub(super) fn location(&self) -> String {
        format!("Remote {} · {}", self.host, self.workspace.display())
    }

    fn inventory(&self) -> io::Result<Inventory> {
        let engine = self.session()?;
        match call(&self.socket, Operation::CloudInventory { engine, workspace: self.workspace.clone() })? {
            Reply::CloudInventory { result } => result.map_err(io::Error::other),
            Reply::EngineChanged => Err(io::Error::other("The workspace owner restarted. Reopen Cloud Inventory.")),
            _ => Err(io::Error::other("Cloud inventory is unavailable on this workspace owner.")),
        }
    }
}

pub(super) fn open_inventory(controller: &Controller) {
    let Some(owner) = controller.ivars().0.borrow().as_ref().and_then(Owner::from_state) else {
        return;
    };
    controller.update(|state| {
        state.managed_jobs_busy = true;
        state.status("Reading cloud inventory from the Remote owner…");
    });
    let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(controller), controller.mtm()));
    std::thread::spawn(move || {
        let result = owner.inventory();
        let _ = on_main(&target, move |controller| {
            controller.update(|state| {
                state.managed_jobs_busy = false;
                state.status(match &result {
                    Ok(_) => "Cloud inventory loaded.",
                    Err(_) => "Cloud inventory unavailable.",
                });
            });
            match result {
                Ok(inventory) => {
                    inventory_alert(controller.mtm(), &owner, &inventory).runModal();
                }
                Err(error) => read_dialog(controller.mtm(), "Cloud Inventory", &error.to_string(), false),
            }
        });
    });
}

fn inventory_alert(mtm: MainThreadMarker, owner: &Owner, inventory: &Inventory) -> Retained<NSAlert> {
    fn names(page: &ResourcePage) -> String {
        let mut names = if page.names.is_empty() { "None".into() } else { page.names.join("\n") };
        if page.more_available {
            names.push_str("\nAdditional entries are available in Kubernetes.");
        }
        names
    }
    let text = format!(
        "{}\nKubernetes context: {}\nAccount: {}\nProject namespace: {}\n\nDeployments\n{}\n\nServices\n{}",
        owner.location(), inventory.context, inventory.account, inventory.project,
        names(&inventory.deployments), names(&inventory.services),
    );
    read_alert(mtm, "Cloud Inventory", &text, false)
}

#[cfg(debug_assertions)]
pub(super) fn capture_inventory(mtm: MainThreadMarker, workspace: &Path, host: &str, socket: &Path, path: &Path) {
    let owner = Owner { workspace: workspace.to_owned(), host: host.into(), socket: socket.to_owned() };
    let inventory = owner.inventory().expect("scoped cloud inventory fixture");
    let alert = inventory_alert(mtm, &owner, &inventory);
    alert.layout();
    let preview = window_copy_fixture::popup_preview(&alert).string().to_string();
    assert!(preview.contains(&inventory.account) && preview.contains(&inventory.project));
    assert!(window_copy_fixture::capture_popup_fixture(&alert.window(), path));
}

pub(super) fn open(controller: &Controller) {
    run_operation(
        controller,
        "Workspace Jobs",
        "Reading jobs from the Remote owner…",
        browse,
    );
}

pub(super) fn run_operation(
    controller: &Controller,
    title: &'static str,
    status: &'static str,
    operation: impl FnOnce(&Target, &Owner, String) -> io::Result<()> + Send + 'static,
) {
    let (owner, cached_key) = {
        let ivars = controller.ivars().0.borrow();
        let Some(state) = ivars.as_ref() else { return };
        let Some(owner) = Owner::from_state(state) else {
            return;
        };
        (owner, state.managed_job_key.clone())
    };
    let Some(key) = cached_key.or_else(|| choose_key(controller)) else {
        return;
    };
    controller.update(|state| {
        state.managed_jobs_busy = true;
        state.status(status);
    });
    let target = Arc::new(MainThreadBound::new(
        objc2::rc::Weak::new(controller),
        controller.mtm(),
    ));
    std::thread::spawn(move || {
        let outcome = operation(&target, &owner, key);
        let _ = on_main(&target, move |controller| {
            controller.update(|state| state.managed_jobs_busy = false);
            if let Err(error) = outcome
                && error.kind() != io::ErrorKind::Interrupted
            {
                let text = error.to_string();
                controller.update(|state| {
                    if error.kind() == io::ErrorKind::PermissionDenied {
                        state.managed_job_key = None;
                    }
                    state.status(&text);
                });
                read_dialog(controller.mtm(), title, &text, false);
            }
        });
    });
}

fn choose_key(controller: &Controller) -> Option<String> {
    let mtm = controller.mtm();
    let picker = NSOpenPanel::openPanel(mtm);
    picker.setCanChooseFiles(true);
    picker.setCanChooseDirectories(false);
    picker.setMessage(Some(&NSString::from_str(
        "Select the private key for this workspace.",
    )));
    if picker.runModal() != NSModalResponseOK {
        return None;
    }
    let path = PathBuf::from(picker.URL()?.path()?.to_string());
    match managed_jobs::read_key(&path) {
        Ok(key) => Some(key),
        Err(error) => {
            read_dialog(
                mtm,
                "Could Not Read Workspace Key",
                &error.to_string(),
                false,
            );
            None
        }
    }
}

enum Choice {
    Start(String),
    Read(String),
    ChangeKey,
    Close,
}

fn browse(target: &Target, owner: &Owner, mut key: String) -> io::Result<()> {
    let epoch = owner.session()?;
    let location = owner.location();
    loop {
        let Response::Jobs { profiles, recent } = owner.request(&epoch, &key, Request::List)?
        else {
            return Err(unexpected());
        };
        let cached = key.clone();
        let label = location.clone();
        let choice = on_main(target, move |controller| {
            controller.update(|state| {
                state.managed_job_key = Some(cached);
                state.status("Workspace jobs loaded.");
            });
            choose_job(controller.mtm(), &label, profiles, recent)
        })?;
        let mut job = match choice {
            Choice::Start(profile) => {
                let review = prepare(owner, &epoch, &key, profile)?;
                let id = review.id.clone();
                let label = location.clone();
                let accepted = on_main(target, move |controller| {
                    review_alert(controller.mtm(), &label, &review).runModal()
                        == NSAlertSecondButtonReturn
                })?;
                if !accepted {
                    continue;
                }
                request_run(owner, &epoch, &key, Request::Approve { id })?
            }
            Choice::Read(id) => request_run(owner, &epoch, &key, Request::Read { id })?,
            Choice::ChangeKey => {
                let Some(new_key) = on_main(target, choose_key)? else {
                    return Ok(());
                };
                key = new_key;
                continue;
            }
            Choice::Close => return Ok(()),
        };
        loop {
            let id = job.review.id.clone();
            let label = location.clone();
            let refresh = on_main(target, move |controller| {
                let running = job.status == Status::Running;
                result_alert(controller.mtm(), &label, &job).runModal() == NSAlertSecondButtonReturn
                    && running
            })?;
            if !refresh {
                break;
            }
            job = request_run(owner, &epoch, &key, Request::Read { id })?;
        }
    }
}

fn choose_job(
    mtm: MainThreadMarker,
    location: &str,
    profiles: Vec<ProfileName>,
    recent: Vec<Summary>,
) -> Choice {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Workspace Jobs"));
    alert.setInformativeText(&NSString::from_str(location));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(0., 0., 470., 30.),
        false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str(
        "Configured commands and recent jobs",
    )));
    let mut choices = Vec::new();
    for profile in profiles {
        picker.addItemWithTitle(&NSString::from_str(&format!("Run {}", profile.label)));
        choices.push(Choice::Start(profile.id));
    }
    for job in recent {
        let short_id: String = job.id.chars().take(8).collect();
        picker.addItemWithTitle(&NSString::from_str(&format!(
            "{} · {} · {}",
            job.label,
            job.status.label(),
            short_id
        )));
        choices.push(Choice::Read(job.id));
    }
    alert.setAccessoryView(Some(&picker));
    alert
        .addButtonWithTitle(&NSString::from_str("Continue"))
        .setEnabled(!choices.is_empty());
    alert.addButtonWithTitle(&NSString::from_str("Change Key…"));
    alert.addButtonWithTitle(&NSString::from_str("Close"));
    match alert.runModal() {
        response if response == NSAlertFirstButtonReturn => choices
            .into_iter()
            .nth(picker.indexOfSelectedItem() as usize)
            .unwrap_or(Choice::Close),
        response if response == NSAlertSecondButtonReturn => Choice::ChangeKey,
        _ => Choice::Close,
    }
}

fn prepare(owner: &Owner, epoch: &str, key: &str, profile: String) -> io::Result<Review> {
    match owner.request(epoch, key, Request::Prepare { profile })? {
        Response::Review { review } if review.workspace == owner.workspace => Ok(review),
        _ => Err(unexpected()),
    }
}

fn request_run(owner: &Owner, epoch: &str, key: &str, request: Request) -> io::Result<Run> {
    match owner.request(epoch, key, request)? {
        Response::Run { job } if job.review.workspace == owner.workspace => Ok(job),
        _ => Err(unexpected()),
    }
}

fn review_alert(mtm: MainThreadMarker, location: &str, review: &Review) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!(
        "Approve {}",
        review.profile.label
    )));
    let detail = format!(
        "{location}\nUses the server’s current workspace files.\nTime limit {} seconds.",
        review.timeout_seconds
    );
    alert.setInformativeText(&NSString::from_str(&detail));
    let args = serde_json::to_string_pretty(&review.argv).expect("string arguments serialize");
    alert.setAccessoryView(Some(&terminal_preview(mtm, &args, None, 590., 180.)));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Approve and Run"));
    alert
}

fn result_alert(mtm: MainThreadMarker, location: &str, job: &Run) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!(
        "{} · {}",
        job.review.profile.label,
        job.status.label()
    )));
    let mut detail = format!("{location}\nJob {}", job.review.id);
    if let Some(code) = job.exit_code {
        detail.push_str(&format!(" · Exit {code}"));
    }
    alert.setInformativeText(&NSString::from_str(&detail));
    let mut output = job.output.clone();
    if output.is_empty() {
        output.push_str(if job.status == Status::Running {
            "The server is running this job."
        } else {
            "No output."
        });
    }
    if job.truncated {
        output.push_str("\n\nOutput truncated.");
    }
    alert.setAccessoryView(Some(&terminal_preview(mtm, &output, None, 590., 260.)));
    alert.addButtonWithTitle(&NSString::from_str("Close"));
    if job.status == Status::Running {
        alert.addButtonWithTitle(&NSString::from_str("Refresh"));
    }
    alert
}

fn unexpected() -> io::Error {
    io::Error::other("The owner returned an unexpected job response.")
}

#[cfg(debug_assertions)]
pub(super) fn verify(controller: &Controller, screenshot: &Path) {
    #[derive(serde::Deserialize)]
    struct Proof {
        key: PathBuf,
        profile: Option<String>,
        id: Option<String>,
    }
    let proof: Proof = serde_json::from_slice(
        &std::fs::read(screenshot.with_extension("job.json")).expect("managed job fixture inputs"),
    )
    .expect("decode managed job fixture inputs");
    let owner = Owner::from_state(
        controller
            .ivars()
            .0
            .borrow()
            .as_ref()
            .expect("Kraken state"),
    )
    .expect("connected managed Remote owner");
    let key = managed_jobs::read_key(&proof.key).expect("fixture job key");
    let epoch = owner.session().expect("fixture job epoch");
    let alert = if let Some(profile) = proof.profile {
        let review = prepare(&owner, &epoch, &key, profile).expect("fixture job review");
        let alert = review_alert(controller.mtm(), &owner.location(), &review);
        capture_alert(&alert, screenshot);
        let job = request_run(&owner, &epoch, &key, Request::Approve { id: review.id })
            .expect("accept fixture job");
        std::fs::write(screenshot.with_extension("receipt"), job.review.id)
            .expect("write fixture receipt");
        None
    } else {
        let job = request_run(
            &owner,
            &epoch,
            &key,
            Request::Read {
                id: proof.id.expect("job id"),
            },
        )
        .expect("read job after reconnect");
        assert_eq!(job.status, Status::Succeeded);
        Some(result_alert(controller.mtm(), &owner.location(), &job))
    };
    if let Some(alert) = alert {
        capture_alert(&alert, screenshot);
    }
    NSApplication::sharedApplication(controller.mtm()).terminate(None);
}

#[cfg(debug_assertions)]
pub(super) fn capture_alert(alert: &NSAlert, path: &Path) {
    alert.layout();
    let window = alert.window();
    window.makeKeyAndOrderFront(None);
    assert!(capture(&window, path));
    window.orderOut(None);
}
