use super::*;
use crate::shell_highlight::ShellColor;
use crate::transcript::{self, CodeColor, CopyItem, Face, Rendered, TextStyle, Transcript};
use dispatch2::{DispatchQoS, GlobalQueueIdentifier};
use objc2_app_kit::{NSControlSize, NSProgressIndicator, NSProgressIndicatorStyle, NSWorkspace};
use objc2_foundation::{NSArray, NSMouseInRect, NSNumber};
use std::cell::OnceCell;
use std::collections::HashMap;

use super::window_inline_images::{ImageCache, ImageLoad, attach_thumbnail};

#[derive(Clone, Copy)]
pub(super) enum TranscriptPosition {
    Start,
    Follow,
    End,
    Control(&'static str, usize),
    Prepend,
    Append,
}

define_class!(
    #[unsafe(super(NSScrollView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = objc2::rc::Weak<Controller>]
    pub(super) struct TranscriptScrollView;

    impl TranscriptScrollView {
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), scrollWheel: event] };
            let dy = event.scrollingDeltaY();
            if dy.abs() > event.scrollingDeltaX().abs()
                && let Some(controller) = self.ivars().load()
            {
                controller.scroll_transcript(dy > 0.);
            }
        }
    }
);

impl TranscriptScrollView {
    pub(super) fn new(mtm: MainThreadMarker, frame: NSRect, controller: &Controller) -> Retained<Self> {
        unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(objc2::rc::Weak::new(controller))), initWithFrame: frame]
        }
    }
}

type CopyRows = Vec<(usize, &'static str, Retained<CopyButton>)>;

#[derive(Default)]
pub(super) struct TranscriptState {
    copies: RefCell<CopyRows>,
    copy_content_end: Cell<f64>,
    images: RefCell<ImageCache>,
    image_wake: RefCell<Option<Box<dyn Fn()>>>,
    follow_images: Cell<bool>,
    /// Character offset of the "Working…" row while a turn runs.
    working: Cell<Option<usize>>,
    page_boundary: Cell<Option<usize>>,
    spinner: OnceCell<Retained<NSProgressIndicator>>,
    spinner_running: Cell<bool>,
}

/// The spinner's side, and the gap between it and "Working…".
const SPINNER: f64 = 14.;
const SPINNER_GAP: f64 = 6.;

define_class!(
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TranscriptState]
    pub(super) struct TranscriptView;

    impl TranscriptView {
        #[unsafe(method(layout))]
        fn layout(&self) {
            let _: () = unsafe { msg_send![super(self), layout] };
            self.layout_copy_buttons();
            self.layout_working();
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseEntered: event] };
            self.handle_copy_motion(event.locationInWindow());
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseExited: event] };
            self.update_copy_hover(event.locationInWindow());
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let _: () = unsafe { msg_send![super(self), mouseMoved: event] };
            self.handle_copy_motion(event.locationInWindow());
        }
    }
);

impl TranscriptView {
    pub(super) fn is_on_older_page(&self, index: usize) -> bool {
        self.ivars().page_boundary.get().is_some_and(|start| index < start)
    }

    #[cfg(debug_assertions)]
    pub(super) fn page_boundary_y(&self) -> Option<f64> {
        self.ivars().page_boundary.get().map(|index| character_y(self, index))
    }

    pub(super) fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let view: Retained<Self> = unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(TranscriptState::default())), initWithFrame: frame]
        };
        view.setEditable(false);
        // Request TextKit 1, which draws NSTextBlock backgrounds.
        let _ = unsafe { view.layoutManager() };
        view.setSelectable(true);
        view.setRichText(true);
        view.setAutomaticLinkDetectionEnabled(false);
        // The disclosure links use their own text color.
        unsafe { view.setLinkTextAttributes(Some(&NSDictionary::new())) };
        view.setDrawsBackground(false);
        view.setFont(Some(&NSFont::systemFontOfSize(15.)));
        view.setTextContainerInset(NSSize::new(COPY_WIDTH + 7., 14.));
        view.setVerticallyResizable(true);
        view.setHorizontallyResizable(false);
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        if let Some(container) = unsafe { view.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        let tracking = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseEnteredAndExited | NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveInActiveApp | NSTrackingAreaOptions::InVisibleRect,
                Some(&view),
                None,
            )
        };
        view.addTrackingArea(&tracking);
        view
    }

    fn update_copy_buttons(&self, items: Vec<CopyItem>, preserve: bool) {
        let mut rows = self.ivars().copies.borrow_mut();
        let mut old = std::mem::take(&mut *rows).into_iter();
        for item in items {
            let button = match old.next() {
                Some((offset, label, button)) if preserve
                    && offset == item.offset && label == item.label =>
                {
                    button.replace_text(item.text);
                    button
                }
                previous => {
                    if let Some((_, _, button)) = previous {
                        button.removeFromSuperview();
                    }
                    let button = CopyButton::new(
                        self.mtm(), item.label, item.text, rect(0., 0., COPY_WIDTH, COPY_HEIGHT),
                    );
                    button.reveal_on_hover();
                    self.addSubview(&button);
                    button
                }
            };
            rows.push((item.offset, item.label, button));
        }
        for (_, _, button) in old {
            button.removeFromSuperview();
        }
        self.setNeedsLayout(true);
    }

    fn layout_copy_buttons(&self) {
        let rows = self.ivars().copies.borrow();
        if rows.is_empty() {
            return;
        }
        let (Some(layout), Some(container)) = (unsafe { (self.layoutManager(), self.textContainer()) }) else { return };
        let origin = self.textContainerOrigin();
        let x = self.bounds().size.width - COPY_WIDTH - 5.;
        for (offset, _, button) in rows.iter() {
            let glyph = layout.glyphIndexForCharacterAtIndex(*offset);
            let line = unsafe {
                layout.lineFragmentRectForGlyphAtIndex_effectiveRange(glyph, std::ptr::null_mut())
            };
            let y = origin.y + line.origin.y + (line.size.height - COPY_HEIGHT) / 2.;
            button.setFrameOrigin(NSPoint::new(x, y));
        }
        let content_end = self.ivars().working.get().map_or_else(
            || layout.usedRectForTextContainer(&container).max().y,
            |offset| {
                let glyph = layout.glyphIndexForCharacterAtIndex(offset);
                unsafe {
                    layout.lineFragmentRectForGlyphAtIndex_effectiveRange(glyph, std::ptr::null_mut())
                }
                .min().y
            },
        );
        self.ivars().copy_content_end.set(origin.y + content_end);
        drop(rows);
        self.refresh_copy_hover();
    }

    pub(super) fn refresh_copy_hover(&self) {
        if let Some(window) = self.window() {
            self.update_copy_hover(window.mouseLocationOutsideOfEventStream());
        }
    }

    fn handle_copy_motion(&self, location: NSPoint) {
        if self.update_copy_hover(location) {
            NSCursor::pointingHandCursor().set();
        }
    }

    fn update_copy_hover(&self, location: NSPoint) -> bool {
        let point = self.convertPoint_fromView(location, None);
        let rows = self.ivars().copies.borrow();
        let hovered = if NSMouseInRect(point, self.visibleRect(), true)
            && point.y < self.ivars().copy_content_end.get()
        {
            // Each copy target covers the lines up to the next target.
            rows.partition_point(|(_, _, button)| button.frame().origin.y <= point.y + 2.)
                .checked_sub(1)
        } else {
            None
        };
        for (index, (_, _, button)) in rows.iter().enumerate() {
            button.set_hovered(hovered == Some(index));
        }
        hovered.is_some_and(|index| NSMouseInRect(point, rows[index].2.frame(), true))
    }

    /// Shows the spinner beside the "Working…" row at `offset`, or hides it.
    fn set_working(&self, offset: Option<usize>) {
        self.ivars().working.set(offset);
        let spinner = match (offset, self.ivars().spinner.get()) {
            (None, None) => return,
            (None, Some(spinner)) => {
                self.set_spinner_animation(spinner, false);
                spinner.setHidden(true);
                return;
            }
            (Some(_), _) => self.ivars().spinner.get_or_init(|| {
                let spinner = NSProgressIndicator::initWithFrame(
                    NSProgressIndicator::alloc(self.mtm()),
                    rect(0., 0., SPINNER, SPINNER),
                );
                spinner.setStyle(NSProgressIndicatorStyle::Spinning);
                spinner.setControlSize(NSControlSize::Small);
                spinner.setIndeterminate(true);
                // With Reduce Motion the spinner stays still but visible.
                spinner.setDisplayedWhenStopped(true);
                self.addSubview(&spinner);
                spinner
            }),
        };
        spinner.setHidden(false);
        self.set_spinner_animation(
            spinner, !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
        );
        self.setNeedsLayout(true);
    }

    fn set_spinner_animation(&self, spinner: &NSProgressIndicator, animated: bool) {
        if self.ivars().spinner_running.replace(animated) != animated {
            if animated {
                unsafe { spinner.startAnimation(None) };
            } else {
                unsafe { spinner.stopAnimation(None) };
            }
        }
    }

    fn layout_working(&self) {
        let (Some(offset), Some(spinner)) = (self.ivars().working.get(), self.ivars().spinner.get()) else {
            return;
        };
        let (Some(layout), Some(container)) = (unsafe { (self.layoutManager(), self.textContainer()) }) else {
            return;
        };
        let glyph = layout.glyphIndexForCharacterAtIndex(offset);
        let text = layout.boundingRectForGlyphRange_inTextContainer(NSRange::new(glyph, 1), &container);
        let origin = self.textContainerOrigin();
        spinner.setFrameOrigin(NSPoint::new(
            origin.x + text.origin.x - SPINNER - SPINNER_GAP,
            origin.y + text.mid().y - SPINNER / 2.,
        ));
    }

    pub(super) fn working_spinner(&self) -> Option<Retained<NSProgressIndicator>> {
        self.ivars().spinner.get().filter(|spinner| !spinner.isHidden()).cloned()
    }

    pub(super) fn copy_buttons(&self) -> Vec<Retained<CopyButton>> {
        self.ivars().copies.borrow().iter().map(|(_, _, button)| button.clone()).collect()
    }

    pub(super) fn image_source(&self, index: usize) -> Option<transcript::ImageSource> {
        self.ivars().images.borrow().source_at(index).cloned()
    }

    pub(super) fn image_offset(&self, image: usize) -> Option<usize> {
        self.ivars().images.borrow().offset(image)
    }

    pub(super) fn image_generation(&self) -> u64 {
        self.ivars().images.borrow().generation()
    }

    pub(super) fn images_settled(&self) -> bool {
        self.ivars().images.borrow().settled()
    }

    pub(super) fn set_image_wake(&self, wake: impl Fn() + 'static) {
        self.ivars().image_wake.replace(Some(Box::new(wake)));
    }

    fn load_images(&self) {
        for load in self.ivars().images.borrow_mut().take_loads() {
            let target = MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm());
            image_worker().exec_async(move || {
                let bytes = load.read();
                DispatchQueue::main().exec_async(move || {
                    let mtm = MainThreadMarker::new().expect("main dispatch queue");
                    if let Some(view) = target.get(mtm).load() {
                        view.finish_image(load, bytes);
                    }
                });
            });
        }
    }

    fn finish_image(&self, load: ImageLoad, bytes: Option<Vec<u8>>) {
        let updated = self.ivars().images.borrow_mut().finish(load, bytes);
        if let Some((image, offsets)) = updated
            && let Some(storage) = unsafe { self.textStorage() }
        {
            let scroll = self.enclosingScrollView();
            let follow = self.ivars().follow_images.get()
                && scroll.as_deref().is_some_and(at_transcript_end)
                && NSTextInputClient::selectedRange(&**self).length == 0;
            storage.beginEditing();
            for offset in offsets {
                storage.replaceCharactersInRange_withString(
                    NSRange::new(offset, 2),
                    &NSString::from_str("\u{fffc}\n"),
                );
                attach_thumbnail(&storage, offset, &image, self.mtm());
            }
            storage.endEditing();
            self.setNeedsLayout(true);
            if follow && let Some(scroll) = scroll {
                if let (Some(layout), Some(container)) = unsafe { (self.layoutManager(), self.textContainer()) } {
                    layout.ensureLayoutForTextContainer(&container);
                }
                let clip = scroll.contentView();
                let bounds = clip.bounds();
                let bottom = clip.documentRect().max().y - bounds.size.height;
                let destination = clip.constrainBoundsRect(NSRect::new(NSPoint::new(bounds.origin.x, bottom), bounds.size));
                clip.scrollToPoint(destination.origin);
                scroll.reflectScrolledClipView(&clip);
            }
        }
        self.load_images();
        if let Some(wake) = self.ivars().image_wake.borrow().as_ref() {
            wake();
        }
    }

    pub(super) fn click_character_for_snapshot(&self, index: usize) {
        let window = self.window().expect("transcript window");
        let (Some(layout), Some(container)) = (unsafe { (self.layoutManager(), self.textContainer()) }) else {
            panic!("transcript text layout");
        };
        self.scrollRangeToVisible(NSRange::new(index, 1));
        let origin = self.textContainerOrigin();
        let glyph = layout.glyphIndexForCharacterAtIndex(index);
        let bounds = layout.boundingRectForGlyphRange_inTextContainer(NSRange::new(glyph, 1), &container);
        let point = self.convertPoint_toView(NSPoint::new(origin.x + bounds.mid().x, origin.y + bounds.mid().y), None);
        let event = |kind| {
            NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind, point, NSEventModifierFlags::empty(), 0., window.windowNumber(), None, 0, 1, 1.,
            ).expect("transcript click event")
        };
        let app = NSApplication::sharedApplication(self.mtm());
        app.postEvent_atStart(&event(NSEventType::LeftMouseUp), true);
        self.mouseDown(&event(NSEventType::LeftMouseDown));
    }
}

pub(super) fn image_worker() -> dispatch2::DispatchRetained<DispatchQueue> {
    DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(DispatchQoS::Utility))
}

pub(super) fn at_transcript_end(scroll: &NSScrollView) -> bool {
    let clip = scroll.contentView();
    // Allow for fractional points introduced by TextKit and Retina rounding.
    clip.bounds().max().y + 2. >= clip.documentRect().max().y
}

fn character_y(view: &TranscriptView, index: usize) -> f64 {
    if index < view.string().length()
        && let (Some(layout), Some(container)) = unsafe { (view.layoutManager(), view.textContainer()) }
    {
        let glyph = layout.glyphIndexForCharacterAtIndex(index);
        if glyph < layout.numberOfGlyphs() {
            let bounds = layout.boundingRectForGlyphRange_inTextContainer(NSRange::new(glyph, 1), &container);
            return view.textContainerOrigin().y + bounds.origin.y;
        }
    }
    view.textContainerOrigin().y
}

pub(super) fn show_transcript(
    view: &TranscriptView,
    scroll: &NSScrollView,
    workspace: &Path,
    socket: Option<&Path>,
    (transcript, page): (&Transcript, usize),
    older_page: Option<(&Transcript, usize)>,
    position: TranscriptPosition,
    working: bool,
) {
    let previous = view.string();
    let selected = NSTextInputClient::selectedRange(&**view);
    let selected_text = (selected.length > 0 && selected.location.saturating_add(selected.length) <= previous.length())
        .then(|| previous.substringWithRange(selected));
    let at_end = previous.is_empty() || at_transcript_end(scroll);
    view.ivars().follow_images.set(
        matches!(position, TranscriptPosition::End)
            || (matches!(position, TranscriptPosition::Follow) && at_end && selected.length == 0),
    );
    let clip = scroll.contentView();
    let offset = clip.bounds().origin;
    let rendered = transcript::render_page(transcript, page);
    let (mut rendered, boundary) = if let Some((older, page)) = older_page {
        let mut older = transcript::render_page(older, page);
        let boundary = older.append_page(rendered);
        (older, Some(boundary))
    } else {
        (rendered, None)
    };
    let prior_boundary = view.ivars().page_boundary.replace(boundary);
    let anchor = match position {
        TranscriptPosition::Prepend => Some((0, boundary.unwrap_or(0))),
        TranscriptPosition::Append => Some((prior_boundary.unwrap_or(0), 0)),
        _ => None,
    };
    let anchor_y = anchor.map(|(before, _)| character_y(view, before));
    let output_control = if let TranscriptPosition::Control(prefix, entry) = position {
        let target = format!("{prefix}{entry}");
        rendered.links.iter().position(|link| *link == target).and_then(|link| {
            rendered.spans.iter().find(|span| span.link == Some(link))
                .map(|span| NSRange::new(span.offset, span.length))
        })
    } else {
        None
    };
    let copies = std::mem::take(&mut rendered.copies);
    let images = std::mem::take(&mut rendered.images);
    let styled = style_rendered(rendered, view.mtm(), view.bounds().size.width);
    let working = working.then(|| append_working(&styled));
    view.ivars().images.borrow_mut().prepare(workspace, socket, page, &styled, images, view.mtm());
    if let Some(storage) = unsafe { view.textStorage() } {
        storage.setAttributedString(&styled);
    }
    view.set_working(working);
    view.load_images();
    view.update_copy_buttons(copies, matches!(position, TranscriptPosition::Follow));
    let text = styled.string();
    let selection_anchor = anchor.or(matches!(position, TranscriptPosition::Follow).then_some((0, 0)));
    if let Some((before, after)) = selection_anchor
        && let Some(start) = selected.location.checked_sub(before)
        && let Some(selection) = selected_text
        && start + after + selected.length <= text.length()
    {
        let range = NSRange::new(start + after, selected.length);
        if text.substringWithRange(range) == selection {
            view.setSelectedRange(range);
        }
    }
    // Apply offsets after TextKit has laid out the updated text.
    if let (Some(layout), Some(container)) = unsafe { (view.layoutManager(), view.textContainer()) } {
        layout.ensureLayoutForTextContainer(&container);
    }
    let bounds = clip.bounds();
    let document = clip.documentRect();
    let bottom = document.max().y - bounds.size.height;
    let y = match position {
        TranscriptPosition::Start => {
            view.setSelectedRange(NSRange::new(0, 0));
            document.origin.y
        }
        TranscriptPosition::End => {
            view.setSelectedRange(NSRange::new(text.length(), 0));
            bottom
        }
        TranscriptPosition::Follow if at_end && selected.length == 0 => bottom,
        TranscriptPosition::Follow | TranscriptPosition::Control(..) => offset.y,
        TranscriptPosition::Prepend | TranscriptPosition::Append => {
            let (_, after) = anchor.expect("a scroll transition has a retained page");
            offset.y + character_y(view, after) - anchor_y.unwrap_or(0.)
        }
    };
    let destination = clip.constrainBoundsRect(NSRect::new(NSPoint::new(offset.x, y), bounds.size));
    clip.scrollToPoint(destination.origin);
    scroll.reflectScrolledClipView(&clip);
    if let Some(range) = output_control {
        view.setSelectedRange(NSRange::new(range.location, 0));
        view.scrollRangeToVisible(range);
    }
}

/// Ends the transcript with a muted "Working…" row, indented for the spinner,
/// and returns the row's character offset.
fn append_working(styled: &NSMutableAttributedString) -> usize {
    let separator = if styled.length() == 0 || styled.string().hasSuffix(&NSString::from_str("\n")) {
        ""
    } else {
        "\n"
    };
    let offset = styled.length() + separator.len();
    let row = NSMutableAttributedString::initWithString(
        NSMutableAttributedString::alloc(),
        &NSString::from_str(&format!("{separator}Working…")),
    );
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setParagraphSpacingBefore(10.);
    paragraph.setFirstLineHeadIndent(SPINNER + SPINNER_GAP);
    let all = NSRange::new(0, row.length());
    unsafe {
        row.addAttribute_value_range(NSFontAttributeName, &*NSFont::systemFontOfSize(13.), all);
        row.addAttribute_value_range(NSForegroundColorAttributeName, &*NSColor::secondaryLabelColor(), all);
        row.addAttribute_value_range(
            NSParagraphStyleAttributeName,
            &*paragraph,
            NSRange::new(separator.len(), all.length - separator.len()),
        );
    }
    styled.appendAttributedString(&row);
    offset
}

pub(super) fn style_rendered(
    rendered: Rendered,
    mtm: MainThreadMarker,
    width: f64,
) -> Retained<NSMutableAttributedString> {
    let text = NSString::from_str(&rendered.text);
    let styled =
        NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &text);
    if text.is_empty() {
        return styled;
    }
    let foreground = NSColor::labelColor();
    let muted = NSColor::secondaryLabelColor();
    let accent = NSColor::systemTealColor();
    let code_background = NSColor::quaternaryLabelColor();
    let body = NSMutableParagraphStyle::new();
    body.setLineSpacing(4.);
    let user_image = NSMutableParagraphStyle::new();
    user_image.setAlignment(NSTextAlignment::Right);
    let code = NSMutableParagraphStyle::new();
    code.setLineSpacing(3.);
    code.setFirstLineHeadIndent(7.);
    code.setHeadIndent(7.);
    // Code and terminal output sit in full-width blocks, like an editor or a terminal.
    let code_block = text_block(&NSColor::quaternarySystemFillColor());
    code.setTextBlocks(&NSArray::from_retained_slice(&[code_block]));
    let terminal_background = NSColor::colorWithSRGBRed_green_blue_alpha(0.11, 0.12, 0.13, 1.);
    let terminal_text = NSColor::colorWithSRGBRed_green_blue_alpha(0.86, 0.87, 0.88, 1.);
    let terminal_prompt = NSColor::colorWithSRGBRed_green_blue_alpha(0.55, 0.85, 0.62, 1.);
    let mut shell_colors = HashMap::new();
    let mut code_colors = HashMap::new();
    let terminal = NSMutableParagraphStyle::new();
    terminal.setLineSpacing(2.);
    terminal.setLineBreakMode(NSLineBreakMode::ByCharWrapping);
    terminal.setTextBlocks(&NSArray::from_retained_slice(&[text_block(&terminal_background)]));
    let tool_row = NSMutableParagraphStyle::new();
    tool_row.setLineSpacing(2.);
    tool_row.setParagraphSpacingBefore(2.);
    let alert = NSMutableParagraphStyle::new();
    alert.setLineSpacing(3.);
    alert.setParagraphSpacingBefore(6.);
    alert.setTextBlocks(&NSArray::from_retained_slice(&[card_block(&NSColor::systemRedColor())]));
    let alert_text = NSColor::systemRedColor();
    let notice = NSMutableParagraphStyle::new();
    notice.setLineSpacing(3.);
    notice.setParagraphSpacingBefore(4.);
    notice.setTextBlocks(&NSArray::from_retained_slice(&[card_block(&NSColor::systemOrangeColor())]));
    let quote = NSMutableParagraphStyle::new();
    quote.setLineSpacing(4.);
    quote.setFirstLineHeadIndent(13.);
    quote.setHeadIndent(13.);
    let single_line = NSNumber::new_i32(1);
    let link_color = NSColor::linkColor();
    let mut fonts = HashMap::new();
    let links: Vec<_> = rendered
        .links
        .iter()
        .map(|target| {
            if target.starts_with("http://") || target.starts_with("https://") {
                web_url(target).map(|url| url.into_super().into_super())
            } else {
                // A string is routed to the transcript delegate. It is never a file URL.
                Some(NSString::from_str(target).into_super().into_super())
            }
        })
        .collect();
    let bubble_fill = brand(0x2c7459).colorWithAlphaComponent(0.16);
    for span in rendered.spans {
        let font = fonts
            .entry(span.style)
            .or_insert_with(|| font_for(span.style, mtm));
        let bubble;
        let color = match span.style.face {
            Face::Assistant => &accent,
            Face::User
            | Face::Detail
            | Face::Quote
            | Face::ToolName
            | Face::ToolDetail
            | Face::UserImage
            | Face::Caption => &muted,
            Face::Terminal => &terminal_text,
            Face::TerminalPrompt => &terminal_prompt,
            Face::Shell(token) => shell_colors.entry(token).or_insert_with(|| shell_color(token)),
            Face::CodeToken(token) => code_colors.entry(token).or_insert_with(|| code_color(token)),
            Face::AlertTitle => &alert_text,
            _ => &foreground,
        };
        let paragraph = match span.style.face {
            Face::CodeBlock | Face::CodeToken(_) => &code,
            Face::Terminal | Face::TerminalPrompt | Face::Shell(_) => &terminal,
            Face::ToolName | Face::ToolDetail => &tool_row,
            Face::Quote => &quote,
            Face::AlertTitle | Face::Alert => &alert,
            Face::Notice => &notice,
            Face::UserImage => &user_image,
            Face::UserBubble => {
                let message = text.substringWithRange(NSRange::new(span.offset, span.length));
                bubble = user_bubble(&message, font, width, &bubble_fill);
                &bubble
            }
            _ => &body,
        };
        let range = NSRange::new(span.offset, span.length);
        // AppKit attribute names are static, and the renderer counts NSString UTF-16 units.
        unsafe {
            styled.addAttribute_value_range(NSFontAttributeName, &**font, range);
            styled.addAttribute_value_range(NSForegroundColorAttributeName, color, range);
            styled.addAttribute_value_range(NSParagraphStyleAttributeName, paragraph, range);
            if matches!(span.style.face, Face::InlineCode) {
                styled.addAttribute_value_range(
                    NSBackgroundColorAttributeName,
                    &code_background,
                    range,
                );
            }
            if span.style.struck {
                styled.addAttribute_value_range(NSStrikethroughStyleAttributeName, &single_line, range);
            }
            if let Some(url) = span.link.and_then(|index| links[index].as_ref()) {
                styled.addAttribute_value_range(NSLinkAttributeName, url, range);
                if span.style.face != Face::ToolName {
                    styled.addAttribute_value_range(NSForegroundColorAttributeName, &link_color, range);
                    styled.addAttribute_value_range(NSUnderlineStyleAttributeName, &single_line, range);
                }
            }
        }
    }
    styled
}

fn shell_color(token: ShellColor) -> Retained<NSColor> {
    let (r, g, b) = match token {
        ShellColor::Command => (156, 233, 170),
        ShellColor::Flag => (156, 213, 255),
        ShellColor::Quoted => (255, 216, 154),
        ShellColor::Variable => (225, 186, 255),
        ShellColor::Operator => (255, 177, 186),
        ShellColor::Comment => (165, 175, 183),
    };
    NSColor::colorWithSRGBRed_green_blue_alpha(r as f64 / 255., g as f64 / 255., b as f64 / 255., 1.)
}

fn code_color(token: CodeColor) -> Retained<NSColor> {
    let (light, dark) = match token {
        CodeColor::Keyword => (0x6b278f, 0xe2acff),
        CodeColor::String => (0x176037, 0x9ce9aa),
        CodeColor::Constant => (0x86440d, 0xffd89a),
        CodeColor::Comment => (0x505760, 0xaab4bf),
        CodeColor::Name => (0x18538b, 0x9cd5ff),
    };
    appearance_color(light, dark)
}

fn font_for(style: TextStyle, mtm: MainThreadMarker) -> Retained<NSFont> {
    let font = match style.face {
        Face::User | Face::Assistant | Face::Detail => semibold(12.5),
        Face::Caption => NSFont::systemFontOfSize(11.5),
        Face::Heading(level) => semibold(match level {
            1 => 24.,
            2 => 20.,
            _ => 17.,
        }),
        Face::CodeBlock | Face::CodeToken(_) | Face::InlineCode => {
            NSFont::monospacedSystemFontOfSize_weight(13., unsafe { NSFontWeightRegular })
        }
        Face::Terminal | Face::ToolDetail | Face::Shell(_) => {
            NSFont::monospacedSystemFontOfSize_weight(12., unsafe { NSFontWeightRegular })
        }
        Face::TerminalPrompt => {
            NSFont::monospacedSystemFontOfSize_weight(12., unsafe { NSFontWeightMedium })
        }
        Face::ToolName => semibold(12.5),
        Face::AlertTitle => semibold(15.),
        Face::Alert => NSFont::systemFontOfSize(14.),
        Face::Notice => NSFont::systemFontOfSize_weight(14., unsafe { NSFontWeightMedium }),
        _ if style.strong => semibold(15.),
        _ => NSFont::systemFontOfSize(15.),
    };
    if style.emphasis {
        NSFontManager::sharedFontManager(mtm)
            .convertFont_toHaveTrait(&font, NSFontTraitMask::ItalicFontMask)
    } else {
        font
    }
}

fn web_url(target: &str) -> Option<Retained<NSURL>> {
    let url = NSURL::URLWithString(&NSString::from_str(target))?;
    let ordinary_web = url
        .scheme()
        .is_some_and(|scheme| matches!(scheme.to_string().as_str(), "http" | "https"));
    (ordinary_web
        && url.host().is_some_and(|host| !host.is_empty())
        && url.user().is_none()
        && url.password().is_none())
    .then_some(url)
}

/// A full-width block with a background and padding.
fn text_block(background: &NSColor) -> Retained<NSTextBlock> {
    let block = NSTextBlock::new();
    block.setBackgroundColor(Some(background));
    block.setValue_type_forDimension(
        100.,
        NSTextBlockValueType::PercentageValueType,
        NSTextBlockDimension::Width,
    );
    for edge in [NSRectEdge::MinX, NSRectEdge::MaxX] {
        block.setWidth_type_forLayer_edge(10., NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Padding, edge);
    }
    for edge in [NSRectEdge::MinY, NSRectEdge::MaxY] {
        block.setWidth_type_forLayer_edge(6., NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Padding, edge);
    }
    block
}

/// A card: an outline and faint fill in `color`, with roomy padding.
fn card_block(color: &NSColor) -> Retained<NSTextBlock> {
    let block = text_block(&color.colorWithAlphaComponent(0.08));
    block.setBorderColor(Some(color));
    for edge in [NSRectEdge::MinX, NSRectEdge::MaxX, NSRectEdge::MinY, NSRectEdge::MaxY] {
        block.setWidth_type_forLayer_edge(2., NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Border, edge);
    }
    for edge in [NSRectEdge::MinX, NSRectEdge::MaxX] {
        block.setWidth_type_forLayer_edge(14., NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Padding, edge);
    }
    for edge in [NSRectEdge::MinY, NSRectEdge::MaxY] {
        block.setWidth_type_forLayer_edge(10., NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Padding, edge);
    }
    block
}

/// Bubble padding on each side, in points.
const BUBBLE_PAD_X: f64 = 12.;
const BUBBLE_PAD_Y: f64 = 8.;
/// A bubble is at most this share of the transcript's width.
const BUBBLE_MAX: f64 = 0.75;

/// A right-aligned bubble just wide enough for its longest line, up to three
/// quarters of the transcript. Widths are percentages, so the bubble follows
/// the window when it is resized.
fn user_bubble(
    text: &NSString,
    font: &NSFont,
    width: f64,
    fill: &NSColor,
) -> Retained<NSMutableParagraphStyle> {
    let width = width.max(200.);
    let attributes = NSDictionary::from_slices(
        &[unsafe { NSFontAttributeName }],
        &[font.as_ref() as &AnyObject],
    );
    let widest = text
        .to_string()
        .lines()
        .map(|line| unsafe { NSString::from_str(line).sizeWithAttributes(Some(&attributes)) }.width)
        .fold(0., f64::max);
    // Slack covers the text container's own insets and line fragment padding.
    let share = ((widest + 2. * BUBBLE_PAD_X + 24.) / width).min(BUBBLE_MAX) * 100.;
    // An unfilled outer block pushes the bubble right (a block fills its
    // margins too); the inner block draws the bubble itself.
    let place = NSTextBlock::new();
    place.setValue_type_forDimension(
        share,
        NSTextBlockValueType::PercentageValueType,
        NSTextBlockDimension::Width,
    );
    place.setWidth_type_forLayer_edge(
        100. - share,
        NSTextBlockValueType::PercentageValueType,
        NSTextBlockLayer::Margin,
        NSRectEdge::MinX,
    );
    // Keep the gap between messages outside the painted bubble.
    place.setWidth_type_forLayer_edge(
        6.,
        NSTextBlockValueType::AbsoluteValueType,
        NSTextBlockLayer::Margin,
        NSRectEdge::MinY,
    );
    let block = NSTextBlock::new();
    block.setBackgroundColor(Some(fill));
    block.setValue_type_forDimension(
        100.,
        NSTextBlockValueType::PercentageValueType,
        NSTextBlockDimension::Width,
    );
    for edge in [NSRectEdge::MinX, NSRectEdge::MaxX] {
        block.setWidth_type_forLayer_edge(BUBBLE_PAD_X, NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Padding, edge);
    }
    for edge in [NSRectEdge::MinY, NSRectEdge::MaxY] {
        block.setWidth_type_forLayer_edge(BUBBLE_PAD_Y, NSTextBlockValueType::AbsoluteValueType, NSTextBlockLayer::Padding, edge);
    }
    let style = NSMutableParagraphStyle::new();
    style.setLineSpacing(3.);
    style.setTextBlocks(&NSArray::from_retained_slice(&[place, block]));
    style
}
