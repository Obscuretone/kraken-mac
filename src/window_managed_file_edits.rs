use super::window_managed_jobs::{Owner, run_operation};
use super::window_workspace_transfer::{Target, on_main};
use super::*;
use kraken::managed_file_edits::{Preview, Request, Response};
use std::io;

pub(super) fn open(controller: &Controller) {
    run_operation(
        controller,
        "Edit Workspace File",
        "Opening workspace editor…",
        edit,
    );
}

fn edit(target: &Target, owner: &Owner, key: String) -> io::Result<()> {
    let location = owner.location();
    let selection = location.clone();
    let Some(path) = on_main(target, move |controller| {
        choose_path(controller.mtm(), &selection)
    })?
    else {
        return Ok(());
    };
    let engine = owner.session()?;
    let (original, revision) = read(owner, &engine, &key, path.clone())?;
    let create = original.is_none();
    let mut text = original.unwrap_or_default();
    let cached = key.clone();
    on_main(target, move |controller| {
        controller.update(|state| state.managed_job_key = Some(cached))
    })?;
    loop {
        let name = path.clone();
        let label = location.clone();
        let Some(draft) = on_main(target, move |controller| {
            edit_text(controller.mtm(), &label, &name, create, &text)
        })?
        else {
            return Ok(());
        };
        let prepared = prepare(
            owner,
            &engine,
            &key,
            path.clone(),
            revision.clone(),
            draft.clone(),
        );
        let review = match prepared {
            Ok(review) => review,
            Err(error) => return show_draft(target, error, draft),
        };
        let id = review.id.clone();
        let label = location.clone();
        let decision = on_main(target, move |controller| {
            review_alert(controller.mtm(), &label, &review).runModal()
        })?;
        if decision == NSAlertFirstButtonReturn {
            text = draft;
            continue;
        }
        if decision != NSAlertSecondButtonReturn {
            return Ok(());
        }
        return match apply(owner, &engine, &key, id) {
            Ok(path) => on_main(target, move |controller| {
                controller.update(|state| state.status(&format!("Saved {path} on the remote owner.")))
            }),
            Err(error) => show_draft(target, error, draft),
        };
    }
}

fn read(
    owner: &Owner,
    engine: &str,
    key: &str,
    path: String,
) -> io::Result<(Option<String>, String)> {
    match owner.edit(engine, key, Request::Read { path })? {
        Response::File { text, revision } => Ok((text, revision)),
        _ => Err(unexpected()),
    }
}

fn prepare(
    owner: &Owner,
    engine: &str,
    key: &str,
    path: String,
    revision: String,
    text: String,
) -> io::Result<Preview> {
    match owner.edit(
        engine,
        key,
        Request::Prepare {
            path,
            revision,
            text,
        },
    )? {
        Response::Preview { edit } => Ok(edit),
        _ => Err(unexpected()),
    }
}

fn apply(owner: &Owner, engine: &str, key: &str, id: String) -> io::Result<String> {
    match owner.edit(engine, key, Request::Approve { id })? {
        Response::Applied { path } => Ok(path),
        _ => Err(unexpected()),
    }
}

fn unexpected() -> io::Error {
    io::Error::other("The paired workspace owner returned an unexpected edit response.")
}

fn choose_path(mtm: MainThreadMarker, location: &str) -> Option<String> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Edit Workspace File"));
    alert.setInformativeText(&NSString::from_str(location));
    let input = text_input(mtm, rect(0., 0., 540., 26.));
    input.setPlaceholderString(Some(&NSString::from_str("Relative file path")));
    input.setAccessibilityLabel(Some(&NSString::from_str("Relative file path")));
    alert.setAccessoryView(Some(&input));
    alert.window().setInitialFirstResponder(Some(&input));
    alert.addButtonWithTitle(&NSString::from_str("Open File"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if alert.runModal() != NSAlertFirstButtonReturn {
        return None;
    }
    let path = input.stringValue().to_string();
    (!path.is_empty()).then_some(path)
}

fn edit_text(
    mtm: MainThreadMarker,
    location: &str,
    path: &str,
    create: bool,
    text: &str,
) -> Option<String> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(if create {
        "Create Workspace File"
    } else {
        "Edit Workspace File"
    }));
    alert.setInformativeText(&NSString::from_str(&format!("{location}\n{path}")));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., 600., 330.));
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setHasVerticalScroller(true);
    let input = NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(0., 0., 580., 330.));
    input.setRichText(false);
    input.setVerticallyResizable(true);
    input.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(
        13.,
        unsafe { NSFontWeightRegular },
    )));
    input.setTextContainerInset(NSSize::new(10., 8.));
    input.setAutomaticQuoteSubstitutionEnabled(false);
    input.setAutomaticDashSubstitutionEnabled(false);
    input.setAutomaticTextReplacementEnabled(false);
    input.setAccessibilityLabel(Some(&NSString::from_str(
        "Proposed workspace file contents",
    )));
    input.setString(&NSString::from_str(text));
    if let Some(container) = unsafe { input.textContainer() } {
        container.setWidthTracksTextView(true);
    }
    scroll.setDocumentView(Some(&input));
    alert.setAccessoryView(Some(&scroll));
    alert.window().setInitialFirstResponder(Some(&input));
    alert.addButtonWithTitle(&NSString::from_str("Review Diff…"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    (alert.runModal() == NSAlertFirstButtonReturn).then(|| input.string().to_string())
}

fn review_alert(mtm: MainThreadMarker, location: &str, edit: &Preview) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(if edit.create {
        "Review New Workspace File"
    } else {
        "Review Workspace File Edit"
    }));
    alert.setInformativeText(&NSString::from_str(&format!("{location}\n{}", edit.path)));
    alert.setAccessoryView(Some(&terminal_preview(mtm, &edit.diff, None, 620., 270.)));
    alert.addButtonWithTitle(&NSString::from_str("Back to Editor"));
    alert.addButtonWithTitle(&NSString::from_str("Apply Reviewed Edit"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert
}

fn show_draft(target: &Target, error: io::Error, draft: String) -> io::Result<()> {
    on_main(target, move |controller| {
        let mtm = controller.mtm();
        let scroll = terminal_preview(mtm, &draft, None, 620., 235.);
        let alert = preview_alert(
            mtm,
            "Workspace File Edit Pending",
            &draft,
            &scroll,
            "Copy Draft",
        );
        alert.setInformativeText(&NSString::from_str(&error.to_string()));
        alert.runModal();
    })
}

#[cfg(debug_assertions)]
pub(super) fn verify(controller: &Controller, screenshot: &Path) {
    #[derive(serde::Deserialize)]
    struct Proof {
        key: PathBuf,
        path: String,
        replacement: String,
        approve: bool,
    }
    let proof: Proof = serde_json::from_slice(
        &std::fs::read(screenshot.with_extension("edit.json"))
            .expect("managed edit fixture inputs"),
    )
    .expect("decode managed edit fixture inputs");
    let owner = Owner::from_state(
        controller
            .ivars()
            .0
            .borrow()
            .as_ref()
            .expect("Kraken state"),
    )
    .expect("connected managed remote owner");
    let key = kraken::managed_jobs::read_key(&proof.key).expect("fixture workspace key");
    let epoch = owner.session().expect("fixture edit epoch");
    let (_, revision) =
        read(&owner, &epoch, &key, proof.path.clone()).expect("fixture original file");
    let preview = prepare(
        &owner,
        &epoch,
        &key,
        proof.path.clone(),
        revision,
        proof.replacement,
    )
    .expect("fixture edit diff");
    let alert = review_alert(controller.mtm(), &owner.location(), &preview);
    window_managed_jobs::capture_alert(&alert, screenshot);
    if proof.approve {
        let path = apply(&owner, &epoch, &key, preview.id).expect("approve fixture edit");
        assert_eq!(path, proof.path);
    }
    NSApplication::sharedApplication(controller.mtm()).terminate(None);
}
