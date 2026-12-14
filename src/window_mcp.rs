use super::*;
use kraken::mcp_elicitation::{Choice, Elicitation, Field, FieldKind, Mode, Response};
use objc2::ClassType;
use serde_json::{Map, Value};

const WIDTH: f64 = 480.;
const APPROVE_ONCE: NSModalResponse = NSAlertThirdButtonReturn;
const APPROVE_SESSION: NSModalResponse = NSAlertThirdButtonReturn + 1;

pub(super) struct Editor {
    pub(super) surface: Surface,
    prompt: Elicitation,
    inputs: Vec<FieldInput>,
}

#[derive(Clone)]
pub(super) enum Surface {
    Alert(Retained<NSAlert>),
    Approval(Retained<NSWindow>),
}

impl Surface {
    pub(super) fn window(&self) -> Retained<NSWindow> {
        match self {
            Self::Alert(alert) => alert.window(),
            Self::Approval(window) => window.clone(),
        }
    }

    pub(super) fn begin(
        &self,
        parent: &NSWindow,
        completion: &block2::Block<dyn Fn(NSModalResponse)>,
    ) {
        match self {
            Self::Alert(alert) => {
                alert.beginSheetModalForWindow_completionHandler(parent, Some(completion))
            }
            Self::Approval(window) => parent.beginSheet_completionHandler(window, Some(completion)),
        }
    }

    pub(super) fn run_modal(&self) -> NSModalResponse {
        match self {
            Self::Alert(alert) => alert.runModal(),
            Self::Approval(window) => {
                let app = NSApplication::sharedApplication(window.mtm());
                window.center();
                let response = app.runModalForWindow(window);
                window.orderOut(None);
                response
            }
        }
    }
}

define_class!(
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    struct ToolApprovalWindow;

    impl ToolApprovalWindow {
        #[unsafe(method(chooseMcpApproval:))]
        fn choose(&self, button: &NSButton) {
            if let Some(parent) = self.sheetParent() {
                parent.endSheet_returnCode(self, button.tag());
            } else {
                let app = NSApplication::sharedApplication(self.mtm());
                if app.modalWindow().as_deref() == Some(self.as_super()) {
                    app.stopModalWithCode(button.tag());
                }
            }
        }
    }
);

enum FieldInput {
    Text(Retained<NSTextField>),
    Menu(Retained<NSPopUpButton>, Vec<Value>),
    Multi(Vec<(Retained<NSButton>, String)>),
}

impl Editor {
    pub(super) fn new(
        mtm: MainThreadMarker,
        prompt: Elicitation,
        background: Option<&str>,
    ) -> Self {
        if prompt.tool_approval.is_some() {
            return Self {
                surface: Surface::Approval(tool_approval_sheet(mtm, &prompt, background)),
                prompt,
                inputs: Vec::new(),
            };
        }
        let alert = NSAlert::new(mtm);
        let mut title = format!("Request from {}", prompt.server);
        if let Some(thread) = background {
            title.push_str(&format!("\nBackground chat: {thread}"));
        }
        alert.setMessageText(&NSString::from_str(&title));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.addButtonWithTitle(&NSString::from_str("Decline"));
        let inputs = match &prompt.mode {
            Mode::Url { url, host } => {
                alert.addButtonWithTitle(&NSString::from_str("Open in browser"));
                let mut destination = format!("Destination: {host}");
                if host.split('.').any(|label| label.starts_with("xn--")) {
                    destination
                        .push_str("\nThis address contains an internationalized domain name.");
                }
                alert.setInformativeText(&NSString::from_str(&destination));
                let text = format!("{}\n\n{}", prompt.message, url);
                let preview =
                    scroll_preview(mtm, &text, WIDTH, 145., &NSFont::systemFontOfSize(13.));
                alert.setAccessoryView(Some(&preview));
                Vec::new()
            }
            Mode::Form { fields } => {
                let label = if fields.is_empty() {
                    "Confirm"
                } else {
                    "Send answers"
                };
                alert.addButtonWithTitle(&NSString::from_str(label));
                let (panel, inputs) = form(mtm, &prompt.message, fields);
                alert.setAccessoryView(Some(&panel));
                inputs
            }
        };
        Self {
            surface: Surface::Alert(alert),
            prompt,
            inputs,
        }
    }

    pub(super) fn response(&self, selection: NSModalResponse) -> Option<Response> {
        match selection {
            response if response == NSAlertSecondButtonReturn => Some(Response::Decline),
            response
                if response == APPROVE_SESSION
                    && self.prompt.accepts(&Response::AllowForSession) =>
            {
                Some(Response::AllowForSession)
            }
            response if response == APPROVE_ONCE => match &self.prompt.mode {
                Mode::Url { url, .. } => {
                    let opened = NSURL::URLWithString(&NSString::from_str(url))
                        .is_some_and(|target| NSWorkspace::sharedWorkspace().openURL(&target));
                    Some(if opened {
                        Response::Accept { content: None }
                    } else {
                        Response::Cancel
                    })
                }
                Mode::Form { .. } if self.prompt.tool_approval.is_some() => {
                    Some(Response::Accept { content: None })
                }
                Mode::Form { fields } => {
                    let mut content = Map::new();
                    for (field, input) in fields.iter().zip(&self.inputs) {
                        if let Some(value) = input.value(field)? {
                            content.insert(field.name.clone(), value);
                        }
                    }
                    let response = Response::Accept {
                        content: Some(content),
                    };
                    self.prompt.accepts(&response).then_some(response)
                }
            },
            _ => Some(Response::Cancel),
        }
    }

    pub(super) fn show_invalid(&self) {
        if let Surface::Alert(alert) = &self.surface {
            alert.setInformativeText(&NSString::from_str(
                "Check the required fields and their formats.",
            ));
        }
    }
}

fn tool_approval_sheet(
    mtm: MainThreadMarker,
    prompt: &Elicitation,
    background: Option<&str>,
) -> Retained<NSWindow> {
    const INSET: f64 = 20.;
    const BODY: f64 = WIDTH - 2. * INSET;
    const FOOTER: f64 = 54.;
    let approval = prompt.tool_approval.as_ref().expect("tool approval");
    let source = approval.connector.as_deref().unwrap_or(&prompt.server);
    let mut detail = format!("{source}  ·  {}", approval.tool);
    if let Some(thread) = background {
        detail.push_str(&format!("\nBackground chat: {thread}"));
    }
    let caption = NSTextField::wrappingLabelWithString(&NSString::from_str(&detail), mtm);
    caption.setFont(Some(&NSFont::systemFontOfSize(12.)));
    caption.setTextColor(Some(&NSColor::secondaryLabelColor()));
    caption.setSelectable(true);
    let caption_height = caption
        .cell()
        .unwrap()
        .cellSizeForBounds(rect(0., 0., BODY, 500.))
        .height
        .ceil();

    let title = NSTextField::wrappingLabelWithString(&NSString::from_str(&prompt.message), mtm);
    let title_font = semibold(16.);
    title.setFont(Some(&title_font));
    let title_height = title
        .cell()
        .unwrap()
        .cellSizeForBounds(rect(0., 0., BODY, 1000.))
        .height
        .ceil();
    let heading_height = title_height.clamp(21., 75.);

    let preview = approval.arguments.as_deref().and_then(|arguments| {
        let rows = match serde_json::from_str::<Map<String, Value>>(arguments) {
            Ok(object) if object.is_empty() => return None,
            Ok(object) => object
                .iter()
                .map(|(name, value)| format!("{}  {value}", name.escape_debug()))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(_) => arguments.to_owned(),
        };
        let lines: usize = rows
            .lines()
            .map(|line| line.chars().count().div_ceil(65).max(1))
            .sum();
        let height = (lines as f64 * 16. + 12.).clamp(30., 112.);
        Some((rows, height))
    });
    let details_height = preview.as_ref().map_or(0., |(_, height)| height + 12.);
    let height = FOOTER + details_height + caption_height + heading_height + 26.;
    let frame = rect(0., 0., WIDTH, height);
    let window: Retained<ToolApprovalWindow> = unsafe {
        msg_send![ToolApprovalWindow::alloc(mtm),
            initWithContentRect: frame,
            styleMask: NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView,
            backing: NSBackingStoreType::Buffered,
            defer: false]
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Tool approval"));
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setTitlebarAppearsTransparent(true);
    let body = NSView::initWithFrame(NSView::alloc(mtm), frame);
    window.setContentView(Some(&body));

    let heading = rect(INSET, height - INSET - heading_height, BODY, heading_height);
    if title_height <= heading_height {
        title.setFrame(heading);
        body.addSubview(&title);
    } else {
        let scroll = scroll_preview(mtm, &prompt.message, BODY, heading_height, &title_font);
        scroll.setFrame(heading);
        body.addSubview(&scroll);
    }
    caption.setFrame(rect(INSET, FOOTER + details_height, BODY, caption_height));
    body.addSubview(&caption);
    if let Some((rows, height)) = preview {
        panel(
            mtm,
            rect(INSET, FOOTER, BODY, height),
            &NSColor::controlBackgroundColor(),
            8.,
            &body,
        );
        let scroll = scroll_preview(
            mtm,
            &rows,
            BODY,
            height,
            &NSFont::monospacedSystemFontOfSize_weight(12., unsafe { NSFontWeightRegular }),
        );
        scroll.setFrameOrigin(NSPoint::new(INSET, FOOTER));
        scroll.setDrawsBackground(false);
        if let Some(text) = scroll
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
        {
            text.setDrawsBackground(false);
        }
        scroll.setAutohidesScrollers(true);
        scroll.setAccessibilityLabel(Some(&NSString::from_str("Tool arguments")));
        body.addSubview(&scroll);
    }

    let actions = [
        ("Cancel", NSAlertFirstButtonReturn, INSET, 68.),
        ("Decline", NSAlertSecondButtonReturn, INSET + 73., 72.),
        (
            "Allow for this session",
            APPROVE_SESSION,
            WIDTH - INSET - 252.,
            150.,
        ),
        ("Allow once", APPROVE_ONCE, WIDTH - INSET - 96., 96.),
    ];
    for (title, response, x, width) in actions {
        if response == APPROVE_SESSION && !approval.can_allow_for_session {
            continue;
        }
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(&window),
                Some(sel!(chooseMcpApproval:)),
                mtm,
            )
        };
        button.setFrame(rect(x, 14., width, 28.));
        button.setTag(response);
        if response == NSAlertFirstButtonReturn {
            button.setKeyEquivalent(&NSString::from_str("\u{1b}"));
            button.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
            window.setInitialFirstResponder(Some(&button));
        } else if response == APPROVE_ONCE {
            button.setKeyEquivalent(&NSString::from_str("\r"));
            button.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
            button.setBezelColor(Some(&NSColor::controlAccentColor()));
        }
        body.addSubview(&button);
    }
    window.into_super()
}

impl FieldInput {
    fn value(&self, field: &Field) -> Option<Option<Value>> {
        match self {
            Self::Text(input) => {
                let text = input.stringValue().to_string();
                if text.is_empty() && !field.required {
                    return Some(None);
                }
                let value = if matches!(field.kind, FieldKind::Number { .. }) {
                    serde_json::from_str(&text).ok()?
                } else {
                    Value::String(text)
                };
                field.kind.accepts(&value).then_some(Some(value))
            }
            Self::Menu(menu, values) => Some(
                usize::try_from(menu.indexOfSelectedItem() - 1)
                    .ok()
                    .and_then(|index| values.get(index))
                    .cloned(),
            ),
            Self::Multi(buttons) => {
                let values: Vec<_> = buttons
                    .iter()
                    .filter(|(button, _)| button.state() == NSControlStateValueOn)
                    .map(|(_, value)| Value::String(value.clone()))
                    .collect();
                Some(
                    (field.required || !values.is_empty() || field.default.is_some())
                        .then_some(Value::Array(values)),
                )
            }
        }
    }
}

fn form(
    mtm: MainThreadMarker,
    message: &str,
    fields: &[Field],
) -> (Retained<NSScrollView>, Vec<FieldInput>) {
    let heights: Vec<_> = fields
        .iter()
        .map(|field| {
            let input = match &field.kind {
                FieldKind::MultiChoice { options, .. } => options.len() as f64 * 25.,
                _ => 33.,
            };
            input
                + 22.
                + if field.description.is_empty() {
                    0.
                } else {
                    51.
                }
        })
        .collect();
    let lines: usize = message
        .lines()
        .map(|line| line.chars().count().div_ceil(68).max(1))
        .sum();
    let message_height = (lines as f64 * 18. + 12.).clamp(38., 86.);
    let height = heights.iter().sum::<f64>() + message_height + 18.;
    let panel = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, height));
    let description = scroll_preview(
        mtm,
        message,
        WIDTH - 18.,
        message_height,
        &NSFont::systemFontOfSize(13.),
    );
    description.setFrameOrigin(NSPoint::new(0., height - message_height - 4.));
    panel.addSubview(&description);
    let mut top = height - message_height - 16.;
    let mut inputs = Vec::with_capacity(fields.len());
    for (field, height) in fields.iter().zip(heights) {
        let title = if field.required {
            format!("{} (required)", field.title)
        } else {
            field.title.clone()
        };
        label(mtm, &title, rect(4., top - 18., WIDTH - 25., 18.), &panel);
        let mut input_top = top - 20.;
        if !field.description.is_empty() {
            let desc = scroll_preview(
                mtm,
                &field.description,
                WIDTH - 18.,
                47.,
                &NSFont::systemFontOfSize(12.),
            );
            desc.setFrameOrigin(NSPoint::new(0., input_top - 48.));
            panel.addSubview(&desc);
            input_top -= 51.;
        }
        let input = match &field.kind {
            FieldKind::Text { .. } | FieldKind::Number { .. } => {
                let input = text_input(mtm, rect(4., input_top - 28., WIDTH - 28., 27.));
                if let Some(default) = &field.default {
                    let value = default
                        .as_str()
                        .map_or_else(|| default.to_string(), str::to_owned);
                    input.setStringValue(&NSString::from_str(&value));
                }
                input.setAccessibilityLabel(Some(&NSString::from_str(&title)));
                panel.addSubview(&input);
                FieldInput::Text(input)
            }
            FieldKind::Boolean => picker(
                mtm,
                field,
                &title,
                input_top,
                &panel,
                [("Yes", Value::Bool(true)), ("No", Value::Bool(false))],
            ),
            FieldKind::Choice { options } => picker(
                mtm,
                field,
                &title,
                input_top,
                &panel,
                options
                    .iter()
                    .map(|choice| (choice.title.as_str(), Value::String(choice.value.clone()))),
            ),
            FieldKind::MultiChoice { options, .. } => FieldInput::Multi(
                options
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        checkbox(
                            mtm,
                            field,
                            choice,
                            input_top - (index as f64 + 1.) * 25.,
                            &panel,
                        )
                    })
                    .collect(),
            ),
        };
        inputs.push(input);
        top -= height;
    }
    let viewport = height.min(380.);
    let scroll =
        NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., WIDTH, viewport));
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setDocumentView(Some(&panel));
    scroll
        .contentView()
        .scrollToPoint(NSPoint::new(0., height - viewport));
    (scroll, inputs)
}

fn picker<'a>(
    mtm: MainThreadMarker,
    field: &Field,
    title: &str,
    top: f64,
    panel: &NSView,
    items: impl IntoIterator<Item = (&'a str, Value)>,
) -> FieldInput {
    let menu = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(4., top - 30., WIDTH - 28., 29.),
        false,
    );
    menu.setAccessibilityLabel(Some(&NSString::from_str(title)));
    menu.addItemWithTitle(&NSString::from_str("Choose an answer"));
    let mut values = Vec::new();
    for (label, value) in items {
        menu.addItemWithTitle(&NSString::from_str(&format!(
            "{} · {label}",
            values.len() + 1
        )));
        if field.default.as_ref() == Some(&value) {
            menu.selectItemAtIndex(values.len() as isize + 1);
        }
        values.push(value);
    }
    panel.addSubview(&menu);
    FieldInput::Menu(menu, values)
}

fn checkbox(
    mtm: MainThreadMarker,
    field: &Field,
    choice: &Choice,
    y: f64,
    panel: &NSView,
) -> (Retained<NSButton>, String) {
    let button = unsafe {
        NSButton::checkboxWithTitle_target_action(
            &NSString::from_str(&choice.title),
            None,
            None,
            mtm,
        )
    };
    if field
        .default
        .as_ref()
        .and_then(Value::as_array)
        .is_some_and(|selected| {
            selected
                .iter()
                .any(|value| value.as_str() == Some(&choice.value))
        })
    {
        button.setState(NSControlStateValueOn);
    }
    button.setFrame(rect(4., y, WIDTH - 28., 22.));
    panel.addSubview(&button);
    (button, choice.value.clone())
}
