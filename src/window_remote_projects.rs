use super::*;
use crate::projects::RemoteProject;
use kraken::owner_link::PairingCode;
use objc2_foundation::{NSArray, NSBundle};

pub(super) fn choose(
    controller: &Controller,
    entries: &[RemoteProject],
    destination: bool,
    complete: impl FnOnce(&Controller, RemoteProject, bool) + Send + 'static,
) {
    let mtm = controller.mtm();
    if !entries.is_empty() {
        let (alert, picker) = saved_workspaces(mtm, entries);
        if destination {
            alert.setMessageText(&NSString::from_str("Choose a Destination Owner"));
            alert.setInformativeText(&NSString::from_str(
                "Choose the remote workspace that will contain the copy.",
            ));
            alert
                .buttons()
                .objectAtIndex(0)
                .setTitle(&NSString::from_str("Choose"));
        }
        let answer = alert.runModal();
        if answer == NSAlertFirstButtonReturn {
            if let Some(project) = entries.get(picker.indexOfSelectedItem() as usize) {
                complete(controller, project.clone(), false);
            }
            return;
        }
        if answer != NSAlertSecondButtonReturn {
            return;
        }
    }
    let Some(code) = enter_code(mtm) else { return };
    let Some(directory) = crate::local_projects_file().and_then(|file| Some(file.parent()?.join("paired-devices"))) else {
        controller.update(|state| state.status("Could not find Kraken’s settings folder."));
        return;
    };
    controller.update(|state| state.status("Checking the pairing code…"));
    let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(controller), mtm));
    std::thread::spawn(move || {
        let result = code.redeem(&directory);
        DispatchQueue::main().exec_async(move || {
            let Some(controller) = target.get(MainThreadMarker::new().unwrap()).load() else { return };
            match result {
                Ok(project) => complete(&controller, project, true),
                Err(error) => controller.update(|state| state.status(&format!("Could not link installation. {error}"))),
            }
        });
    });
}

fn saved_workspaces(
    mtm: MainThreadMarker,
    entries: &[RemoteProject],
) -> (Retained<NSAlert>, Retained<NSPopUpButton>) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Remote Workspaces"));
    alert.setInformativeText(&NSString::from_str(
        "Open a saved workspace in a separate window.",
    ));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(0., 0., 510., 32.),
        false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str("Saved remote workspace")));
    for entry in entries {
        let location = format!("{} · {}", entry.host, entry.workspace.display());
        let title = location.clone();
        picker.addItemWithTitle(&NSString::from_str(&title));
        if let Some(item) = picker.lastItem() {
            item.setToolTip(Some(&NSString::from_str(&location)));
        }
    }
    alert.setAccessoryView(Some(&picker));
    alert.addButtonWithTitle(&NSString::from_str("Open"));
    alert.addButtonWithTitle(&NSString::from_str("Pair with Code…"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    (alert, picker)
}

fn pairing_alert(mtm: MainThreadMarker) -> (Retained<NSAlert>, Retained<NSTextField>) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Link Installation"));
    alert.setInformativeText(&NSString::from_str("Paste the one-use code from the owner. It expires in 10 minutes. You’ll verify the owner’s certificate before connecting. Configuration sharing is separate."));
    let code: Retained<NSSecureTextField> = unsafe { msg_send![NSSecureTextField::alloc(mtm), initWithFrame: rect(0., 0., 410., 26.)] };
    code.setAccessibilityLabel(Some(&NSString::from_str("Pairing code")));
    code.setPlaceholderString(Some(&NSString::from_str("kraken1:…")));
    alert.setAccessoryView(Some(&code));
    alert.addButtonWithTitle(&NSString::from_str("Review"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.window().setInitialFirstResponder(Some(&code));
    (alert, code.into_super())
}

fn verify_owner(mtm: MainThreadMarker, pairing: &PairingCode) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Verify Installation"));
    let details = format!("{}\n\nCheck this destination. Enter the 64-character SHA-256 fingerprint shown on the trusted owner. This Mac will be able to read and control its chats.", pairing.destination());
    alert.setInformativeText(&NSString::from_str(&details));
    let pin = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(0., 0., 470., 26.));
    pin.setAccessibilityLabel(Some(&NSString::from_str("Owner certificate fingerprint")));
    pin.setPlaceholderString(Some(&NSString::from_str("SHA-256 fingerprint")));
    alert.setAccessoryView(Some(&pin));
    alert.addButtonWithTitle(&NSString::from_str("Link"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.window().setInitialFirstResponder(Some(&pin));
    while alert.runModal() == NSAlertFirstButtonReturn {
        if pairing.matches_pin(&pin.stringValue().to_string()) {
            return true;
        }
        alert.setMessageText(&NSString::from_str("Fingerprint does not match"));
    }
    false
}

fn enter_code(mtm: MainThreadMarker) -> Option<PairingCode> {
    let (alert, code) = pairing_alert(mtm);
    loop {
        if alert.runModal() != NSAlertFirstButtonReturn {
            return None;
        }
        match PairingCode::parse(&code.stringValue().to_string()) {
            Ok(pairing) => {
                code.setStringValue(&NSString::from_str(""));
                return verify_owner(mtm, &pairing).then_some(pairing);
            }
            Err(error) => {
                alert.setInformativeText(&NSString::from_str(&error.to_string()));
            }
        }
    }
}

pub(super) fn launch(controller: &Controller, project: &RemoteProject, snapshot: Option<&Path>) {
    let mut args = vec![
        NSString::from_str("--remote-window"),
        NSString::from_str("--remote-host"),
        NSString::from_str(&project.host),
        NSString::from_str("--workspace"),
        NSString::from_str(&project.workspace.to_string_lossy()),
        NSString::from_str("--owner-link"),
        NSString::from_str(&project.config.to_string_lossy()),
    ];
    if project.copied {
        args.push(NSString::from_str("--copied-workspace"));
    }
    let configuration = NSWorkspaceOpenConfiguration::configuration();
    configuration.setCreatesNewApplicationInstance(true);
    configuration.setAllowsRunningApplicationSubstitution(false);
    if let Some(snapshot) = snapshot {
        args.extend([
            NSString::from_str("--resume"),
            NSString::from_str("fixture-thread"),
            NSString::from_str("--snapshot"),
            NSString::from_str(&snapshot.to_string_lossy()),
        ]);
        let keys = [
            NSString::from_str("CODEX_CLIENT_VISUAL_FIXTURE"),
            NSString::from_str("CODEX_CLIENT_SNAPSHOT_VIEW"),
            NSString::from_str("CODEX_CLIENT_SNAPSHOT_APPEARANCE"),
        ];
        let values = [
            NSString::from_str("1"),
            NSString::from_str("chat"),
            NSString::from_str("dark"),
        ];
        configuration.setEnvironment(&NSDictionary::from_retained_objects(
            &keys.each_ref().map(|key| &**key),
            &values,
        ));
    }
    configuration.setArguments(&NSArray::from_retained_slice(&args));
    let target = Arc::new(MainThreadBound::new(
        objc2::rc::Weak::new(controller),
        controller.mtm(),
    ));
    let completion = block2::RcBlock::new(
        move |_: *mut NSRunningApplication, error: *mut objc2_foundation::NSError| {
            if !error.is_null() {
                let target = Arc::clone(&target);
                DispatchQueue::main().exec_async(move || {
                    let mtm = MainThreadMarker::new().expect("main dispatch queue");
                    if let Some(controller) = target.get(mtm).load() {
                        controller.update(|state| {
                            state.status("Could not open the remote workspace window.")
                        });
                    }
                });
            }
        },
    );
    NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
        &NSBundle::mainBundle().bundleURL(),
        &configuration,
        Some(&completion),
    );
}

#[cfg(debug_assertions)]
pub(super) fn capture_pairing_alert(controller: &Controller, snapshot: &Path) {
    let (alert, code) = pairing_alert(controller.mtm());
    code.setStringValue(&NSString::from_str("kraken1:preview"));
    alert.layout();
    let window = alert.window();
    window.makeKeyAndOrderFront(None);
    assert!(capture(&window, snapshot));
    window.orderOut(None);
    NSApplication::sharedApplication(controller.mtm()).terminate(None);
}

#[cfg(debug_assertions)]
pub(super) fn verify_picker(controller: &Controller, snapshot: &Path) {
    let data = std::fs::read(snapshot.with_extension("targets.json"))
        .expect("Remote workspace fixture inputs");
    let entries: Vec<RemoteProject> =
        serde_json::from_slice(&data).expect("Remote workspace fixture targets");
    assert_eq!(entries.len(), 2);
    controller.update(|state| {
        let local = state.projects.current().to_owned();
        for entry in &entries {
            state
                .projects
                .save_remote_project(entry.clone())
                .expect("save remote workspace");
        }
        assert_eq!(state.projects.remote_projects().unwrap(), entries);
        assert_eq!(state.projects.current(), local);
        assert!(state.views.projects.isEnabled());
    });
    let mtm = controller.mtm();
    let (alert, picker) = saved_workspaces(mtm, &entries);
    alert.layout();
    let window = alert.window();
    window.makeKeyAndOrderFront(None);
    for (index, project) in entries.iter().enumerate() {
        picker.selectItemAtIndex(index as isize);
        let location = picker.titleOfSelectedItem().unwrap().to_string();
        assert!(location.starts_with(&project.host));
        assert!(location.contains(project.workspace.to_str().unwrap()));
        assert!(capture(
            &window,
            &snapshot.with_extension(format!("{index}.png"))
        ));
        launch(
            controller,
            project,
            Some(&snapshot.with_extension(format!("{index}.workspace.png"))),
        );
    }
    window.orderOut(None);
    let delay = dispatch2::DispatchTime::try_from(std::time::Duration::from_secs(5)).unwrap();
    DispatchQueue::main()
        .after(delay, || {
            let mtm = MainThreadMarker::new().expect("main thread");
            NSApplication::sharedApplication(mtm).terminate(None);
        })
        .unwrap();
}
