use super::*;
use objc2_foundation::{NSArray, NSAttributedString, NSCopying, NSNotFound, NSObject};

pub(super) struct TerminalTextInput {
    context: Retained<NSTextInputContext>,
    client: Retained<TerminalInputClient>,
}

struct KeyInput {
    raw: Option<String>,
    started_with_mark: bool,
}

struct MarkedText {
    text: Retained<NSString>,
    selected: NSRange,
}

struct InputClientState {
    terminal: Weak<TerminalTranscript>,
    line: Weak<NSTextField>,
    label: Weak<NSTextField>,
    marked: RefCell<Option<MarkedText>>,
    key: RefCell<Option<KeyInput>>,
    cancelling: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = InputClientState]
    struct TerminalInputClient;

    unsafe impl NSObjectProtocol for TerminalInputClient {}

    unsafe impl NSTextInputClient for TerminalInputClient {
        #[unsafe(method(insertText:replacementRange:))]
        unsafe fn insert_text(&self, text: &AnyObject, _replacement: NSRange) {
            let Some(text) = plain_text(text) else {
                return;
            };
            self.ivars().key.take();
            self.set_mark(None);
            if let Some(terminal) = self.terminal() {
                terminal.send_text(text.to_string());
            }
        }

        #[unsafe(method(doCommandBySelector:))]
        unsafe fn do_command(&self, _command: Sel) {
            if let Some(text) = self.take_raw_key()
                && let Some(terminal) = self.terminal()
            {
                terminal.send_text(text);
            }
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        unsafe fn set_marked_text(
            &self,
            text: &AnyObject,
            selected_range: NSRange,
            replacement_range: NSRange,
        ) {
            if self.terminal().is_none() {
                return;
            }
            let Some(text) = plain_text(text) else {
                return;
            };
            let (text, start) = {
                let marked = self.ivars().marked.borrow();
                match marked.as_ref() {
                    Some(previous) if valid_range(replacement_range, previous.text.length()) => (
                        previous.text.stringByReplacingCharactersInRange_withString(
                            replacement_range,
                            &text,
                        ),
                        replacement_range.location,
                    ),
                    _ => (text, 0),
                }
            };
            let length = text.length();
            let position = start.saturating_add(selected_range.location).min(length);
            let selection = NSRange::new(position, selected_range.length.min(length - position));
            self.set_mark((length != 0).then_some(MarkedText {
                text,
                selected: selection,
            }));
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            self.set_mark(None);
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            self.ivars()
                .marked
                .borrow()
                .as_ref()
                .map_or(NSRange::new(0, 0), |mark| mark.selected)
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            self.ivars()
                .marked
                .borrow()
                .as_ref()
                .map_or(NSRange::new(NSNotFound as usize, 0), |mark| {
                    NSRange::new(0, mark.text.length())
                })
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            self.ivars().marked.borrow().is_some()
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        unsafe fn attributed_substring(
            &self,
            range: NSRange,
            actual_range: *mut NSRange,
        ) -> Option<Retained<NSAttributedString>> {
            self.ivars()
                .marked
                .borrow()
                .as_ref()
                .filter(|marked| valid_range(range, marked.text.length()))
                .map(|marked| {
                    if let Some(actual_range) = unsafe { actual_range.as_mut() } {
                        *actual_range = range;
                    }
                    NSAttributedString::initWithString(
                        NSAttributedString::alloc(),
                        &marked.text.substringWithRange(range),
                    )
                })
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_marked_attributes(&self) -> Retained<NSArray<NSString>> {
            NSArray::new()
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        unsafe fn first_rect(&self, range: NSRange, actual_range: *mut NSRange) -> NSRect {
            let Some(label) = self.ivars().label.load() else {
                return NSRect::ZERO;
            };
            let Some(window) = label.window() else {
                return NSRect::ZERO;
            };
            let marked = self.ivars().marked.borrow();
            let length = marked.as_ref().map_or(0, |mark| mark.text.length());
            let start = range.location.min(length);
            let anchor = NSRange::new(start, 0);
            if let Some(actual_range) = unsafe { actual_range.as_mut() } {
                *actual_range = anchor;
            }
            let measurable = label.attributedStringValue();
            let width = if start <= measurable.length() {
                measurable
                    .attributedSubstringFromRange(NSRange::new(0, start))
                    .size()
                    .width
            } else {
                0.
            };
            let mut frame = label.convertRect_toView(label.bounds(), None);
            frame.origin.x += width.min(frame.size.width);
            frame.size.width = 1.;
            window.convertRectToScreen(frame)
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> usize {
            NSNotFound as usize
        }
    }
);

impl TerminalTextInput {
    pub(super) fn new(
        terminal: &TerminalTranscript,
        line: &NSTextField,
        label: &NSTextField,
    ) -> Self {
        let mtm = terminal.mtm();
        let client: Retained<TerminalInputClient> = unsafe {
            msg_send![
                super(TerminalInputClient::alloc(mtm).set_ivars(InputClientState {
                    terminal: Weak::new(terminal),
                    line: Weak::new(line),
                    label: Weak::new(label),
                    marked: RefCell::new(None),
                    key: RefCell::new(None),
                    cancelling: Cell::new(false),
                })),
                init
            ]
        };
        let context = NSTextInputContext::initWithClient(
            NSTextInputContext::alloc(mtm),
            ProtocolObject::from_ref(&*client),
        );
        Self { context, client }
    }

    pub(super) fn context(&self) -> Retained<NSTextInputContext> {
        self.context.clone()
    }

    pub(super) fn has_marked(&self) -> bool {
        self.client.ivars().marked.borrow().is_some()
    }

    pub(super) fn handle(&self, event: &NSEvent, raw: Option<String>) -> Option<String> {
        self.client.ivars().key.replace(Some(KeyInput {
            raw,
            started_with_mark: self.has_marked(),
        }));
        if self.context.handleEvent(event) {
            self.client.ivars().key.take();
            None
        } else {
            self.client.take_raw_key()
        }
    }

    pub(super) fn cancel(&self) {
        let state = self.client.ivars();
        if !state.cancelling.replace(true) {
            state.key.take();
            self.context.discardMarkedText();
            self.client.set_mark(None);
            state.cancelling.set(false);
        }
    }
}

impl TerminalInputClient {
    fn terminal(&self) -> Option<Retained<TerminalTranscript>> {
        self.ivars()
            .terminal
            .load()
            .filter(|terminal| terminal.direct_input_enabled() && !self.ivars().cancelling.get())
    }

    fn take_raw_key(&self) -> Option<String> {
        self.ivars()
            .key
            .take()
            .filter(|key| !key.started_with_mark && self.ivars().marked.borrow().is_none())
            .and_then(|key| key.raw)
    }

    fn set_mark(&self, marked: Option<MarkedText>) {
        let visible = marked.is_some();
        if let Some(label) = self.ivars().label.load() {
            if let Some(mark) = &marked {
                let value = NSMutableAttributedString::initWithString(
                    NSMutableAttributedString::alloc(),
                    &mark.text,
                );
                let underline = NSNumber::new_i32(1);
                unsafe {
                    value.addAttribute_value_range(
                        NSUnderlineStyleAttributeName,
                        &underline,
                        NSRange::new(0, value.length()),
                    );
                    if mark.selected.length > 0 {
                        value.addAttribute_value_range(
                            NSBackgroundColorAttributeName,
                            &NSColor::selectedTextBackgroundColor(),
                            mark.selected,
                        );
                    }
                }
                label.setAttributedStringValue(&value);
            } else {
                label.setStringValue(&NSString::from_str(""));
            }
            label.setHidden(!visible);
        }
        if let Some(line) = self.ivars().line.load() {
            line.setHidden(visible);
        }
        self.ivars().marked.replace(marked);
    }
}

fn valid_range(range: NSRange, length: usize) -> bool {
    range.location <= length && range.length <= length - range.location
}

fn plain_text(value: &AnyObject) -> Option<Retained<NSString>> {
    if let Some(text) = value.downcast_ref::<NSString>() {
        Some(text.copy())
    } else {
        value
            .downcast_ref::<NSAttributedString>()
            .map(NSAttributedString::string)
    }
}
