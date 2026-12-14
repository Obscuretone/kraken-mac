use super::*;
use crate::projects::RemoteProject;
use kraken::desktop_bridge::{Operation, Reply, call, workspace_transfer::Owner};
use kraken::git_view::workspace_transfer::{self, Prepared, Preview};
use std::io;

pub(super) type Target = Arc<MainThreadBound<objc2::rc::Weak<Controller>>>;

struct Source {
    workspace: PathBuf,
    host: Option<String>,
    socket: Option<PathBuf>,
}

#[derive(Clone)]
struct Proof {
    path: PathBuf,
    selected: Vec<String>,
}

enum Snapshot {
    Local(Prepared),
    Remote(kraken::desktop_bridge::workspace_transfer::Export),
}

impl Snapshot {
    fn preview(&self) -> &Preview {
        match self {
            Self::Local(snapshot) => snapshot.preview(),
            Self::Remote(snapshot) => &snapshot.preview,
        }
    }

    fn id(&self) -> String {
        match self {
            Self::Local(snapshot) => snapshot.id(),
            Self::Remote(snapshot) => snapshot.id().to_owned(),
        }
    }
}

pub(super) fn start(controller: &Controller) {
    let (source, entries) = {
        let state = controller.ivars().0.borrow();
        let Some(state) = state.as_ref() else { return };
        (source_for(state), state.projects.remote_projects())
    };
    let entries = match entries {
        Ok(entries) => entries,
        Err(error) => {
            controller.update(|state| state.status(&error.to_string()));
            return;
        }
    };
    window_remote_projects::choose(controller, &entries, true, move |controller, destination, _| {
        if let Some(name) = choose_name(controller.mtm(), &source.workspace, &destination) {
            run(controller, source, destination, name, None);
        }
    });
}

fn source_for(state: &State) -> Source {
    Source {
        workspace: state.projects.current().to_path_buf(),
        host: state.projects.remote_host().map(str::to_owned),
        socket: state
            .owner_link
            .as_ref()
            .map(|tunnel| tunnel.socket().to_path_buf()),
    }
}

fn run(
    controller: &Controller,
    source: Source,
    destination: RemoteProject,
    name: String,
    proof: Option<Proof>,
) {
    let mtm = controller.mtm();
    let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(controller), mtm));
    controller.update(|state| state.status("Checking the source and destination workspaces…"));
    std::thread::spawn(move || {
        let result = transfer(&target, source, destination, name, proof.as_ref());
        let _ = on_main(&target, move |controller| {
            if proof.is_some()
                && let Err(error) = &result
            {
                panic!("workspace transfer fixture: {error}");
            }
            match result {
                Ok(project) => {
                    controller.update(|state| {
                        match state.projects.save_remote_project(project.clone()) {
                            Ok(()) => {
                                state.status("Workspace copied. Opening the destination owner…")
                            }
                            Err(error) => state.status(&format!(
                                "Workspace copied, but the bookmark could not be saved. {error}"
                            )),
                        }
                    });
                    let screenshot = proof
                        .as_ref()
                        .map(|proof| proof.path.with_extension("opened.png"));
                    window_remote_projects::launch(controller, &project, screenshot.as_deref());
                    if screenshot.is_some() {
                        let delay =
                            dispatch2::DispatchTime::try_from(std::time::Duration::from_secs(8))
                                .unwrap();
                        DispatchQueue::main()
                            .after(delay, || {
                                NSApplication::sharedApplication(
                                    MainThreadMarker::new().expect("main thread"),
                                )
                                .terminate(None);
                            })
                            .unwrap();
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    controller.update(|state| state.status("Workspace copy cancelled."));
                }
                Err(error) => {
                    controller.update(|state| state.status(&error.to_string()));
                    let alert = NSAlert::new(controller.mtm());
                    alert.setMessageText(&NSString::from_str("Workspace Copy"));
                    alert.setInformativeText(&NSString::from_str(&error.to_string()));
                    alert.addButtonWithTitle(&NSString::from_str("OK"));
                    alert.runModal();
                }
            }
        });
    });
}

fn transfer(
    target: &Target,
    source: Source,
    mut destination: RemoteProject,
    name: String,
    proof: Option<&Proof>,
) -> io::Result<RemoteProject> {
    let Source {
        workspace,
        host,
        socket,
    } = source;
    let tunnel = kraken::owner_link::Link::connect(&destination.config, destination.copied_workspace())?;
    if tunnel.installation_id() != destination.installation_id {
        return Err(io::Error::other("The pairing file now points to another installation."));
    }
    let dest_epoch = epoch(tunnel.socket(), &destination.workspace)?;
    let remote_epoch = socket
        .as_ref()
        .map(|socket| epoch(socket, &workspace))
        .transpose()?;
    let source = socket
        .as_ref()
        .zip(remote_epoch.as_deref())
        .map(|(socket, engine)| Owner {
            socket,
            workspace: &workspace,
            engine,
        });
    let receiver = Owner {
        socket: tunnel.socket(),
        workspace: &destination.workspace,
        engine: &dest_epoch,
    };
    let (path, occupied) = receiver.check_destination(&name)?;
    let offered = if let Some(owner) = &source {
        owner.inspect()?
    } else {
        workspace_transfer::inspect(&workspace)?
    };
    let choices = offered.untracked;
    let selected = if let Some(proof) = proof {
        proof.selected.clone()
    } else if choices.is_empty() {
        Vec::new()
    } else {
        on_main(target, move |controller| {
            choose_files(controller.mtm(), &choices)
        })?
        .ok_or_else(cancelled)?
    };
    let snapshot = if let Some(owner) = &source {
        Snapshot::Remote(owner.prepare(selected)?)
    } else {
        Snapshot::Local(workspace_transfer::prepare(&workspace, &selected)?)
    };
    let id = snapshot.id();
    let already_copied = if occupied {
        receiver
            .published(&name, &id)
            .map_err(|error| {
                io::Error::other(format!(
                    "{} · {}\n{error}",
                    destination.host,
                    path.display()
                ))
            })?
            .is_some()
    } else {
        false
    };
    let source_location = host.as_deref().map_or_else(
        || workspace.display().to_string(),
        |host| format!("{host} · {}", workspace.display()),
    );
    let destination_location = format!("{} · {}", destination.host, path.display());
    let detail = summary(
        snapshot.preview(),
        &source_location,
        &destination_location,
        already_copied,
    );
    let screenshot = proof.map(|proof| proof.path.clone());
    on_main(target, move |controller| {
        let mtm = controller.mtm();
        let alert = confirmation(mtm, &detail, already_copied);
        let accepted = if let Some(path) = screenshot {
            alert.layout();
            let window = alert.window();
            window.makeKeyAndOrderFront(None);
            assert!(capture(&window, &path));
            window.orderOut(None);
            true
        } else {
            alert.runModal() == NSAlertSecondButtonReturn
        };
        if accepted {
            controller.update(|state| state.status("Verifying the copy on the destination owner…"));
        }
        accepted
    })?
    .then_some(())
    .ok_or_else(cancelled)?;
    if !already_copied {
        let verified = match snapshot {
            Snapshot::Local(snapshot) => receiver.stage_local(&name, &snapshot)?,
            Snapshot::Remote(snapshot) => snapshot.stage(&receiver, &name)?,
        };
        // A disappearing source window must not publish a staged copy.
        on_main(target, |_| ())?;
        if let Err(error) = verified.publish() {
            if receiver.published(&name, &id).ok().flatten().is_none() {
                return Err(error);
            }
        }
    }
    let (workspace, _) = receiver.open_published(&name, &id).map_err(|error| {
        io::Error::other(format!(
            "The copy is saved at {destination_location}. Its owner could not open. {error}"
        ))
    })?;
    destination.workspace = workspace;
    destination.copied = true;
    destination.validate()?;
    Ok(destination)
}

#[cfg(debug_assertions)]
pub(super) fn verify(controller: &Controller, screenshot: &Path) {
    #[derive(serde::Deserialize)]
    struct Fixture {
        destination: RemoteProject,
        name: String,
        selected: Vec<String>,
    }
    let fixture: Fixture = serde_json::from_slice(
        &std::fs::read(screenshot.with_extension("target.json"))
            .expect("workspace transfer fixture"),
    )
    .expect("workspace transfer inputs");
    let source = source_for(
        controller
            .ivars()
            .0
            .borrow()
            .as_ref()
            .expect("Kraken state"),
    );
    run(
        controller,
        source,
        fixture.destination,
        fixture.name,
        Some(Proof {
            path: screenshot.to_owned(),
            selected: fixture.selected,
        }),
    );
}

pub(super) fn on_main<T: Send + 'static>(
    target: &Target,
    call: impl FnOnce(&Controller) -> T + Send + 'static,
) -> io::Result<T> {
    let target = Arc::clone(target);
    let (send, response) = std::sync::mpsc::channel();
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("main dispatch queue");
        if let Some(controller) = target.get(mtm).load() {
            let _ = send.send(call(&controller));
        }
    });
    response.recv().map_err(|_| cancelled())
}

fn epoch(socket: &Path, workspace: &Path) -> io::Result<String> {
    match call(
        socket,
        Operation::OwnerHello {
            workspace: workspace.to_owned(),
        },
    )? {
        Reply::Hello { engine } => Ok(engine),
        _ => Err(io::Error::other(
            "The workspace owner did not accept the connection.",
        )),
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Workspace copy cancelled.")
}

fn choose_name(mtm: MainThreadMarker, source: &Path, destination: &RemoteProject) -> Option<String> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Name the Destination Folder"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "Inside {} · {}",
        destination.host,
        destination.workspace.display()
    )));
    let input = text_input(mtm, rect(0., 0., 500., 26.));
    input.setAccessibilityLabel(Some(&NSString::from_str("New folder name")));
    input.setStringValue(&NSString::from_str(source.file_name()?.to_str()?));
    alert.setAccessoryView(Some(&input));
    alert.window().setInitialFirstResponder(Some(&input));
    alert.addButtonWithTitle(&NSString::from_str("Review Copy…"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    (alert.runModal() == NSAlertFirstButtonReturn).then(|| input.stringValue().to_string())
}

fn choose_files(mtm: MainThreadMarker, paths: &[String]) -> Option<Vec<String>> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Include Untracked Files"));
    let height = paths.len() as f64 * 24.;
    let width = 605.;
    let viewport = height.min(310.);
    let content = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., width, height));
    let buttons = paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            let checkbox = unsafe {
                NSButton::checkboxWithTitle_target_action(
                    &NSString::from_str(path),
                    None,
                    None,
                    mtm,
                )
            };
            checkbox.setFrame(rect(
                5.,
                height - (index + 1) as f64 * 24.,
                width - 26.,
                24.,
            ));
            checkbox.setToolTip(Some(&NSString::from_str(path)));
            content.addSubview(&checkbox);
            checkbox
        })
        .collect::<Vec<_>>();
    let scroll =
        NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., width, viewport));
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setDocumentView(Some(&content));
    scroll
        .contentView()
        .scrollToPoint(NSPoint::new(0., height - viewport));
    alert.setAccessoryView(Some(&scroll));
    alert.addButtonWithTitle(&NSString::from_str("Review Copy…"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    (alert.runModal() == NSAlertFirstButtonReturn).then(|| {
        paths
            .iter()
            .zip(buttons)
            .filter(|(_, button)| button.state() == NSControlStateValueOn)
            .map(|(path, _)| path.clone())
            .collect()
    })
}

fn summary(preview: &Preview, source: &str, destination: &str, already_copied: bool) -> String {
    let branch = preview
        .branch
        .as_deref()
        .map(|branch| branch.trim_start_matches("refs/heads/"))
        .unwrap_or("Detached HEAD");
    let collision = if already_copied {
        "Verified copy already exists"
    } else {
        "Destination folder is available"
    };
    let mut text = format!(
        "Source\n{source}\n\nDestination\n{destination}\n{collision}\n\n{branch} · {}",
        preview.commit
    );
    for (title, paths) in [
        ("Staged changes", &preview.staged),
        ("Unstaged changes", &preview.unstaged),
        ("Untracked files to include", &preview.untracked),
    ] {
        text.push_str(&format!("\n\n{title}\n"));
        if paths.is_empty() {
            text.push_str("None");
        } else {
            text.push_str(&paths.join("\n"));
        }
    }
    text
}

fn confirmation(mtm: MainThreadMarker, detail: &str, already_copied: bool) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Review the Workspace Copy"));
    let preview = terminal_preview(mtm, detail, None, 620., 350.);
    alert.setAccessoryView(Some(&preview));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str(if already_copied {
        "Open Copy"
    } else {
        "Copy and Open"
    }));
    alert
}
