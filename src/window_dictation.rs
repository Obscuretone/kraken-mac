use super::*;

pub(super) fn with_command(
    window: &NSWindow,
    input: &NSTextView,
    invoke: impl FnOnce(&NSMenu, isize),
) -> bool {
    let mtm = window.mtm();
    let app = NSApplication::sharedApplication(mtm);
    if app.modalWindow().is_some() || window.attachedSheet().is_some() {
        return false;
    }
    window.makeKeyAndOrderFront(None);
    if !window.makeFirstResponder(Some(input)) {
        return false;
    }
    let Some(menu) = app.mainMenu().and_then(|main| {
        main.itemArray()
            .iter()
            .filter_map(|item| item.submenu())
            .find(|menu| menu.title().to_string() == "Edit")
    }) else {
        return false;
    };
    menu.update();
    // AppKit supplies this item, including its target and availability.
    let Some(index) = menu.itemArray().iter().position(|item| {
        !item.isHidden()
            && item.isEnabled()
            && item
                .action()
                .is_some_and(|action| action.name() == c"startDictation:")
    }) else {
        return false;
    };
    invoke(&menu, index as isize);
    true
}

#[cfg(debug_assertions)]
pub(super) fn verify(controller: &Controller, window: &NSWindow, snapshot: &Path) {
    let (input, search, connected) = {
        let state = controller.ivars().0.borrow();
        let state = state.as_ref().expect("dictation fixture state");
        assert!(state.can_dictate() && state.can_send());
        (
            state.views.input.clone(),
            state.views.search.clone(),
            state.connected,
        )
    };
    let original = NSString::from_str("Please review the patch.");
    input.setString(&original);
    input.setSelectedRange(NSRange::new(original.length(), 0));
    assert!(window.makeFirstResponder(Some(&search)));
    assert!(with_command(window, &input, |menu, index| {
        let item = menu.itemAtIndex(index).expect("AppKit dictation menu item");
        assert_eq!(item.action().unwrap().name(), c"startDictation:");
        assert!(item.isEnabled() && !item.isHidden());
        let responder = window
            .firstResponder()
            .expect("composer focused for Dictation");
        let editor: &NSResponder = &input;
        assert!(std::ptr::eq(&*responder, editor));
        insert_text(&input, " Check the retry handling.");
        // Dictation can issue text editing commands through AppKit outside keyboard handling.
        unsafe {
            let (): () = msg_send![&*input, doCommandBySelector: sel!(insertNewline:)];
        }
    }));
    let online_draft = "Please review the patch. Check the retry handling.\n";
    assert_eq!(input.string().to_string(), online_draft);
    input.scrollRangeToVisible(NSRange::new(0, 0));
    assert!(capture(window, snapshot));

    controller.update(|state| {
        state.connected = false;
        assert!(state.can_dictate() && !state.can_send());
    });
    assert!(with_command(window, &input, |_, _| {
        insert_text(&input, "Finish this when the owner reconnects.");
    }));
    controller.update(|state| {
        assert!(!state.views.send.isEnabled());
        assert_eq!(
            state.editor_prompt().text,
            format!("{online_draft}Finish this when the owner reconnects.")
        );
    });
    input.scrollRangeToVisible(NSRange::new(0, 0));
    assert!(capture(window, &snapshot.with_extension("offline.png")));

    // An actual AppKit KeyDown still sends the connected draft after review.
    controller.update(|state| {
        state.connected = connected;
        state.snapshot = None;
        assert!(state.can_send());
    });
    let mtm = controller.mtm();
    let enter = NSString::from_str("\r");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::new(0., 0.), NSEventModifierFlags::empty(), 0.,
        window.windowNumber(), None, &enter, &enter, false, 36,
    ).expect("Return key fixture");
    NSApplication::sharedApplication(mtm).postEvent_atStart(&event, true);
    let target = MainThreadBound::new(objc2::rc::Weak::new(controller), mtm);
    DispatchQueue::main()
        .after(
            dispatch2::DispatchTime::try_from(std::time::Duration::from_secs(1)).unwrap(),
            move || {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                let controller = target
                    .get(mtm)
                    .load()
                    .expect("dictation fixture controller");
                controller.update(|state| {
                    assert!(
                        state.views.input.string().is_empty(),
                        "physical Return sends the reviewed draft"
                    );
                });
                NSApplication::sharedApplication(mtm).terminate(None);
            },
        )
        .unwrap();
}

#[cfg(debug_assertions)]
fn insert_text(view: &NSTextView, text: &str) {
    unsafe {
        NSTextInputClient::insertText_replacementRange(
            view,
            &NSString::from_str(text),
            NSTextInputClient::selectedRange(view),
        );
    }
}
