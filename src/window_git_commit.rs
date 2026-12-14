use super::*;
use crate::git_view::{COMMIT_MESSAGE_LIMIT, CommitPreview};

pub(super) struct CommitPane {
    pub(super) view: Retained<NSView>,
    pub(super) message: Retained<NSTextView>,
    pub(super) preview: Option<CommitPreview>,
    destination: Retained<NSTextField>,
    summary: Retained<NSTextView>,
    status: Retained<NSTextField>,
    back: Retained<NSButton>,
    refresh: Retained<NSButton>,
    submit: Retained<NSButton>,
}

impl CommitPane {
    pub(super) fn new(controller: &Controller, frame: NSRect, parent: &NSView) -> Self {
        let mtm = controller.mtm();
        let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let right = NSAutoresizingMaskOptions::ViewMinXMargin;
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        view.setAutoresizingMask(width | height);
        let fill = panel(mtm, frame, &NSColor::textBackgroundColor(), 0., &view);
        fill.setAutoresizingMask(width | height);

        let destination = label(mtm, "", rect(30., 535., 640., 18.), &view);
        destination.setFont(Some(&semibold(12.)));
        destination.setTextColor(Some(&NSColor::secondaryLabelColor()));
        destination.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        destination.setAutoresizingMask(top | width);
        let title = label(mtm, "Create Commit", rect(28., 491., 480., 38.), &view);
        title.setFont(Some(&semibold(27.)));
        title.setAutoresizingMask(top);
        let back = button(
            mtm,
            "Back to Changes",
            rect(719., 493., 155., 31.),
            controller,
            sel!(closeGitCommit:),
            &view,
        );
        back.setAutoresizingMask(top | right);
        let heading = label(
            mtm,
            "Staged changes in this repository",
            rect(30., 447., 470., 23.),
            &view,
        );
        heading.setFont(Some(&semibold(15.)));
        heading.setAutoresizingMask(top | width);
        let refresh = button(
            mtm,
            "Refresh Staged Changes",
            rect(681., 441., 192., 31.),
            controller,
            sel!(prepareGitCommit:),
            &view,
        );
        refresh.setAutoresizingMask(top | right);
        let summary_view = scroll_preview(mtm, "", 844., 217., &diff_font());
        summary_view.setFrameOrigin(NSPoint::new(28., 213.));
        summary_view.setAutoresizingMask(width | height);
        summary_view.setBorderType(NSBorderType::BezelBorder);
        summary_view.setAutohidesScrollers(true);
        let summary = summary_view
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
            .expect("commit preview uses a text view");
        summary.setAccessibilityLabel(Some(&NSString::from_str("Staged changes summary")));
        summary.setTextContainerInset(NSSize::new(12., 11.));
        summary.setAutoresizingMask(width);
        view.addSubview(&summary_view);

        let message_label = label(mtm, "Commit message", rect(30., 178., 355., 21.), &view);
        message_label.setFont(Some(&semibold(15.)));
        let message_view = scroll_preview(mtm, "", 844., 101., &NSFont::systemFontOfSize(14.));
        message_view.setFrameOrigin(NSPoint::new(28., 67.));
        message_view.setAutoresizingMask(width);
        message_view.setBorderType(NSBorderType::BezelBorder);
        message_view.setAutohidesScrollers(true);
        let message = message_view
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
            .expect("commit message uses a text view");
        message.setRichText(false);
        message.setEditable(true);
        message.setAutoresizingMask(width);
        message.setAccessibilityLabel(Some(&NSString::from_str("Commit message")));
        message.setTextContainerInset(NSSize::new(12., 10.));
        view.addSubview(&message_view);
        let status = label(mtm, "", rect(30., 25., 676., 23.), &view);
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        status.setAutoresizingMask(width);
        let submit = button(
            mtm,
            "Create Commit",
            rect(730., 19., 142., 33.),
            controller,
            sel!(createGitCommit:),
            &view,
        );
        submit.setAutoresizingMask(right);
        view.setHidden(true);
        parent.addSubview(&view);
        Self {
            view,
            message,
            preview: None,
            destination,
            summary,
            status,
            back,
            refresh,
            submit,
        }
    }

    pub(super) fn show_preview(&mut self, preview: CommitPreview) {
        let repository = preview
            .root
            .file_name()
            .unwrap_or(preview.root.as_os_str())
            .to_string_lossy();
        let destination = format!("{repository} · {}", preview.branch_label);
        self.destination
            .setStringValue(&NSString::from_str(&destination));
        self.destination
            .setToolTip(Some(&NSString::from_str(&preview.root.to_string_lossy())));
        self.summary
            .setString(&NSString::from_str(&preview.summary));
        self.summary.scrollRangeToVisible(NSRange::new(0, 0));
        self.preview = Some(preview);
        self.show_status("Git will use the repository’s commit hooks and signing settings.");
    }

    pub(super) fn draft(&self) -> Option<String> {
        let message = self.message.string().to_string();
        let message = message.trim();
        if message.is_empty() || message.len() > COMMIT_MESSAGE_LIMIT || message.contains('\0') {
            self.show_status("Enter a commit message up to 16 KiB.");
            return None;
        }
        Some(message.to_owned())
    }

    pub(super) fn set_busy(&self, busy: bool) {
        self.back.setEnabled(!busy);
        self.refresh.setEnabled(!busy);
        self.submit.setEnabled(!busy && self.preview.is_some());
        self.message.setEditable(!busy);
    }

    pub(super) fn show_status(&self, status: &str) {
        let status = NSString::from_str(status);
        self.status.setStringValue(&status);
        self.status.setToolTip(Some(&status));
    }
}
