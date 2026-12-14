use super::*;
use objc2::{ClassType, Message};
use objc2_foundation::{NSDefaultRunLoopMode, NSRunLoop};
use std::sync::Arc;

pub(super) const COPY_WIDTH: f64 = 22.;
pub(super) const COPY_HEIGHT: f64 = 20.;

#[derive(Default)]
pub(super) struct CopyState {
    text: RefCell<Arc<String>>,
    label: RefCell<String>,
    status: Cell<&'static str>,
    reveal_on_hover: Cell<bool>,
    hovered: Cell<bool>,
    focused: Cell<bool>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    fixture_pasteboard: RefCell<Option<Retained<NSPasteboard>>>,
}

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CopyState]
    pub(super) struct CopyButton;

    impl CopyButton {
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let _: () = unsafe { msg_send![super(self), resetCursorRects] };
            if !self.isTransparent() {
                self.addCursorRect_cursor(self.visibleRect(), &NSCursor::pointingHandCursor());
            }
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let focused: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if focused {
                self.ivars().focused.set(true);
                self.update_visibility();
            }
            focused
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            let resigned: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if resigned {
                self.ivars().focused.set(false);
                self.update_visibility();
            }
            resigned
        }

        #[unsafe(method(krakenCopyText:))]
        fn copy_text(&self, _: Option<&AnyObject>) {
            let board: Option<Retained<NSPasteboard>> = self.ivars().fixture_pasteboard.borrow().clone()
                .or_else(|| unsafe { msg_send![NSPasteboard::class(), generalPasteboard] });
            let copied = board.is_some_and(|board| {
                board.clearContents();
                board.setString_forType(
                    &NSString::from_str(&self.ivars().text.borrow()),
                    unsafe { NSPasteboardTypeString },
                )
            });
            self.show_status(if copied { "Copied" } else { "Retry" });
            if let Some(timer) = self.ivars().timer.borrow_mut().take() {
                timer.invalidate();
            }
            // AppKit runs dialog buttons in a modal run-loop mode.
            let timer = unsafe {
                NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                    1.25, self, sel!(krakenResetCopy:), None, false,
                )
            };
            let run_loop = NSRunLoop::currentRunLoop();
            unsafe {
                run_loop.addTimer_forMode(&timer, NSDefaultRunLoopMode);
                run_loop.addTimer_forMode(&timer, NSModalPanelRunLoopMode);
            }
            self.ivars().timer.replace(Some(timer));
        }

        #[unsafe(method(krakenResetCopy:))]
        fn reset_copy(&self, _: &NSTimer) {
            self.ivars().timer.take();
            self.show_status("Copy");
        }
    }
);

impl CopyButton {
    pub(super) fn new(
        mtm: MainThreadMarker,
        label: &str,
        text: impl Into<Arc<String>>,
        frame: NSRect,
    ) -> Retained<Self> {
        let button: Retained<Self> = unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(CopyState::default())), initWithFrame: frame]
        };
        button.replace_text(text);
        button.ivars().label.replace(label.to_owned());
        button.setTitle(&NSString::from_str(""));
        button.setBordered(false);
        button.setImagePosition(NSCellImagePosition::ImageOnly);
        button.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
        button.show_status("Copy");
        unsafe {
            button.setTarget(Some(&button));
            button.setAction(Some(sel!(krakenCopyText:)));
        }
        button
    }

    pub(super) fn reveal_on_hover(&self) {
        self.ivars().reveal_on_hover.set(true);
        self.update_visibility();
    }

    pub(super) fn set_hovered(&self, hovered: bool) {
        if self.ivars().hovered.replace(hovered) != hovered {
            self.update_visibility();
        }
    }

    fn update_visibility(&self) {
        let state = self.ivars();
        let transparent = state.reveal_on_hover.get()
            && !state.hovered.get()
            && !state.focused.get()
            && self.status() == "Copy";
        if self.isTransparent() != transparent {
            // Keep the button in AppKit's key view loop and accessibility tree.
            self.setTransparent(transparent);
            if let Some(window) = self.window() {
                window.invalidateCursorRectsForView(self);
            }
        }
    }

    /// Shows the copy icon, or a brief checkmark or warning after a click.
    fn show_status(&self, status: &'static str) {
        self.ivars().status.set(status);
        let (name, description) = match status {
            "Copied" => ("checkmark", "Copied".to_owned()),
            "Retry" => ("exclamationmark.triangle", "Copy failed. Click to retry.".to_owned()),
            _ => ("doc.on.doc", self.ivars().label.borrow().clone()),
        };
        let description = NSString::from_str(&description);
        if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(name),
            Some(&description),
        ) {
            self.setImage(Some(&image));
        }
        self.setToolTip(Some(&description));
        self.setAccessibilityLabel(Some(&description));
        self.update_visibility();
    }

    pub(super) fn status(&self) -> &'static str {
        self.ivars().status.get()
    }

    pub(super) fn replace_text(&self, text: impl Into<Arc<String>>) {
        self.ivars().text.replace(text.into());
    }

    pub(super) fn verify_copy(&self, board: &NSPasteboard, expected: &str) {
        self.ivars()
            .fixture_pasteboard
            .replace(Some(board.retain()));
        unsafe { self.performClick(None) };
        self.ivars().fixture_pasteboard.take();
        let plain_text = unsafe { NSPasteboardTypeString };
        assert_eq!(
            board.stringForType(plain_text).as_deref(),
            Some(&*NSString::from_str(expected))
        );
        let types = board.types().expect("pasteboard types");
        assert!(types.iter().any(|kind| &*kind == plain_text));
        // AppKit also exposes the legacy name for the same plain-text data.
        assert!(
            types
                .iter()
                .all(|kind| &*kind == plain_text || kind.to_string() == "NSStringPboardType"),
            "Unexpected pasteboard types: {types:?}"
        );
        assert_eq!(self.status(), "Copied");
    }
}
