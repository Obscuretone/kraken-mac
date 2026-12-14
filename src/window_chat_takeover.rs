use super::*;
use kraken::codex_handoff_store::Transfer;
use kraken::desktop_bridge::{Operation, Reply, call, call_from, chat_handoff, workspace_transfer::Owner};
use kraken::chat_control::{Change, Key};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use window_workspace_transfer::{Target, on_main};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingHandoff {
    transfer: Transfer,
    source_host: String,
    title: String,
    text: String,
    attachments: Vec<PathBuf>,
}

pub(super) struct Incoming {
    chat: chat_handoff::OpenChat,
    reply: Sender<Result<(), crate::engine::NativeSendError>>,
}

struct Source {
    host: String,
    workspace: PathBuf,
    socket: PathBuf,
    journal: PathBuf,
}

struct ReviewFixture {
    snapshot: PathBuf,
    destination: PathBuf,
    confirm: bool,
    stop: Option<bool>,
    quit_after: bool,
}

pub(super) fn journal_path(tabs: &Path) -> PathBuf {
    tabs.with_extension("chat-handoff.json")
}

pub(super) fn pending_thread(tabs: &Path) -> Option<String> {
    read_pending(&journal_path(tabs))
        .ok()
        .flatten()
        .map(|pending| pending.transfer.thread)
}

pub(super) fn available(state: &State) -> bool {
    state.owner_link.is_some() && !state.inspection_only() && state.chats_file.is_some()
}

pub(super) fn start(controller: &Controller, thread: String, title: String) {
    start_review(controller, thread, title, None, false);
}

fn local_frontend_name() -> String {
    kraken::owner_link::hostname().unwrap_or_else(|_| "Mac app".into())
}

fn choose_controller(target: &Target, devices: Vec<kraken::chat_control::Frontend>, here: &str) -> io::Result<String> {
    let devices: Vec<_> = devices.into_iter().filter(|device| device.id != here).collect();
    if devices.is_empty() {
        return Err(io::Error::other("Open the chat on the destination device to make it available for control."));
    }
    on_main(target, move |controller| {
        let mtm = controller.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("Choose the controlling frontend"));
        let picker = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), rect(0., 0., 400., 29.), false);
        for device in &devices {
            picker.addItemWithTitle(&NSString::from_str(&format!("{} · {}", device.name, &device.id[..8])));
        }
        alert.setAccessoryView(Some(&picker));
        alert.addButtonWithTitle(&NSString::from_str("Choose"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        (alert.runModal() == NSAlertFirstButtonReturn).then(|| devices[picker.indexOfSelectedItem() as usize].id.clone())
    })?.ok_or_else(cancelled)
}

fn next_controller(target: &Target, actor: Option<&chat_handoff::Controller<'_>>, owner: &Owner<'_>, thread: &str, both: bool) -> io::Result<Option<String>> {
    if !both { return Ok(None); }
    let actor = actor.ok_or_else(|| io::Error::other("Choose a controlling frontend."))?;
    let status = actor.control(owner, thread, Change::Read)?;
    choose_controller(target, status.available, &status.here.id).map(Some)
}

fn start_review(
    controller: &Controller,
    thread: String,
    title: String,
    fixture: Option<ReviewFixture>,
    both: bool,
) {
    let (source, source_view) = {
        let state = controller.ivars().0.borrow();
        let Some(state) = state
            .as_ref()
            .filter(|state| available(state) && !state.chat_takeover_busy)
        else {
            return;
        };
        let (Some(host), Some(tunnel), Some(tabs)) = (
            state.projects.remote_host(),
            &state.owner_link,
            &state.chats_file,
        ) else {
            return;
        };
        (Source {
            host: host.to_owned(),
            workspace: state.projects.current().to_owned(),
            socket: tunnel.socket().to_owned(),
            journal: journal_path(tabs),
        }, state.chat.id)
    };
    let host_navigation = window_installations::host_for(controller).and_then(|host| {
        host.ivars().0.borrow().as_ref().map(|state| state.owner_open_request)
    });
    let Some(catalog) = crate::local_projects_file() else {
        return;
    };
    let pending = match read_pending(&source.journal) {
        Ok(pending) => pending,
        Err(error) => return show_error(controller, &error.to_string()),
    };
    let destination = if let Some(pending) = &pending {
        if pending.transfer.thread != thread
            || pending.transfer.source_workspace != source.workspace
            || pending.source_host != source.host
        {
            return show_error(controller, "Finish the other chat’s pending handoff first.");
        }
        pending.transfer.destination_workspace.clone()
    } else {
        let entries = match ProjectBook::saved_local_projects(&catalog) {
            Ok(projects) => projects,
            Err(error) => return show_error(controller, &error.to_string()),
        };
        if entries.is_empty() {
            return show_error(
                controller,
                "Add the destination checkout as a project in the local Kraken window first.",
            );
        }
        let workspace = match &fixture {
            Some(fixture) => entries
                .iter()
                .find(|entry| entry.folder == fixture.destination)
                .map(|entry| entry.folder.clone()),
            None => choose_local(controller.mtm(), &entries),
        };
        let Some(workspace) = workspace else {
            return;
        };
        workspace
    };
    let socket = crate::local_chat_handoff_socket(&catalog);
    let target = Arc::new(MainThreadBound::new(
        objc2::rc::Weak::new(controller),
        controller.mtm(),
    ));
    controller.update(|state| {
        state.chat_takeover_busy = true;
        state.status(if pending.is_some() {
            "Finishing Take Over…"
        } else {
            "Checking the workspace owners…"
        });
    });
    std::thread::spawn(move || {
        let result = run(
            &target,
            &source,
            &socket,
            &destination,
            thread,
            title,
            pending,
            fixture.as_ref(),
            both,
        );
        let remaining = read_pending(&source.journal)
            .ok()
            .flatten()
            .map(|pending| pending.transfer.thread);
        let _ = on_main(&target, move |controller| {
            let mut follow = false;
            controller.update(|state| {
                state.chat_takeover_busy = false;
                state.chat_takeover_pending = remaining;
                if let Ok(pending) = &result {
                    set_catalog_handoff(state, &source.workspace, &pending.transfer.thread,
                        kraken::engine::CodexCatalogHandoff::Released);
                    if state.chat.workspace == source.workspace
                        && state.chat.thread.as_deref() == Some(&pending.transfer.thread)
                    {
                        let current = state.editor_prompt();
                        if current.text == pending.text
                            && current.attachments == pending.attachments
                        {
                            state.views.input.setString(&NSString::from_str(""));
                            state.attachments.clear();
                            state.show_attachments();
                            state.persist_selection();
                        }
                        state.codex_writer = Some(CodexWriter::Released);
                        follow = state.chat.id == source_view;
                    }
                    state.status("Chat opened in local Kraken.");
                    state.show_chat_header();
                }
            });
            if follow && let (Some(navigation), Ok(pending)) = (host_navigation, &result)
                && let Some(host) = window_installations::host_for(controller)
            {
                let still_showing = host.ivars().0.borrow().as_ref().is_some_and(|state| {
                    state.owner_open_request == navigation
                        && state.chat.workspace == pending.transfer.destination_workspace
                        && state.active_thread.as_deref() == Some(&pending.transfer.thread)
                        && state.chat.takeover.as_deref() == Some(&pending.transfer.id)
                });
                if still_showing {
                    window_installations::dismiss_embedded_chat(&host);
                    host.update(|state| state.mark_active_chat_viewed());
                }
            }
            if let Some(fixture) = fixture {
                let outcome = result
                    .as_ref()
                    .err()
                    .map_or("opened".into(), |error| error.to_string());
                fs::write(fixture.snapshot.with_extension("outcome.txt"), outcome)
                    .expect("Take Over fixture outcome");
                if fixture.quit_after {
                    NSApplication::sharedApplication(controller.mtm()).terminate(None);
                }
                return;
            }
            match result {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    controller.update(|state| state.status("Take Over cancelled."));
                }
                Err(error) => show_error(controller, &error.to_string()),
                Ok(_) => (),
            }
        });
    });
}

fn run(
    target: &Target,
    source: &Source,
    socket: &Path,
    workspace: &Path,
    thread: String,
    title: String,
    pending: Option<PendingHandoff>,
    fixture: Option<&ReviewFixture>,
    both: bool,
) -> io::Result<PendingHandoff> {
    let dest_epoch = chat_handoff::epoch(socket, workspace).map_err(|error| {
        io::Error::other(format!(
            "Open the local Kraken workspace before continuing. {error}"
        ))
    })?;
    let source_epoch = chat_handoff::epoch(&source.socket, &source.workspace)?;
    let origin = Owner {
        socket: &source.socket,
        workspace: &source.workspace,
        engine: &source_epoch,
    };
    let destination = Owner {
        socket,
        workspace,
        engine: &dest_epoch,
    };
    let journal = &source.journal;
    let key = fixture.is_none().then(Key::local).transpose()?;
    let name = local_frontend_name();
    let actor = key.as_ref().map(|key| chat_handoff::Controller { key, name: &name });
    let pending = match pending {
        Some(pending) => pending,
        None => {
            let next = next_controller(target, actor.as_ref(), &origin, &thread, both)?;
            stop_selected_turn(
                target,
                &origin,
                &thread,
                &title,
                fixture.and_then(|fixture| fixture.stop),
                key.as_ref(),
            )?;
            on_main(target, |controller| {
                controller.update(|state| state.status("Verifying the chat and its attachments…"))
            })?;
            let destination_identity = socket
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or_else(|| io::Error::other("The local owner identity is unavailable."))?;
            let staged = chat_handoff::prepare_move(&origin, &destination, &thread, destination_identity, actor.as_ref(), next.as_deref())?;
            let detail = review_text(source, workspace, &title, &staged);
            let selected = thread.clone();
            let capture = fixture.map(|fixture| (fixture.snapshot.clone(), fixture.confirm));
            let draft = on_main(target, move |controller| {
                review(controller, "Review Take Over", "Take Over", &detail, &selected, capture)
            });
            let draft = match draft {
                Ok(Some(draft)) => draft,
                outcome => {
                    chat_handoff::cancel(&destination, staged)?;
                    return Err(outcome.err().unwrap_or_else(cancelled));
                }
            };
            let pending = PendingHandoff {
                transfer: staged.transfer.clone(),
                source_host: source.host.clone(),
                title: title[..title.floor_char_boundary(title.len().min(160))].to_owned(),
                text: draft.text,
                attachments: draft.attachments,
            };
            if let Err(error) = save_pending(journal, &pending) {
                if !journal.exists() {
                    let _ = chat_handoff::cancel(&destination, staged);
                }
                return Err(error);
            }
            on_main(target, move |controller| {
                controller.update(|state| {
                    state.chat_takeover_pending = Some(thread);
                    state.status("Releasing the source and opening the chat on this Mac…");
                })
            })?;
            pending
        }
    };
    if fixture.is_none() && !claude_store::is_thread(&pending.transfer.thread) {
        if let Err(error) = kraken::profile_sync::pull(&source.socket, &source.workspace, Some(workspace)) {
            on_main(target, move |controller| controller.update(|state| {
                state.notice(&format!("Could not import the remote project's shared configuration. {error}"));
            }))?;
        }
    }
    chat_handoff::finish_move(&origin, &destination, &pending.transfer, key.as_ref())?;
    chat_handoff::open_local(
        &destination,
        chat_handoff::OpenChat {
            stage: pending.transfer.id.clone(),
            thread: pending.transfer.thread.clone(),
            title: pending.title.clone(),
            text: pending.text.clone(),
            attachments: pending.attachments.clone(),
        },
    )?;
    fs::remove_file(journal)?;
    File::open(journal.parent().expect("handoff journal directory"))?.sync_all()?;
    Ok(pending)
}

fn stop_selected_turn(
    target: &Target,
    source: &Owner<'_>,
    thread: &str,
    title: &str,
    fixture_answer: Option<bool>,
    key: Option<&Key>,
) -> io::Result<()> {
    let inspect = || {
        call(
            source.socket,
            Operation::Inspect {
                engine: source.engine.to_owned(),
                thread: thread.to_owned(),
                workspace: source.workspace.to_owned(),
            },
        )
    };
    let Reply::NativeView { view } = inspect()? else {
        return Err(io::Error::other("Could not check the source chat."));
    };
    if !view.running && !view.recovering {
        return Ok(());
    }
    let turn_id = view.turn_id.filter(|_| view.running).ok_or_else(|| {
        io::Error::other("The source is recovering a turn. Wait for it to finish.")
    })?;
    let title = title.to_owned();
    let accepted = on_main(target, move |controller| {
        let alert = NSAlert::new(controller.mtm());
        alert.setMessageText(&NSString::from_str("Stop the current turn?"));
        alert.setInformativeText(&NSString::from_str(&format!(
            "“{title}” is running on the source. Stop this turn before reviewing Take Over."
        )));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.addButtonWithTitle(&NSString::from_str("Stop Turn"));
        fixture_answer.unwrap_or_else(|| alert.runModal() == NSAlertSecondButtonReturn)
    })?;
    if !accepted {
        return Err(cancelled());
    }
    let request_id = claude_store::new_session_id()?;
    let stop = Operation::Stop {
            engine: source.engine.to_owned(),
            request_id: request_id.clone(),
            thread: thread.to_owned(),
            workspace: source.workspace.to_owned(),
            turn_id,
        };
    let mut response = if let Some(key) = key { call_from(source.socket, key, stop)? }
        else { call(source.socket, stop)? };
    let deadline = Instant::now() + Duration::from_secs(8);
    while response == Reply::Pending && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        response = call(
            source.socket,
            Operation::Receipt {
                engine: source.engine.to_owned(),
                request_id: request_id.clone(),
            },
        )?;
    }
    if response == Reply::Accepted {
        while Instant::now() < deadline {
            if matches!(inspect()?, Reply::NativeView { view } if !view.running && !view.recovering)
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Err(io::Error::other(
        "The original turn has not stopped. Check the source chat and try again.",
    ))
}

fn choose_local(mtm: MainThreadMarker, projects: &[crate::projects::Project]) -> Option<PathBuf> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Choose a Local Checkout"));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(0., 0., 520., 30.),
        false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str("Local destination checkout")));
    for project in projects {
        picker.addItemWithTitle(&NSString::from_str(&format!(
            "{} · {}",
            project.name,
            project.folder.display()
        )));
    }
    alert.setAccessoryView(Some(&picker));
    alert.addButtonWithTitle(&NSString::from_str("Choose"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if alert.runModal() != NSAlertFirstButtonReturn {
        return None;
    }
    projects
        .get(usize::try_from(picker.indexOfSelectedItem()).ok()?)
        .map(|project| project.folder.clone())
}

fn review_text(
    source: &Source,
    destination: &Path,
    title: &str,
    staged: &chat_handoff::StagedChat,
) -> String {
    format!(
        "{title}\n\nSource\n{} · {}\n\nThis Mac\n{}\n\nCodex provider {}\nSaved chat history · Checkpoints {} · Images {} · {}\n\nThe source will give up write access.\nYour draft will open on this Mac and wait for Send.",
        source.host,
        source.workspace.display(),
        destination.display(),
        staged.transfer.provider,
        staged.checkpoints,
        staged.images,
        decimal_bytes(staged.bytes)
    )
}

fn decimal_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.)
    } else {
        format!("{:.1} KB", bytes as f64 / 1_000.)
    }
}

fn review(
    controller: &Controller,
    heading: &str,
    button: &str,
    detail: &str,
    thread: &str,
    fixture: Option<(PathBuf, bool)>,
) -> Option<Prompt> {
    let mtm = controller.mtm();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(heading));
    alert.setAccessoryView(Some(&terminal_preview(mtm, detail, None, 590., 250.)));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str(button));
    let confirm = if let Some((path, confirm)) = fixture {
        alert.layout();
        let window = alert.window();
        window.makeKeyAndOrderFront(None);
        assert!(capture(&window, &path));
        window.orderOut(None);
        confirm
    } else {
        alert.runModal() == NSAlertSecondButtonReturn
    };
    if !confirm {
        return None;
    }
    let state = controller.ivars().0.borrow();
    let draft = state
        .as_ref()
        .filter(|state| state.chat.thread.as_deref() == Some(thread))?
        .editor_prompt();
    (draft.text.len() <= crate::engine::INPUT_LIMIT).then_some(draft)
}

#[cfg(debug_assertions)]
pub(super) fn verify(controller: &Controller, snapshot: PathBuf) {
    #[derive(Deserialize)]
    struct Case {
        destination: PathBuf,
        confirm: bool,
        stop: Option<bool>,
    }
    let case: Case = serde_json::from_slice(
        &fs::read(snapshot.with_extension("target.json")).expect("chat handoff fixture"),
    )
    .expect("chat handoff fixture data");
    let (thread, title) = {
        let state = controller.ivars().0.borrow();
        let state = state.as_ref().expect("source window");
        assert!(available(state));
        (
            state.chat.thread.clone().expect("source chat"),
            state.chat.title.clone(),
        )
    };
    start_review(
        controller,
        thread,
        title,
        Some(ReviewFixture {
            snapshot,
            destination: case.destination,
            confirm: case.confirm,
            stop: case.stop,
            quit_after: true,
        }),
        false,
    );
}

#[cfg(debug_assertions)]
pub(super) fn verify_return(controller: &Controller, thread: String, title: String, destination: PathBuf, snapshot: PathBuf) {
    start_review(controller, thread, title, Some(ReviewFixture {
        snapshot, destination, confirm: true, stop: None, quit_after: false,
    }), false);
}

fn read_pending(path: &Path) -> io::Result<Option<PendingHandoff>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let pending = serde_json::from_reader(file.take(2 * 1024 * 1024))?;
    Ok(Some(pending))
}

fn save_pending(path: &Path, pending: &PendingHandoff) -> io::Result<()> {
    let directory = path.parent().expect("handoff journal directory");
    fs::create_dir_all(directory)?;
    crate::projects::write_private(path, &serde_json::to_vec(pending)?)?;
    File::open(directory)?.sync_all()
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Take Over cancelled.")
}

fn show_error(controller: &Controller, message: &str) {
    show_handoff_error(controller, "Take Over", message, None);
}

fn show_handoff_error(controller: &Controller, heading: &str, message: &str, snapshot: Option<PathBuf>) {
    controller.update(|state| state.status(message));
    let alert = NSAlert::new(controller.mtm());
    alert.setMessageText(&NSString::from_str(heading));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    if let Some(path) = snapshot {
        alert.layout();
        let window = alert.window();
        window.makeKeyAndOrderFront(None);
        assert!(capture(&window, &path));
        window.orderOut(None);
    } else {
        alert.runModal();
    }
}

struct Remote {
    host: String,
    installation_id: String,
    workspace: PathBuf,
    socket: PathBuf,
    controller: Retained<Controller>,
}

fn destinations(connected_only: bool) -> impl Iterator<Item = Remote> {
    installation_controllers().into_iter().filter_map(move |controller| {
        let remote = {
            let ivars = controller.ivars().0.try_borrow().ok()?;
            let state = ivars.as_ref().filter(|state| (!connected_only || state.connected) && !state.inspection_only())?;
            let link = state.owner_link.as_ref()?;
            Remote {
                host: state.projects.remote_host().unwrap_or_else(|| link.hostname()).to_owned(),
                installation_id: link.installation_id().to_owned(),
                workspace: state.projects.current().to_owned(),
                socket: link.socket().to_owned(),
                controller: controller.clone(),
            }
        };
        Some(remote)
    })
}

pub(super) fn single_remote_host() -> Option<String> {
    let mut destinations = destinations(true);
    let first = destinations.next()?;
    destinations.next().is_none().then_some(first.host)
}

fn choose_remote(mtm: MainThreadMarker, mut destinations: Vec<Remote>, _fixture: Option<&Path>) -> Option<Remote> {
    destinations.sort_by(|left, right| {
        (&left.host, &left.workspace, &left.installation_id).cmp(&(&right.host, &right.workspace, &right.installation_id))
    });
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Choose Where to Run This Chat"));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm), rect(0., 0., 520., 30.), false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str("Destination installation")));
    for remote in &destinations {
        let same_label = destinations.iter().filter(|other| {
            remote.host == other.host && remote.workspace == other.workspace
        }).count() > 1;
        let mut title = format!("{} · {}", remote.host, remote.workspace.display());
        if same_label {
            title = format!("{} · {} · {}", remote.host, remote.installation_id, remote.workspace.display());
        }
        let title = NSString::from_str(&title);
        picker.addItemWithTitle(&title);
        if let Some(item) = picker.lastItem() {
            item.setToolTip(Some(&title));
        }
    }
    alert.setAccessoryView(Some(&picker));
    alert.addButtonWithTitle(&NSString::from_str("Continue"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    #[cfg(debug_assertions)]
    if let Some(review) = _fixture {
        let id = std::env::var("KRAKEN_FIXTURE_MOVE_DESTINATION").expect("fixture destination identity");
        let index = destinations.iter().position(|remote| remote.installation_id == id).expect("fixture destination is connected");
        assert_eq!(picker.numberOfItems(), destinations.len() as isize);
        picker.selectItemAtIndex(index as isize);
        assert_eq!(picker.indexOfSelectedItem(), index as isize);
        alert.layout();
        let window = alert.window();
        // A standalone bitmap does not include AppKit's alert backdrop.
        if let Some(content) = window.contentView() {
            let background = panel(mtm, content.bounds(), &NSColor::windowBackgroundColor(), 0., &content);
            content.addSubview_positioned_relativeTo(&background, NSWindowOrderingMode::Below, None);
        }
        window.makeKeyAndOrderFront(None);
        assert!(capture(&window, &review.with_extension("destination.png")));
        window.orderOut(None);
        return Some(destinations.swap_remove(index));
    }
    if alert.runModal() != NSAlertFirstButtonReturn {
        return None;
    }
    let index = usize::try_from(picker.indexOfSelectedItem()).ok()?;
    destinations.into_iter().nth(index)
}

pub(super) fn move_journal(tabs: &Path) -> PathBuf {
    tabs.with_extension("chat-move.json")
}

/// A Mac window can move a chat out when a remote workspace is connected.
pub(super) fn can_move(state: &State) -> bool {
    state.owner_link.is_none() && state.chats_file.is_some() && !state.chat_takeover_busy
        && destinations(true).next().is_some()
}

pub(super) fn pending_move(state: &State, thread: &str) -> bool {
    state.chats_file.as_ref().and_then(|tabs| read_pending(&move_journal(tabs)).ok().flatten())
        .is_some_and(|pending| pending.transfer.thread == thread)
}

/// Gives this Mac's chat to the connected remote workspace: the same signed
/// handoff as Take Over with the roles swapped. The Mac releases and fences
/// the chat, then follows the confirmed destination in the current window.
pub(super) fn start_move(controller: &Controller, thread: String, title: String, both: bool) {
    start_move_with_review(controller, thread, title, both, None, None);
}

pub(super) fn move_to(controller: &Controller, thread: String, title: String, destination: (String, PathBuf), review: Option<PathBuf>) {
    start_move_with_review(controller, thread, title, false, Some(destination), review);
}

#[cfg(debug_assertions)]
pub(super) fn verify_move(controller: &Controller, thread: String, title: String, review: PathBuf) {
    start_move_with_review(controller, thread, title, false, None, Some(review));
}

fn start_move_with_review(controller: &Controller, thread: String, title: String, both: bool, selected: Option<(String, PathBuf)>, review_fixture: Option<PathBuf>) {
    let error_snapshot = review_fixture.as_ref().map(|path| path.with_extension("error.png"));
    let Some(catalog) = crate::local_projects_file() else { return };
    let (source, view, navigation) = {
        let state = controller.ivars().0.borrow();
        let Some(state) = state.as_ref().filter(|state| state.owner_link.is_none() && !state.chat_takeover_busy) else { return };
        let Some(tabs) = &state.chats_file else { return };
        (Source {
            host: "This Mac".into(),
            workspace: state.projects.current().to_owned(),
            socket: crate::local_chat_handoff_socket(&catalog),
            journal: move_journal(tabs),
        }, state.chat.id, state.owner_open_request)
    };
    let pending = match read_pending(&source.journal) {
        Ok(Some(pending)) if pending.transfer.thread != thread
            || pending.transfer.source_workspace != source.workspace =>
        {
            return show_handoff_error(controller, "Move Chat", "Finish the other chat’s pending move first.", error_snapshot);
        }
        Ok(pending) => pending,
        Err(error) => return show_handoff_error(controller, "Move Chat", &error.to_string(), error_snapshot),
    };
    let remote = if let Some(pending) = &pending {
        if selected.as_ref().is_some_and(|(installation, workspace)| {
            *installation != pending.transfer.destination_owner || *workspace != pending.transfer.destination_workspace
        }) {
            let message = format!("Finish moving this chat to {} before choosing another destination.", pending.source_host);
            return show_handoff_error(controller, "Move Chat", &message, error_snapshot);
        }
        destinations(selected.is_none()).find(|remote| {
            remote.installation_id == pending.transfer.destination_owner
                && remote.workspace == pending.transfer.destination_workspace
        })
    } else if let Some((installation, workspace)) = &selected {
        destinations(false).find(|remote| remote.installation_id == *installation && remote.workspace == *workspace)
    } else {
        let mut destinations: Vec<_> = destinations(true).collect();
        if destinations.len() > 1 {
            let chosen = choose_remote(controller.mtm(), destinations, review_fixture.as_deref());
            if chosen.is_none() {
                controller.update(|state| state.status("Move cancelled."));
                return;
            }
            chosen
        } else {
            destinations.pop()
        }
    };
    let Some(remote) = remote else {
        let message = pending.as_ref().map_or_else(
            || "Connect a linked installation in the Runs on menu first.".into(),
            |pending| format!("Reconnect {} to finish moving this chat.", pending.source_host),
        );
        return show_handoff_error(controller, "Move Chat", &message, error_snapshot);
    };
    let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(controller), controller.mtm()));
    let destination = Arc::new(MainThreadBound::new(remote.controller.clone(), controller.mtm()));
    let host = remote.host.clone();
    let mut started = false;
    controller.update(|state| {
        if state.chat_takeover_busy || state.chat.id != view || state.owner_open_request != navigation
            || state.chat.workspace != source.workspace || state.active_thread.as_deref() != Some(&thread)
        {
            return;
        }
        state.persist_selection();
        state.chat_takeover_busy = true;
        state.status(&format!("Moving the chat to {host}…"));
        started = true;
    });
    if !started {
        return;
    }
    std::thread::spawn(move || {
        let result = run_move(&target, &source, &remote.socket, &remote.workspace, &remote.host, &remote.installation_id, thread, title, pending, both, review_fixture);
        let _ = on_main(&target, move |controller| {
            let mut follow = false;
            controller.update(|state| {
                state.chat_takeover_busy = false;
                if let Ok(moved) = &result {
                    set_catalog_handoff(state, &source.workspace, &moved.transfer.thread,
                        kraken::engine::CodexCatalogHandoff::Released);
                    if state.chat.workspace == source.workspace && state.chat.thread.as_deref() == Some(&moved.transfer.thread) {
                        state.codex_writer = Some(CodexWriter::Released);
                        follow = state.chat.id == view && state.owner_open_request == navigation;
                    }
                    state.show_chat_header();
                }
            });
            match result {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    controller.update(|state| state.status("Move cancelled."));
                }
                Err(error) => show_handoff_error(controller, "Move Chat", &error.to_string(), error_snapshot),
                Ok(moved) if follow => {
                    let remote = destination.get(controller.mtm()).clone();
                    window_installations::open_moved_chat(controller, &remote, moved.transfer.destination_workspace,
                        moved.transfer.thread, moved.title, moved.text);
                }
                Ok(moved) => controller.update(|state| state.status(&format!("Chat moved to {}.", moved.source_host))),
            }
        });
    });
}

fn run_move(
    target: &Target,
    source: &Source,
    socket: &Path,
    workspace: &Path,
    host: &str,
    installation_id: &str,
    thread: String,
    title: String,
    pending: Option<PendingHandoff>,
    both: bool,
    review_fixture: Option<PathBuf>,
) -> io::Result<PendingHandoff> {
    let origin_epoch = chat_handoff::epoch(&source.socket, &source.workspace)?;
    let remote_epoch = chat_handoff::epoch(socket, workspace)
        .map_err(|error| io::Error::other(format!("{host} is not reachable. {error}")))?;
    let origin = Owner { socket: &source.socket, workspace: &source.workspace, engine: &origin_epoch };
    let destination = Owner { socket, workspace, engine: &remote_epoch };
    let fixture = std::env::var("CODEX_CLIENT_VISUAL_FIXTURE").as_deref() == Ok("1");
    let key = (!fixture).then(Key::local).transpose()?;
    let name = local_frontend_name();
    let actor = key.as_ref().map(|key| chat_handoff::Controller { key, name: &name });
    let both = both || pending.as_ref().and_then(|pending| pending.transfer.control.as_ref())
        .is_some_and(|control| control.before.frontend.id != control.after.frontend.id);
    let pending = match pending {
        Some(mut pending) if !chat_handoff::move_needs_review(&origin, &pending.transfer)? => {
            let selected = (source.workspace.clone(), Some(thread.clone()));
            let draft = on_main(target, move |controller| {
                controller.ivars().0.borrow().as_ref().filter(|state| state.chat.key() == selected)
                    .map(State::editor_prompt)
            })?.ok_or_else(cancelled)?;
            if draft.text.len() > INPUT_LIMIT {
                return Err(io::Error::other("Shorten the draft before finishing this move."));
            }
            if draft.text != pending.text {
                pending.text = draft.text;
                save_pending(&source.journal, &pending)?;
            }
            Some(pending)
        }
        _ => None,
    };
    let pending = match pending {
        Some(pending) => pending,
        None => {
            let next = next_controller(target, actor.as_ref(), &origin, &thread, both)?;
            stop_selected_turn(target, &origin, &thread, &title, None, key.as_ref())?;
            on_main(target, |controller| {
                controller.update(|state| state.status("Verifying the chat and its attachments…"))
            })?;
            let staged = chat_handoff::prepare_move(&origin, &destination, &thread, installation_id, actor.as_ref(), next.as_deref())?;
            let detail = format!(
                "{title}\n\nThis Mac\n{}\n\n{host}\n{}\n\nCodex provider {}\nSaved chat history · Checkpoints {} · Images {} · {}\n\nThis Mac will give up write access.\nYour draft text will open on {host} and wait for Send. Attachments stay on this Mac.",
                source.workspace.display(),
                workspace.display(),
                staged.transfer.provider,
                staged.checkpoints,
                staged.images,
                decimal_bytes(staged.bytes),
            );
            let selected = thread.clone();
            let snapshot = review_fixture.clone().map(|path| (path, true));
            let draft = on_main(target, move |controller| {
                review(controller, "Review Move", "Move", &detail, &selected, snapshot)
            });
            let draft = match draft {
                Ok(Some(draft)) => draft,
                outcome => {
                    chat_handoff::cancel(&destination, staged)?;
                    return Err(outcome.err().unwrap_or_else(cancelled));
                }
            };
            let pending = PendingHandoff {
                transfer: staged.transfer.clone(),
                source_host: host.to_owned(),
                title: title[..title.floor_char_boundary(title.len().min(160))].to_owned(),
                text: draft.text,
                attachments: Vec::new(),
            };
            if let Err(error) = save_pending(&source.journal, &pending) {
                if let Ok(saved) = read_pending(&source.journal)
                    && saved.is_none_or(|saved| saved.transfer.id != pending.transfer.id)
                {
                    let _ = chat_handoff::cancel(&destination, staged);
                }
                return Err(error);
            }
            pending
        }
    };
    if std::env::var("CODEX_CLIENT_VISUAL_FIXTURE").as_deref() != Ok("1")
        && !claude_store::is_thread(&pending.transfer.thread)
    {
        if let Err(error) = kraken::profile_sync::push(socket, workspace, Some(&source.workspace)) {
            on_main(target, move |controller| controller.update(|state| {
                state.notice(&format!("Could not share the project's configuration with the destination. {error}"));
            }))?;
        }
    }
    #[cfg(debug_assertions)]
    if let Some(path) = review_fixture.filter(|path| path.ends_with("execution-move.review.png")
        && matches!(std::env::var("KRAKEN_FIXTURE_MOVE_CASE").as_deref(), Ok("offline" | "reconnect" | "changed" | "multi")))
    {
        // The fixture drops its connection after review so finish_move sees
        // the same outage that can occur before the destination confirms.
        let signal = path.with_extension("continue");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !signal.is_file() {
            if Instant::now() >= deadline {
                return Err(io::Error::other("The fixture did not signal the destination outage."));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    chat_handoff::finish_move(&origin, &destination, &pending.transfer, key.as_ref())
        .map_err(|error| io::Error::new(error.kind(), format!("Could not finish moving the chat to {host}. {error}")))?;
    fs::remove_file(&source.journal)?;
    File::open(source.journal.parent().expect("move journal directory"))?.sync_all()?;
    Ok(pending)
}

fn set_catalog_handoff(state: &mut State, workspace: &Path, thread: &str, handoff: kraken::engine::CodexCatalogHandoff) {
    let rows = match &mut state.all_project_chats {
        Some(all) => all.project_rows_mut(workspace),
        None if state.projects.current() == workspace => Some(&mut state.threads),
        None => None,
    };
    if let Some(row) = rows.and_then(|rows| rows.iter_mut().find(|row| row.id == thread)) {
        row.codex_handoff = Some(handoff);
    }
}

pub(super) fn open_received(
    state: &mut State,
    controller: &Controller,
    workspace: PathBuf,
    chat: chat_handoff::OpenChat,
    reply: Sender<Result<(), crate::engine::NativeSendError>>,
) {
    use crate::engine::NativeSendError;
    if state.waiting || state.incoming_takeover.is_some() || !state.connected || state.chats_file.is_none() {
        let _ = reply.send(Err(NativeSendError::Busy));
        return;
    }
    let key = (workspace.clone(), Some(chat.thread.clone()));
    if state.chat.key() == key {
        let thread = chat.thread.clone();
        let already_open = state.chat.takeover.as_deref() == Some(&chat.stage)
            && state.active_thread.as_deref() == Some(&thread)
            && state.history_origin.as_deref() == Some(&thread);
        if !already_open && !state.request(Action::Resume(thread.clone()), "Resuming the transferred chat…") {
            let _ = reply.send(Err(NativeSendError::Unavailable));
            return;
        }
        state.incoming_takeover = Some(Incoming { chat, reply });
        if already_open {
            finish_received(state, controller, Some(&thread));
        } else {
            state.history_origin = None;
            state.waiting = true;
        }
        return;
    }
    if workspace != state.projects.current()
        && !state.project_selection.contains_key(&workspace)
        && let Some(saved) = state
            .chats_file
            .as_ref()
            .and_then(|path| crate::tabs_store::load(path, &workspace))
        && let Some(previous) = state.read_saved_chats(&workspace, saved)
        && previous.worth_parking()
    {
        state.parked.entry(previous.key()).or_insert(previous);
    }
    if !state.open_key(key, || {
        let mut next = ChatState::blank(workspace);
        next.thread = Some(chat.thread.clone());
        next.title.clone_from(&chat.title);
        next
    }) {
        let _ = reply.send(Err(NativeSendError::Busy));
        return;
    }
    state.incoming_takeover = Some(Incoming { chat, reply });
}

fn save_received_draft(state: &mut State, chat: chat_handoff::OpenChat) -> Result<(), crate::engine::NativeSendError> {
    use crate::engine::NativeSendError;
    let mut draft = state.editor_prompt();
    if state.chat.takeover.as_deref() != Some(&chat.stage) {
        // A former owner can have a draft or attachments that stayed on this Mac.
        if draft.text.trim().is_empty() {
            draft.text = chat.text;
        } else if !chat.text.trim().is_empty() && draft.text != chat.text {
            draft.text.push_str("\n\n");
            draft.text.push_str(&chat.text);
        }
        for path in chat.attachments {
            if !draft.attachments.contains(&path) {
                draft.attachments.push(path);
            }
        }
        if draft.text.len() > INPUT_LIMIT || draft.attachments.len() > ATTACHMENT_LIMIT {
            state.notice("The two drafts exceed the composer limits. Shorten the draft on this Mac, then retry Take Over.");
            return Err(NativeSendError::InvalidInput);
        }
        state.views.input.setString(&NSString::from_str(&draft.text));
        state.attachments.clone_from(&draft.attachments);
        state.show_attachments();
        state.chat.takeover = Some(chat.stage);
    }
    if !state.save_chat_draft() {
        return Err(NativeSendError::InvalidInput);
    }
    state.write_workspace_selection().map_err(|_| NativeSendError::Unavailable)?;
    let workspace = state.chat.workspace.clone();
    set_catalog_handoff(state, &workspace, &chat.thread, kraken::engine::CodexCatalogHandoff::Local);
    state.show_chat_header();
    Ok(())
}

pub(super) fn finish_received(state: &mut State, controller: &Controller, thread: Option<&str>) {
    if let Some(incoming) = state
        .incoming_takeover
        .take_if(|incoming| thread.is_none_or(|id| incoming.chat.thread == id))
    {
        let result = thread.ok_or(crate::engine::NativeSendError::Unavailable)
            .and_then(|_| save_received_draft(state, incoming.chat));
        if result.is_ok() && state.embedded_chat.is_none() {
            NSApplication::sharedApplication(controller.mtm()).activate();
            state.views.window.makeKeyAndOrderFront(None);
        }
        #[cfg(debug_assertions)]
        if result.is_ok()
            && let Some(path) =
                std::env::var_os("KRAKEN_HANDOFF_FIXTURE_CAPTURE").map(PathBuf::from)
        {
            let window = MainThreadBound::new(state.views.window.clone(), controller.mtm());
            let send = std::env::var_os("KRAKEN_HANDOFF_FIXTURE_SEND").map(|path| {
                (
                    MainThreadBound::new(state.views.send.clone(), controller.mtm()),
                    PathBuf::from(path),
                )
            });
            DispatchQueue::main().exec_async(move || {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                assert!(capture(window.get(mtm), &path));
                if let Some((button, signal)) = send {
                    fixture_send(button, signal, Instant::now() + Duration::from_secs(20));
                }
            });
        }
        let _ = incoming.reply.send(result);
    }
}

#[cfg(debug_assertions)]
fn fixture_send(button: MainThreadBound<Retained<NSButton>>, signal: PathBuf, deadline: Instant) {
    if Instant::now() >= deadline {
        return;
    }
    let delay =
        dispatch2::DispatchTime::try_from(Duration::from_millis(120)).expect("fixture delay");
    DispatchQueue::main()
        .after(delay, move || {
            if signal.is_file() {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                assert!(button.get(mtm).isEnabled());
                // This is Kraken's Send control with its normal main-thread action.
                unsafe { button.get(mtm).performClick(None) };
            } else {
                fixture_send(button, signal, deadline);
            }
        })
        .expect("observe Send fixture signal");
}
