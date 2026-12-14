//! Drives the native approval alert against the offline App Server fixture.

use super::*;
use block2::RcBlock;
use objc2_foundation::NSRunLoop;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Duration;

pub(super) fn capture_fixture(
    mtm: MainThreadMarker,
    engine: &Engine,
    workspace: &Path,
    kind: &str,
    path: &Path,
) -> bool {
    if !matches!(kind, "project-chat-approval" | "mcp-form" | "mcp-tool-approval" | "file-scope" | "connected-apps" | "skills-markdown" | "guard-manual-approval") {
        return false;
    }
    let event = || {
        engine
            .events
            .recv_timeout(Duration::from_secs(5))
            .expect("fixture event")
    };
    assert!(matches!(
        event(),
        Event::Account {
            mode: "ChatGPT",
            ..
        }
    ));
    if kind == "guard-manual-approval" {
        engine.send(Action::Safety { auto_approve: true, guard: true }).unwrap();
        engine.send(Action::Send {
            workspace: workspace.to_owned(),
            prompt: "Guard oversized output fixture".into(),
            options: TurnOptions::default(),
        }).unwrap();
        let mut warned = false;
        let (request, details, command, choices) = loop {
            match event() {
                Event::Delta { text, .. } if text.contains("couldn't check all tool output") => warned = true,
                Event::Approval { request, details, command, choices } => break (request, details, command, choices),
                Event::TurnFinished { status, .. } | Event::CodexDown(status) =>
                    panic!("expected manual approval before completion: {status}"),
                _ => {}
            }
        };
        assert!(warned);
        assert_eq!(command.as_deref(), Some("pwd"));
        let alert = approval_alert(mtm, &details, command.as_deref(), choices);
        let buttons = alert.buttons();
        assert_eq!(buttons.iter().map(|button| button.title().to_string()).collect::<Vec<_>>(),
            ["Deny", "Allow once"]);
        capture_fixture_alert(&alert, path);
        let click = RcBlock::new(move |_: NonNull<NSTimer>| {
            unsafe { buttons.objectAtIndex(0).performClick(None) };
        });
        let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(0.1, false, &click) };
        unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode) };
        assert_eq!(alert.runModal(), NSAlertFirstButtonReturn);
        timer.invalidate();
        engine.send(Action::Approval { request, accepted: false }).unwrap();
        loop {
            match event() {
                Event::TurnFinished { status, .. } if status == "Ready" => break,
                Event::CodexDown(status) => panic!("fixture did not receive the denial: {status}"),
                _ => {}
            }
        }
        println!("Verified manual AppKit approval after incomplete screening with auto-approval enabled");
        return true;
    }
    if kind == "connected-apps" {
        engine.send(Action::InspectInventory { workspace: workspace.to_owned(), kind: Inventory::Apps }).unwrap();
        let Event::ConnectedApps(apps) = event() else {
            panic!("expected connected apps from the provider");
        };
        let alert = connected_apps_alert(mtm, &apps);
        let description = window_copy_fixture::popup_preview(&alert);
        assert!(description.string().to_string().contains("Notes *fixture*"));
        window_copy_fixture::verify_description(&description, "Read", "project notes", "guide");
        capture_fixture_alert(&alert, path);
        verify_copy(&alert, "Notes *fixture*\nRead **project notes** using the [guide](https://example.invalid/notes).\n\nWorkspace tasks\nUse `today` to see open tasks.");
        alert.window().orderOut(None);
        println!("Verified Connected Apps Markdown and literal names");
        return true;
    }
    if kind == "skills-markdown" {
        engine.send(Action::ManageSkills(workspace.to_owned())).unwrap();
        let Event::ManagedSkills {
            result: Ok(crate::engine::ManagedSkillsUpdate::Catalog { skills, unreadable, overlaps_unreadable, .. }),
            ..
        } = event() else {
            panic!("expected the skill catalog from the provider");
        };
        window_skills::capture_catalog(mtm, workspace, skills, unreadable, overlaps_unreadable, path);
        println!("Verified skill Markdown and the enabled toggle");
        return true;
    }
    if kind == "mcp-form" {
        engine.send(Action::Send {
            workspace: workspace.to_owned(),
            prompt: "Collect the fixture MCP form.".into(),
            options: TurnOptions::default(),
        }).unwrap();
        let prompt = loop {
            if let Event::McpElicitation { prompt, .. } = event() {
                break prompt;
            }
        };
        let editor = window_mcp::Editor::new(mtm, prompt, None);
        let window_mcp::Surface::Alert(alert) = &editor.surface else { unreachable!() };
        capture_fixture_alert(alert, path);
        assert!(editor.response(NSAlertThirdButtonReturn).is_none());
        println!("Verified the AppKit MCP form and required-field validation");
        return true;
    }
    if kind == "mcp-tool-approval" {
        engine.send(Action::Send {
            workspace: workspace.to_owned(),
            prompt: "Request fixture MCP tool approval.".into(),
            options: TurnOptions::default(),
        }).unwrap();
        for session in [false, true] {
            let (request, prompt) = loop {
                if let Event::McpElicitation { request, prompt, .. } = event() {
                    break (request, prompt);
                }
            };
            let editor = window_mcp::Editor::new(mtm, prompt, None);
            let window = editor.surface.window();
            let body = window.contentView().expect("approval sheet content");
            let buttons: Vec<_> = body.subviews().iter().filter_map(|view| view.downcast::<NSButton>().ok()).collect();
            assert_eq!(buttons.len(), if session { 4 } else { 3 });
            assert!(buttons.windows(2).all(|pair| pair[0].frame().max().x <= pair[1].frame().min().x
                && pair[0].frame().origin.y == pair[1].frame().origin.y));
            let choice = if session { NSAlertThirdButtonReturn + 1 } else { NSAlertThirdButtonReturn };
            let button = buttons.iter().find(|button| button.tag() == choice).unwrap();
            assert_eq!(button.title().to_string(), if session { "Allow for this session" } else { "Allow once" });
            if session {
                window.setAppearance(NSApplication::sharedApplication(mtm).appearance().as_deref());
                window.orderBack(None);
                assert!(window_copy_fixture::capture_popup_fixture(&window, path));
                window.orderOut(None);
            }
            let parent = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm), rect(0., 0., 620., 360.), NSWindowStyleMask::Titled,
                    NSBackingStoreType::Buffered, false,
                )
            };
            unsafe { parent.setReleasedWhenClosed(false) };
            let selection = Rc::new(Cell::new(None));
            let result = selection.clone();
            let completion = RcBlock::new(move |response: NSModalResponse| result.set(Some(response)));
            editor.surface.begin(&parent, &completion);
            unsafe { button.performClick(None) };
            if selection.get().is_none() {
                NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.5));
            }
            assert_eq!(selection.get(), Some(choice));
            let response = editor.response(selection.get().unwrap()).expect("fixture decision");
            engine.send(Action::AnswerMcpElicitation { request, response }).unwrap();
        }
        loop {
            match event() {
                Event::TitleChanged { title, .. } if title == "Verified MCP tool decisions." => break,
                Event::CodexDown(status) => panic!("fixture did not receive both approvals: {status}"),
                _ => {}
            }
        }
        println!("Verified the Mac approval controls and both decisions at the fixture provider");
        return true;
    }
    if kind == "file-scope" {
        engine.send(Action::Send {
            workspace: workspace.to_owned(),
            prompt: "Review the fixture changes and permissions.".into(),
            options: TurnOptions::default(),
        }).unwrap();
        loop {
            if let Event::Approval { request, details, command, choices } = event() {
                assert!(choices.once && choices.session && details.contains("docs/plan.md"));
                let alert = approval_alert(mtm, &details, command.as_deref(), choices);
                capture_fixture_alert(&alert, &path.with_extension("file.png"));
                assert!(allow_for_session(choices, NSAlertThirdButtonReturn));
                engine.send(Action::ApprovalForSession { request }).unwrap();
                break;
            }
        }
        loop {
            if let Event::Permissions { request, details, filesystem, network, can_allow_for_session } = event() {
                let (alert, buttons, session) = permission_prompt(mtm, &details, filesystem, network, can_allow_for_session);
                let session = session.expect("session choice in the interactive permission prompt");
                assert_eq!(permission_choice(&buttons, Some(&session), NSAlertSecondButtonReturn), (true, false, None));
                session.setState(NSControlStateValueOn);
                capture_fixture_alert(&alert, path);
                let (filesystem, network, scope) = permission_choice(&buttons, Some(&session), NSAlertSecondButtonReturn);
                assert_eq!((filesystem, network, scope), (true, false, Some(PermissionScope::Session)));
                engine.send(Action::PermissionDecision { request, filesystem, network, scope }).unwrap();
                break;
            }
        }
        loop {
            match event() {
                Event::Permissions { request, .. } => {
                    engine.send(Action::PermissionDecision { request, filesystem: false, network: false, scope: None }).unwrap();
                }
                Event::TurnFinished { status, .. } => {
                    assert_eq!(status, "Ready");
                    break;
                }
                _ => {}
            }
        }
        println!("Verified AppKit file and permission approval scopes");
        return true;
    }
    engine
        .send(Action::Send {
            workspace: workspace.to_owned(),
            prompt: "Try project chat approval for this turn".into(),
            options: TurnOptions::default(),
        })
        .unwrap();
    assert!(matches!(event(), Event::Attached(_)));
    assert!(matches!(event(), Event::TurnAccepted { .. }));
    let Event::ProjectChatApproval {
        request,
        details,
        prompt_start,
        can_allow_for_turn,
    } = event()
    else {
        panic!("expected a native project chat proposal");
    };
    let (alert, _explanation) = project_chat_alert(
        mtm,
        &details,
        prompt_start,
        can_allow_for_turn,
        Some(engine.popup_explainer()),
    );
    let preview = window_copy_fixture::popup_preview(&alert);
    let displayed = preview.string().to_string();
    let (metadata, _) = details.split_at(prompt_start.expect("structured task prompt"));
    assert!(displayed.starts_with(metadata));
    window_copy_fixture::verify_description(&preview, "Work on the", "independent review", "handoff");
    let legacy = project_chat_approval_alert(mtm, &details, None, can_allow_for_turn);
    assert_eq!(window_copy_fixture::popup_preview(&legacy).string().to_string(), details);
    let buttons = alert.buttons();
    assert_eq!(
        buttons
            .iter()
            .map(|button| button.title().to_string())
            .collect::<Vec<_>>(),
        ["Deny", "Allow once", "Allow for this turn"],
    );
    let window = alert.window();
    window.setAppearance(NSApplication::sharedApplication(mtm).appearance().as_deref());
    let path = path.to_owned();
    let click = RcBlock::new(move |_: NonNull<NSTimer>| {
        assert!(window_copy_fixture::capture_popup_fixture(&window, &path));
        unsafe { buttons.objectAtIndex(2).performClick(None) };
    });
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(0.1, false, &click) };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode) };
    let response = alert.runModal();
    timer.invalidate();
    verify_copy(&alert, &details);
    engine
        .send(project_chat_approval_action(request, response))
        .unwrap();
    assert!(matches!(event(), Event::ProjectChatAutoApproval(true)));
    assert!(matches!(event(), Event::NativeInteractionResolved { request: resolved } if resolved == request));
    assert!(matches!(event(), Event::ChatStarted { id, model, .. }
        if id == "fixture-scoped-child-1" && model == "fixture-model"));
    assert!(
        matches!(event(), Event::TurnAccepted { thread } if thread == "fixture-scoped-child-1")
    );
    let Event::ProjectChatApproval { request, .. } = event() else {
        panic!("the child must ask before creating another chat");
    };
    engine
        .send(Action::ProjectChatApproval {
            request,
            decision: ProjectChatDecision::Deny,
        })
        .unwrap();
    assert!(matches!(event(), Event::NativeInteractionResolved { request: resolved } if resolved == request));
    let Event::Approval {
        request,
        command: Some(command),
        ..
    } = event()
    else {
        panic!("the child must ask before executing the command");
    };
    assert_eq!(command, "pwd");
    engine
        .send(Action::Approval {
            request,
            accepted: false,
        })
        .unwrap();
    assert!(matches!(event(), Event::NativeInteractionResolved { request: resolved } if resolved == request));
    assert!(
        matches!(event(), Event::TurnFinished { thread, .. } if thread == "fixture-scoped-child-1")
    );
    assert!(matches!(event(), Event::ChatStarted { id, model, .. }
        if id == "fixture-scoped-child-2" && model == "fixture-model"));
    eprintln!(
        "Native project chat fixture clicked Allow for this turn, saw separate child approvals, and launched a second child from the parent without prompting."
    );
    true
}

fn verify_copy(alert: &NSAlert, expected: &str) {
    let copy = alert.accessoryView().unwrap().subviews().iter()
        .find_map(|view| view.clone().downcast::<CopyButton>().ok()).unwrap();
    copy.verify_copy(&NSPasteboard::pasteboardWithUniqueName(), expected);
}

fn capture_fixture_alert(alert: &NSAlert, path: &Path) {
    let window = alert.window();
    window.setAppearance(NSApplication::sharedApplication(alert.mtm()).appearance().as_deref());
    alert.layout();
    window.orderBack(None);
    assert!(window_copy_fixture::capture_popup_fixture(&window, path));
}
