use super::*;
use crate::git_view::{ReviewLine, ReviewScope};

const NOTE_LIMIT: usize = 4096;

pub(super) struct FeedbackPane {
    pub(super) view: Retained<NSView>,
    pub(super) message: Retained<NSTextView>,
    path: Retained<NSTextField>,
    target: Retained<NSTextField>,
    location: Retained<NSPopUpButton>,
    location_value: Retained<NSTextField>,
    excerpt: Retained<NSTextView>,
    status: Retained<NSTextField>,
    lines: Option<FeedbackLines>,
}

pub(super) struct FeedbackLines {
    pub(super) path: String,
    pub(super) scope: ReviewScope,
    pub(super) lines: Vec<ReviewLine>,
}

impl FeedbackPane {
    pub(super) fn new(controller: &Controller, frame: NSRect, parent: &NSView) -> Self {
        let mtm = controller.mtm();
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let right = NSAutoresizingMaskOptions::ViewMinXMargin;
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
        view.setAutoresizingMask(width | height);
        panel(mtm, frame, &NSColor::textBackgroundColor(), 0., &view)
            .setAutoresizingMask(width | height);

        let target = label(mtm, "", rect(30., 535., 638., 18.), &view);
        target.setFont(Some(&semibold(12.)));
        target.setTextColor(Some(&NSColor::secondaryLabelColor()));
        target.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        target.setAutoresizingMask(top | width);
        let title = label(mtm, "Review Comment", rect(28., 491., 480., 38.), &view);
        title.setFont(Some(&semibold(27.)));
        title.setAutoresizingMask(top);
        button(
            mtm,
            "Cancel",
            rect(777., 493., 96., 31.),
            controller,
            sel!(closeGitFeedback:),
            &view,
        )
        .setAutoresizingMask(top | right);

        let path = label(mtm, "", rect(30., 444., 590., 21.), &view);
        path.setFont(Some(&semibold(14.)));
        path.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        path.setAutoresizingMask(top | width);
        let location = popup(
            mtm,
            &[],
            rect(628., 439., 245., 30.),
            controller,
            sel!(selectGitFeedbackLine:),
            &view,
        );
        location.setAccessibilityLabel(Some(&NSString::from_str("Diff line location")));
        location.setAutoresizingMask(top | right);
        let location_value = label(mtm, "", rect(628., 444., 241., 21.), &view);
        location_value.setAlignment(NSTextAlignment::Right);
        location_value.setTextColor(Some(&NSColor::secondaryLabelColor()));
        location_value.setAutoresizingMask(top | right);
        let extract = scroll_preview(mtm, "", 844., 66., &diff_font());
        extract.setFrameOrigin(NSPoint::new(28., 361.));
        extract.setAutoresizingMask(top | width);
        extract.setBorderType(NSBorderType::BezelBorder);
        extract.setAutohidesScrollers(true);
        let excerpt = feedback_text_view(&extract, "Selected code line");
        excerpt.setTextContainerInset(NSSize::new(12., 10.));
        view.addSubview(&extract);

        let heading = label(mtm, "Comment", rect(30., 319., 300., 21.), &view);
        heading.setFont(Some(&semibold(15.)));
        heading.setAutoresizingMask(top);
        let edit = scroll_preview(mtm, "", 844., 237., &NSFont::systemFontOfSize(14.));
        edit.setFrameOrigin(NSPoint::new(28., 69.));
        edit.setAutoresizingMask(width | height);
        edit.setBorderType(NSBorderType::BezelBorder);
        edit.setAutohidesScrollers(true);
        let message = feedback_text_view(&edit, "Review comment");
        message.setTextContainerInset(NSSize::new(12., 10.));
        message.setEditable(true);
        message.setRichText(false);
        view.addSubview(&edit);

        let status = label(
            mtm,
            "Review the comment in chat before sending.",
            rect(30., 25., 652., 23.),
            &view,
        );
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        status.setAutoresizingMask(width);
        button(
            mtm,
            "Add to Chat Draft",
            rect(690., 19., 183., 33.),
            controller,
            sel!(addGitFeedbackToDraft:),
            &view,
        )
        .setAutoresizingMask(right);

        view.setHidden(true);
        parent.addSubview(&view);
        Self {
            view,
            message,
            path,
            target,
            location,
            location_value,
            excerpt,
            status,
            lines: None,
        }
    }

    pub(super) fn show(&mut self, context: FeedbackLines, target: &str) {
        self.target
            .setStringValue(&NSString::from_str(&format!("Chat draft · {target}")));
        self.path.setStringValue(&NSString::from_str(&context.path));
        self.path
            .setToolTip(Some(&NSString::from_str(&context.path)));
        self.location.removeAllItems();
        for line in &context.lines {
            self.location
                .addItemWithTitle(&NSString::from_str(&line.label(context.scope)));
        }
        self.location.selectItemAtIndex(0);
        let choose_side = context.lines.len() > 1;
        self.location.setHidden(!choose_side);
        self.location_value.setHidden(choose_side);
        self.location_value
            .setStringValue(&NSString::from_str(&context.lines[0].label(context.scope)));
        self.lines = Some(context);
        self.message.setString(&NSString::from_str(""));
        self.status("Review the comment in chat before sending.");
        self.show_excerpt();
        self.view.setHidden(false);
    }

    pub(super) fn close(&mut self) {
        self.view.setHidden(true);
        self.lines = None;
        self.message.setString(&NSString::from_str(""));
    }

    fn selected_line(&self) -> Option<(&FeedbackLines, &ReviewLine)> {
        let context = self.lines.as_ref()?;
        let index = usize::try_from(self.location.indexOfSelectedItem()).ok()?;
        Some((context, context.lines.get(index)?))
    }

    pub(super) fn show_excerpt(&self) {
        if let Some((_, line)) = self.selected_line() {
            let text = if line.excerpt.trim().is_empty() {
                "Blank line"
            } else {
                &line.excerpt
            };
            self.excerpt.setString(&NSString::from_str(text));
        }
    }

    pub(super) fn append_to(&self, draft: &str) -> Result<String, &'static str> {
        let Some((context, line)) = self.selected_line() else {
            return Err("Select a diff line before adding a comment.");
        };
        append_note(draft, context, line, &self.message.string().to_string())
    }

    pub(super) fn status(&self, message: &str) {
        let message = NSString::from_str(message);
        self.status.setStringValue(&message);
        self.status.setToolTip(Some(&message));
    }
}

fn feedback_text_view(scroll: &NSScrollView, name: &str) -> Retained<NSTextView> {
    let text = scroll
        .documentView()
        .and_then(|view| view.downcast::<NSTextView>().ok())
        .expect("review comment uses a text view");
    text.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    text.setAccessibilityLabel(Some(&NSString::from_str(name)));
    text
}

fn append_note(
    draft: &str,
    context: &FeedbackLines,
    line: &ReviewLine,
    message: &str,
) -> Result<String, &'static str> {
    let message = message.trim();
    if message.is_empty() || message.len() > NOTE_LIMIT || message.contains('\0') {
        return Err("Enter a review comment up to 4 KiB.");
    }
    let label = line.label(context.scope);
    let prefix = if draft.is_empty() { "" } else { "\n\n" };
    let note = format!(
        "{prefix}Review feedback on {} · {label}\n{message}\n> {}",
        context.path, line.excerpt
    );
    if draft.len().saturating_add(note.len()) > INPUT_LIMIT {
        return Err("This comment would put the chat draft over 256 KiB.");
    }
    let mut combined = draft.to_owned();
    combined.push_str(&note);
    Ok(combined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_view::ReviewSide;

    #[test]
    fn appends_unsent_review_feedback_without_replacing_the_existing_draft() {
        let context = FeedbackLines {
            path: "src/iter[1].rs".into(),
            scope: ReviewScope::Staged,
            lines: Vec::new(),
        };
        let line = ReviewLine {
            side: ReviewSide::Before,
            number: 17,
            excerpt: "    emit(旧);".into(),
        };
        let combined = append_note(
            "Keep this existing draft.",
            &context,
            &line,
            "Check this call.",
        )
        .unwrap();
        assert_eq!(
            combined,
            "Keep this existing draft.\n\nReview feedback on src/iter[1].rs · HEAD line 17\nCheck this call.\n>     emit(旧);"
        );
        assert!(
            append_note(
                &"x".repeat(INPUT_LIMIT),
                &context,
                &line,
                "Check this call."
            )
            .is_err()
        );
        assert!(append_note("", &context, &line, "   ").is_err());
    }
}
