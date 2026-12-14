//! Opt-in snapshot driver for the actual AppKit modal loop and a fake CLI.

use super::*;
use std::time::{Duration, Instant};

struct Fixture {
    alert: Retained<NSAlert>,
    control: ExplanationControl,
    focus: Option<Retained<NSTextField>>,
    path: PathBuf,
    expected: &'static str,
    markdown: bool,
    choice: usize,
    started: Cell<bool>,
    deadline: Instant,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Fixture]
    struct FixtureDriver;

    impl FixtureDriver {
        #[unsafe(method(krakenAdvanceExplanationFixture:))]
        fn advance(&self, timer: &NSTimer) {
            let fixture = self.ivars();
            let help = &fixture.control.0;
            if !fixture.started.replace(true) {
                assert_eq!(help.title().to_string(), "What is this?");
                unsafe { help.performClick(None) };
                if let Some(field) = &fixture.focus {
                    assert!(fixture.alert.window().makeFirstResponder(Some(&**field)));
                    field.currentEditor().expect("editing question")
                        .setString(&NSString::from_str("unsent **fixture** draft"));
                }
                return;
            }
            let buttons = fixture.alert.buttons();
            assert!(buttons.iter().all(|button| button.isEnabled()));
            let response = help.ivars().response.documentView().unwrap()
                .downcast::<NSTextView>().unwrap();
            let shown = response.string().to_string();
            if !shown.contains(fixture.expected) {
                assert!(Instant::now() < fixture.deadline, "Popup showed {shown:?}");
                return;
            }
            if let Some(field) = &fixture.focus {
                assert_eq!(
                    field.currentEditor().expect("question editor stayed active").string().to_string(),
                    "unsent **fixture** draft",
                );
            }
            if fixture.markdown {
                assert!(!shown.contains("**") && !shown.contains('`'));
                assert!(shown.contains("fixture-markdown.sh.\n\nThe request omits"));
                let storage = unsafe { response.textStorage() }.unwrap();
                let range = response.string().rangeOfString(&NSString::from_str("script contents"));
                assert!(range.length > 0);
                assert!(unsafe {
                    storage.attribute_atIndex_effectiveRange(
                        NSLinkAttributeName, range.location, std::ptr::null_mut(),
                    )
                }.is_none());
            }
            let window = fixture.alert.window();
            if let Some(field) = &fixture.focus {
                assert!(window.makeFirstResponder(Some(&*buttons.objectAtIndex(fixture.choice))));
                assert_eq!(field.stringValue().to_string(), "unsent **fixture** draft");
            }
            assert!(window_copy_fixture::capture_popup_fixture(&window, &fixture.path));
            timer.invalidate();
            unsafe { buttons.objectAtIndex(fixture.choice).performClick(None) };
        }
    }
);

pub(in crate::window) fn capture_fixture(
    mtm: MainThreadMarker,
    engine: &Engine,
    kind: &str,
    path: &Path,
) -> bool {
    let (alert, context, focus, expected, choice) = match kind {
        "explanation-loading" | "explanation-approval" => {
            let details = "Approve command?\nFolder: /synthetic/workspace";
            let command = Some("chmod u+x ./fixture-check.sh");
            let (expected, choice) = if kind == "explanation-loading" {
                ("Asking Claude Haiku…", 0)
            } else {
                ("make the fixture script executable", 1)
            };
            (
                approval_alert(mtm, details, command, Default::default()),
                PopupContext::approval(details, command),
                None,
                expected,
                choice,
            )
        }
        "explanation-question" => {
            let question = Question {
                id: "format".into(),
                title: "Report format".into(),
                text: "Which format should Kraken use for the **fixture report**?\n\n\
                    Use `JSON` for automation or read the [format guide](https://example.invalid/formats).".into(),
                options: vec![
                    ("JSON".into(), "Structured output for **another tool**".into()),
                    ("Text".into(), "A readable summary".into()),
                ],
                other: true,
                secret: false,
            };
            let (alert, field, menu) = question_alert(mtm, &question);
            let panel = alert.accessoryView().unwrap();
            let preview = panel.subviews().iter()
                .find_map(|view| view.clone().downcast::<NSScrollView>().ok()).unwrap();
            let body = preview.documentView().unwrap().downcast::<NSTextView>().unwrap();
            let text = body.string();
            assert_eq!(
                text.to_string().trim_end(),
                "Which format should Kraken use for the fixture report?\n\nUse JSON for automation or read the format guide.",
            );
            assert!(!body.isEditable());
            let storage = unsafe { body.textStorage() }.unwrap();
            let attribute = |label: &str, key: &NSString| {
                let range = text.rangeOfString(&NSString::from_str(label));
                assert!(range.length > 0);
                unsafe { storage.attribute_atIndex_effectiveRange(key, range.location, std::ptr::null_mut()) }
            };
            let font = |label| attribute(label, unsafe { NSFontAttributeName })
                .unwrap().downcast::<NSFont>().unwrap().fontName().to_string();
            assert_ne!(font("Which format"), font("fixture report"));
            assert_ne!(font("Which format"), font("JSON"));
            assert!(attribute("format guide", unsafe { NSLinkAttributeName }).is_none());
            let options = menu.unwrap();
            let json = options.itemAtIndex(1).unwrap();
            assert_eq!(json.title().to_string(), "1 · JSON");
            assert_eq!(json.toolTip().unwrap().to_string(), "Structured output for another tool");
            (
                alert,
                PopupContext::question(&question),
                field,
                "JSON is easier",
                0, // Answer after the explanation arrives.
            )
        }
        "explanation-markdown" => {
            let details = "Approve command?\nFolder: /synthetic/workspace";
            let command = Some("chmod u+x ./fixture-markdown.sh");
            (
                approval_alert(mtm, details, command, Default::default()),
                PopupContext::approval(details, command),
                None,
                "The request omits the script contents.",
                0,
            )
        }
        "explanation-failed" => {
            let details = "Access a fixture endpoint\n\nNetwork access applies to this turn.";
            (
                permission_alert(mtm, details, ["Deny", "Allow Network"]),
                PopupContext::approval(details, None),
                None,
                "Explanation unavailable. Try again.",
                1, // Allow Network after the explanation fails.
            )
        }
        _ => return false,
    };
    alert
        .window()
        .setAppearance(NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua }).as_deref());
    let control = ExplanationControl::attach(&alert, Some(engine.popup_explainer()), context);
    let driver: Retained<FixtureDriver> = unsafe {
        msg_send![
            super(FixtureDriver::alloc(mtm).set_ivars(Fixture {
                alert: alert.clone(),
                control,
                focus,
                path: path.to_owned(),
                expected,
                markdown: kind == "explanation-markdown",
                choice,
                started: Cell::new(false),
                deadline: Instant::now() + Duration::from_secs(15),
            })),
            init
        ]
    };
    let timer = unsafe {
        NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            0.1,
            &driver,
            sel!(krakenAdvanceExplanationFixture:),
            None,
            true,
        )
    };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode) };
    let result = alert.runModal();
    timer.invalidate();
    assert_eq!(result, NSAlertFirstButtonReturn + choice as isize);
    eprintln!("Verified {kind}: {expected}; decision button returned {result}");
    true
}
