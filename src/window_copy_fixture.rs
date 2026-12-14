use super::*;
use objc2_foundation::{NSDefaultRunLoopMode, NSRunLoop};

const APPROVAL_COMMAND: &str = concat!(
    "printf --format=\"result=%s\\n\" \"$FIXTURE_NAME\" | ",
    "sed -n '1,4p' >> /synthetic/workspace/fixture-output.txt\n",
    "cat -- /synthetic/workspace/very-long-",
    "unbroken-synthetic-filename-to-test-wrapping-in-the-approval-dialog.txt",
);
const OUTPUT: &str = "Fixture results\n  checked  3\n  passed   3\n  failed   0\nOutput written to /synthetic/workspace/fixture-output.txt\nLiteral marker: **fixture**";
const PLAN: &str = "## Verify the release branch\n\n\
    Check the **staged changes** against the [handoff checklist](https://example.invalid/checklist).\n\n\
    Done · Review the [release notes](release.md)\n\n\
    In progress · Run `cargo test --locked`\n\n\
    Pending · Review the test results";

const GOAL_OBJECTIVE: &str = "## Verify the release branch\n\n\
    Check the **staged changes** against the [handoff checklist](https://example.invalid/checklist).\n\n\
    - [x] Review the [release notes](release.md)\n\
    - [ ] Run `cargo test --locked`\n\n\
    ![Example report](report.png)\n\n\
    ```sh\n  git status --short";

fn fixture_goal() -> Goal {
    Goal {
        objective: GOAL_OBJECTIVE.into(),
        status: "active".into(),
        tokens: 88,
        budget: Some(20_000),
    }
}

pub(super) fn capture_fixture(mtm: MainThreadMarker, kind: &str, path: &Path) -> bool {
    let (view, appearance) = kind.rsplit_once('-').unwrap_or((kind, "light"));
    let appearance = NSAppearance::appearanceNamed(unsafe {
        if appearance == "dark" {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    })
    .expect("fixture appearance");
    let board = NSPasteboard::pasteboardWithUniqueName();
    match view {
        "approval" | "output" | "plan" | "goal" => {
            let goal_source = format!("{GOAL_OBJECTIVE}\n\nactive\n88 of 20000 tokens used");
            let (alert, expected) = match view {
                "approval" => (
                    approval_alert(
                        mtm,
                        "Allow network access?\nFolder: /synthetic/workspace\nNetwork destination: artifacts.example.invalid (HTTPS)",
                        Some(APPROVAL_COMMAND),
                        CommandApprovalChoices { once: true, session: true },
                    ),
                    APPROVAL_COMMAND,
                ),
                "plan" => (plan_alert(mtm, PLAN), PLAN),
                "goal" => (goal_alert(mtm, Some(&fixture_goal())), goal_source.as_str()),
                _ => (read_alert(mtm, "Tool Output", OUTPUT, true), OUTPUT),
            };
            let window = alert.window();
            window.setAppearance(Some(&appearance));
            alert.layout();
            window.orderBack(None);
            if matches!(view, "plan" | "goal") {
                verify_release_markdown(&alert);
            }
            if view == "output" {
                assert_eq!(popup_preview(&alert).string().to_string(), OUTPUT);
            }
            if view == "goal" {
                let body = popup_preview(&alert).string().to_string();
                assert!(body.contains("☑ Review the release notes") && body.contains("Example report"));
                assert!(body.contains("  git status --short") && !body.contains("tokens used"));
                assert_eq!(alert.informativeText().to_string(), "active\n88 of 20000 tokens used");
                assert_eq!(popup_preview(&goal_alert(mtm, None)).string().to_string(), "This chat has no goal.");
                let mut goal = fixture_goal();
                goal.budget = None;
                assert_eq!(goal_alert(mtm, Some(&goal)).informativeText().to_string(), "active\n88 tokens used");
            }
            let copy = alert
                .accessoryView()
                .and_then(|panel| {
                    panel
                        .subviews()
                        .iter()
                        .find_map(|view| view.clone().downcast::<CopyButton>().ok())
                })
                .expect("popup copy button");
            assert!(capture_popup_fixture(&window, path), "Unable to capture popup fixture");
            copy.verify_copy(&board, expected);
            verify_confirmation_resets(&copy, unsafe { NSModalPanelRunLoopMode });
            window.orderOut(None);
        }
        "transcript" | "working" => capture_transcript(mtm, &appearance, &board, path, view == "working"),
        "goal-banner" => {
            capture_goal_banner(mtm, &appearance, path);
            eprintln!("Verified the rendered Goal banner, tooltip and pause/resume controls");
            return true;
        }
        _ => return false,
    }
    eprintln!(
        "Verified {view}: exact plain-text pasteboard payloads and temporary Copy confirmation"
    );
    true
}

pub(super) fn capture_popup_fixture(window: &NSWindow, path: &Path) -> bool {
    let content = window.contentView().unwrap();
    content.setWantsLayer(true);
    let layer = content.layer().unwrap();
    let captured = Cell::new(false);
    let draw = block2::RcBlock::new(|| {
        // The app-owned capture has no desktop under the alert material.
        let background = NSColor::windowBackgroundColor().CGColor();
        unsafe { let _: () = msg_send![&*layer, setBackgroundColor: &*background]; }
        captured.set(capture(window, path));
    });
    window.effectiveAppearance().performAsCurrentDrawingAppearance(&draw);
    captured.get()
}

pub(super) fn popup_preview(alert: &NSAlert) -> Retained<NSTextView> {
    let scroll = alert.accessoryView().unwrap().subviews().iter()
        .find_map(|view| view.clone().downcast::<NSScrollView>().ok()).unwrap();
    scroll.documentView().unwrap().downcast::<NSTextView>().unwrap()
}

pub(super) fn verify_description(view: &NSTextView, plain: &str, strong: &str, link: &str) {
    let text = view.string();
    let storage = unsafe { view.textStorage() }.unwrap();
    let attribute = |label: &str, key: &NSString| {
        let range = text.rangeOfString(&NSString::from_str(label));
        assert!(range.length > 0, "missing {label}");
        unsafe { storage.attribute_atIndex_effectiveRange(key, range.location, std::ptr::null_mut()) }
    };
    let font = |label| attribute(label, unsafe { NSFontAttributeName })
        .unwrap().downcast::<NSFont>().unwrap().fontName().to_string();
    assert_ne!(font(plain), font(strong));
    assert!(attribute(link, unsafe { NSLinkAttributeName }).is_none());
}

fn verify_release_markdown(alert: &NSAlert) {
    let view = popup_preview(alert);
    let text = view.string();
    let shown = text.to_string();
    assert!(shown.contains("Verify the release branch") && shown.contains("cargo test --locked"));
    assert!(!shown.contains("##") && !shown.contains("**") && !shown.contains('`'));
    let storage = unsafe { view.textStorage() }.unwrap();
    let attribute = |label: &str, name: &NSString| {
        let range = text.rangeOfString(&NSString::from_str(label));
        assert!(range.length > 0);
        unsafe { storage.attribute_atIndex_effectiveRange(name, range.location, std::ptr::null_mut()) }
    };
    let web = attribute("handoff checklist", unsafe { NSLinkAttributeName }).unwrap()
        .downcast::<NSURL>().unwrap();
    assert_eq!(web.absoluteString().unwrap().to_string(), "https://example.invalid/checklist");
    assert!(attribute("release notes", unsafe { NSLinkAttributeName }).is_none());
    let font = |label| {
        attribute(label, unsafe { NSFontAttributeName }).unwrap()
            .downcast::<NSFont>().unwrap().fontName().to_string()
    };
    assert_ne!(font("Check the"), font("cargo test --locked"));
    assert_ne!(font("Check the"), font("staged changes"));
}

fn capture_goal_banner(mtm: MainThreadMarker, appearance: &NSAppearance, path: &Path) {
    let frame = rect(0., 0., 780., 78.);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setAppearance(Some(appearance));
    let controller: Retained<Controller> = unsafe {
        msg_send![super(Controller::alloc(mtm).set_ivars(Ivars(RefCell::new(None)))), init]
    };
    let content = window.contentView().unwrap();
    let banner = GoalBanner::new(mtm, &controller, &content);
    banner.view.setFrameOrigin(NSPoint::new(12., 12.));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., 780., 200.));
    let mut goal = fixture_goal();
    banner.update(&scroll, Some(&goal), true);
    assert_eq!(banner.objective.stringValue().to_string(), "Verify the release branch");
    let tooltip = banner.objective.toolTip().unwrap().to_string();
    assert!(tooltip.contains("staged changes") && !tooltip.contains("**"));
    assert_eq!(banner.progress.stringValue().to_string(), "Goal · Active · 88 / 20000 tokens");
    assert_eq!(banner.toggle.title().to_string(), "Pause Goal");
    assert!(banner.toggle.isEnabled());
    assert!(capture_popup_fixture(&window, path), "Unable to capture the Goal banner fixture");
    goal.status = "paused".into();
    goal.objective = "Use **the alternate goal**.".into();
    banner.update(&scroll, Some(&goal), true);
    assert_eq!(banner.objective.stringValue().to_string(), "Use the alternate goal.");
    assert_eq!(banner.toggle.title().to_string(), "Resume Goal");
}

fn capture_transcript(
    mtm: MainThreadMarker,
    appearance: &NSAppearance,
    board: &NSPasteboard,
    path: &Path,
    working: bool,
) {
    let frame = rect(0., 0., 730., 560.);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setAppearance(Some(appearance));
    window.setTitle(&NSString::from_str("Synthetic Kraken Transcript"));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
    scroll.setBackgroundColor(&chat_background_color());
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    let view = TranscriptView::new(mtm, frame);
    scroll.setDocumentView(Some(&view));
    window.setContentView(Some(&scroll));
    window.orderBack(None);

    let mut page = Transcript::default();
    let command = "printf '%s\\n' \"$NAME\" |\n  sed -n '1p'";
    let stdout = "  fixture 🦀\n  second line\n";
    let tool_call = "wiki · read_page · completed\n\n{\n  \"id\": \"fixture-page\"\n}";
    let code = "{\"service\":\"indexer\",\"checks\":[\"syntax\",\"schema\"],\"ready\":true}\n";
    let result = r#"{"status":"passed","checked":2}"#;
    let pretty = "{\n  \"service\": \"indexer\",\n  \"checks\": [\n    \"syntax\",\n    \"schema\"\n  ],\n  \"ready\": true\n}";
    let reply = format!("The configuration passed both checks.\n\n```json\n{code}```");
    for (role, text) in [
        (TranscriptRole::User, "Can you validate this configuration?"),
        (TranscriptRole::Assistant, &reply),
        (TranscriptRole::Detail("Command"), command),
        (TranscriptRole::Detail("Result"), stdout),
        (TranscriptRole::Detail("Tool"), tool_call),
        (TranscriptRole::Detail("Result"), result),
    ] {
        page.push(role, text.to_owned());
    }
    show_transcript(&view, &scroll, Path::new("."), None, (&page, 0), None, TranscriptPosition::Start, false);
    let collapsed = view.string().to_string();
    assert!(collapsed.contains("▸ Command · printf"));
    assert!(collapsed.contains("▸ wiki · read_page"));
    assert!(!collapsed.contains("completed") && !collapsed.contains("fixture-page"));
    assert!(!collapsed.contains("fixture 🦀") && !collapsed.contains("checked\":2"));
    assert!(capture(&window, &path.with_extension("collapsed.png")));
    page.toggle_tool_group(2).expect("fixture tool group");
    show_transcript(&view, &scroll, Path::new("."), None, (&page, 0), None, TranscriptPosition::Start, false);
    let expanded_command = view.string().to_string();
    assert!(expanded_command.contains("fixture 🦀"));
    assert!(expanded_command.contains("▸ wiki · read_page"));
    assert!(!expanded_command.contains("\"status\": \"passed\""));
    assert!(capture(&window, &path.with_extension("single-expanded.png")));
    page.toggle_tool_group(4).expect("second fixture tool group");
    show_transcript(&view, &scroll, Path::new("."), None, (&page, 0), None, TranscriptPosition::Start, false);
    let finished_text = view.string();
    if working {
        show_transcript(&view, &scroll, Path::new("."), None, (&page, 0), None, TranscriptPosition::Start, true);
    }
    view.layoutSubtreeIfNeeded();
    let shown = view.string().to_string();
    assert!(shown.contains(pretty));
    assert!(shown.contains("▾ wiki · read_page · completed\n{\n  \"id\": \"fixture-page\"\n}"));
    assert_eq!(shown.matches("read_page").count(), 1);
    assert!(shown.contains("{\n  \"status\": \"passed\",\n  \"checked\": 2\n}"));
    let buttons = view.copy_buttons();
    let rendered_reply = format!("The configuration passed both checks.\n\n{pretty}");
    if working {
        let spinner = view.working_spinner().expect("working spinner");
        let last = buttons.last().expect("result copy button");
        assert!(view.string().to_string().ends_with("\nWorking…"));
        assert!(spinner.frame().origin.y > last.frame().origin.y, "spinner sits below the last row");
    } else {
        assert!(view.working_spinner().is_none());
    }
    let expected = [
        "Can you validate this configuration?",
        &rendered_reply,
        code,
        command,
        stdout,
        tool_call,
        result,
    ];
    assert_eq!(buttons.len(), expected.len());
    assert!(
        buttons
            .windows(2)
            .all(|pair| pair[0].frame().origin.y < pair[1].frame().origin.y)
    );
    for (button, expected) in buttons.iter().zip(expected) {
        button.verify_copy(board, expected);
    }
    let mode = unsafe { NSDefaultRunLoopMode };
    for button in &buttons {
        verify_confirmation_resets(button, mode);
        NSView::setNeedsDisplay(button, true);
    }
    window.makeKeyWindow();
    assert!(window.makeFirstResponder(Some(&view)));
    let move_to = |point| {
        let point = view.convertPoint_toView(point, None);
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::MouseMoved, point, NSEventModifierFlags::empty(), 0.,
            window.windowNumber(), None, 0, 0, 0.,
        ).expect("mouse motion event");
        view.mouseMoved(&event);
    };
    let outside = NSPoint::new(-10., -10.);
    let code_button = &buttons[2];
    let center = code_button.frame().mid();
    move_to(outside);
    assert!(buttons.iter().all(|button| button.isTransparent()));

    assert!(window.makeFirstResponder(Some(code_button)));
    assert!(!code_button.isTransparent());
    assert!(window.makeFirstResponder(Some(&view)));
    assert!(code_button.isTransparent());

    let stem = path.file_stem().expect("screenshot filename").to_string_lossy();
    let idle = path.with_file_name(format!("{stem}-idle.png"));
    assert!(capture(&window, &idle), "Unable to capture idle transcript");

    move_to(NSPoint::new(140., center.y + COPY_HEIGHT));
    assert!(!code_button.isTransparent());
    assert_eq!(buttons.iter().filter(|button| !button.isTransparent()).count(), 1);
    NSCursor::arrowCursor().set();
    move_to(center);
    assert!(NSCursor::currentCursor().isEqual(Some(&NSCursor::pointingHandCursor())));
    assert!(capture(&window, path), "Unable to capture hovered transcript");

    code_button.verify_copy(board, code);
    move_to(outside);
    assert!(!code_button.isTransparent());
    verify_confirmation_resets(code_button, mode);
    assert!(code_button.isTransparent());
    if working {
    show_transcript(&view, &scroll, Path::new("."), None, (&page, 0), None, TranscriptPosition::Start, false);
        assert_eq!(view.string(), finished_text);
        assert!(view.working_spinner().is_none());
        assert!(capture(&window, &path.with_extension("finished.png")));
    }
    eprintln!("Verified transcript copy hover, focus, pointing-hand cursor, and confirmation");
    window.orderOut(None);
}

fn verify_confirmation_resets(button: &CopyButton, mode: &NSString) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let run_loop = NSRunLoop::currentRunLoop();
    while button.status() != "Copy" && std::time::Instant::now() < deadline {
        run_loop.runMode_beforeDate(mode, &NSDate::dateWithTimeIntervalSinceNow(0.1));
    }
    assert_eq!(button.status(), "Copy");
}
