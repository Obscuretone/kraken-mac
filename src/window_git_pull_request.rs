use super::*;
use crate::git_view::PullRequestPreview;

pub(super) struct PullRequestPane {
    pub(super) view: Retained<NSView>,
    repository: Retained<NSTextField>,
    base: Retained<NSPopUpButton>,
    sections: Retained<NSSegmentedControl>,
    details: Retained<NSTextView>,
    status: Retained<NSTextField>,
    back: Retained<NSButton>,
    refresh: Retained<NSButton>,
    copy: Retained<NSButton>,
    open: Retained<NSButton>,
    preview: Option<PullRequestPreview>,
}

impl PullRequestPane {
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

        let repository = label(mtm, "", rect(30., 535., 640., 18.), &view);
        repository.setFont(Some(&semibold(12.)));
        repository.setTextColor(Some(&NSColor::secondaryLabelColor()));
        repository.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        repository.setAutoresizingMask(top | width);
        let title = label(
            mtm,
            "Prepare Pull Request",
            rect(28., 491., 477., 38.),
            &view,
        );
        title.setFont(Some(&semibold(27.)));
        title.setAutoresizingMask(top);
        let back = button(
            mtm,
            "Back to Changes",
            rect(719., 493., 155., 31.),
            controller,
            sel!(closeGitPullRequest:),
            &view,
        );
        back.setAutoresizingMask(top | right);

        let base_label = label(mtm, "Base branch", rect(30., 451., 111., 21.), &view);
        base_label.setFont(Some(&semibold(13.)));
        base_label.setAutoresizingMask(top);
        let base = popup(
            mtm,
            &[],
            rect(141., 443., 594., 31.),
            controller,
            sel!(selectGitPullRequestBase:),
            &view,
        );
        base.setAccessibilityLabel(Some(&NSString::from_str("Pull request base branch")));
        base.setAutoresizingMask(top | width);
        let refresh = button(
            mtm,
            "Refresh",
            rect(738., 443., 136., 31.),
            controller,
            sel!(refreshGitPullRequest:),
            &view,
        );
        refresh.setAutoresizingMask(top | right);
        refresh.setToolTip(Some(&NSString::from_str(
            "Refresh the comparison from local Git refs.",
        )));

        let sections = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(mtm),
            rect(27., 400., 298., 30.),
        );
        sections.setSegmentCount(3);
        sections.setSegmentDistribution(NSSegmentDistribution::FillEqually);
        for (index, title) in ["Commits", "Files", "Draft"].iter().enumerate() {
            sections.setLabel_forSegment(&NSString::from_str(title), index as isize);
        }
        sections.setSelectedSegment(0);
        sections.setAccessibilityLabel(Some(&NSString::from_str("Comparison view")));
        sections.setAutoresizingMask(top);
        unsafe {
            sections.setTarget(Some(controller));
            sections.setAction(Some(sel!(selectGitPullRequestSection:)));
        }
        view.addSubview(&sections);
        let scroll = scroll_preview(mtm, "", 844., 329., &diff_font());
        scroll.setFrameOrigin(NSPoint::new(28., 60.));
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setAutoresizingMask(width | height);
        scroll.setAutohidesScrollers(true);
        let details = scroll
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
            .expect("pull request comparison uses a text view");
        details.setAccessibilityLabel(Some(&NSString::from_str("Pull request comparison")));
        details.setTextContainerInset(NSSize::new(13., 11.));
        details.setAutoresizingMask(width);
        view.addSubview(&scroll);

        let status = label(mtm, "", rect(30., 25., 514., 22.), &view);
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        status.setAutoresizingMask(width);
        let copy = button(
            mtm,
            "Copy Draft",
            rect(555., 19., 127., 33.),
            controller,
            sel!(copyGitPullRequestDraft:),
            &view,
        );
        copy.setAutoresizingMask(right);
        let open = button(
            mtm,
            "Open on GitHub",
            rect(690., 19., 183., 33.),
            controller,
            sel!(openGitPullRequestLink:),
            &view,
        );
        open.setAutoresizingMask(right);
        open.setToolTip(Some(&NSString::from_str(
            "Review the selected branches in your browser.",
        )));
        view.setHidden(true);
        parent.addSubview(&view);
        Self {
            view,
            repository,
            base,
            sections,
            details,
            status,
            back,
            refresh,
            copy,
            open,
            preview: None,
        }
    }

    pub(super) fn clear(&mut self) {
        self.preview = None;
        self.repository.setStringValue(&NSString::from_str(""));
        self.base.removeAllItems();
        self.sections.setSelectedSegment(0);
        self.details.setString(&NSString::from_str(""));
    }

    pub(super) fn selected_base(&self) -> Option<String> {
        self.base
            .titleOfSelectedItem()
            .map(|title| title.to_string())
    }

    pub(super) fn set_busy(&self, busy: bool) {
        self.back.setEnabled(!busy);
        self.refresh.setEnabled(!busy);
        self.base.setEnabled(!busy && self.base.numberOfItems() > 0);
        self.sections.setEnabled(!busy && self.preview.is_some());
        self.copy.setEnabled(
            !busy
                && self
                    .preview
                    .as_ref()
                    .is_some_and(|preview| !preview.draft.is_empty()),
        );
        self.open.setEnabled(
            !busy
                && self
                    .preview
                    .as_ref()
                    .is_some_and(|preview| preview.url.is_some()),
        );
    }

    pub(super) fn show_result(&mut self, result: Result<PullRequestPreview, String>) {
        match result {
            Ok(preview) => {
                self.repository.setStringValue(&NSString::from_str(&format!(
                    "{} · {}",
                    preview.repository, preview.head,
                )));
                self.base.removeAllItems();
                for branch in &preview.bases {
                    self.base.addItemWithTitle(&NSString::from_str(branch));
                }
                self.base
                    .selectItemWithTitle(&NSString::from_str(&preview.base));
                self.set_status(&preview.status);
                self.preview = Some(preview);
                self.show_section();
            }
            Err(error) => {
                self.preview = None;
                self.details.setString(&NSString::from_str(&error));
                self.set_status(&error);
            }
        }
        self.set_busy(false);
    }

    pub(super) fn show_section(&self) {
        let Some(preview) = &self.preview else {
            return;
        };
        let text = match self.sections.selectedSegment() {
            1 => &preview.files,
            2 if !preview.draft.is_empty() => &preview.draft,
            2 => "A draft will be available when there are commits to compare.",
            _ => &preview.commits,
        };
        self.details.setString(&NSString::from_str(text));
        self.details.scrollRangeToVisible(NSRange::new(0, 0));
    }

    pub(super) fn show_files_for_snapshot(&self) {
        self.sections.setSelectedSegment(1);
        self.show_section();
    }

    pub(super) fn set_status(&self, text: &str) {
        let text = NSString::from_str(text);
        self.status.setStringValue(&text);
        self.status.setToolTip(Some(&text));
    }

    pub(super) fn copy_draft(&self) {
        let Some(preview) = self
            .preview
            .as_ref()
            .filter(|preview| !preview.draft.is_empty() && self.copy.isEnabled())
        else {
            return;
        };
        let clipboard = NSPasteboard::generalPasteboard();
        clipboard.clearContents();
        let copied = clipboard.setString_forType(&NSString::from_str(&preview.draft), unsafe {
            NSPasteboardTypeString
        });
        self.set_status(if copied {
            "Draft copied. Paste the title and description on GitHub."
        } else {
            "Could not copy the draft."
        });
    }

    pub(super) fn compare_confirmation(&self) -> Option<(Retained<NSAlert>, Retained<NSURL>)> {
        let target = self
            .preview
            .as_ref()
            .filter(|_| self.open.isEnabled())
            .and_then(|preview| preview.url.as_deref())?;
        let url = NSURL::URLWithString(&NSString::from_str(target))?;
        let alert = NSAlert::new(self.view.mtm());
        alert.setMessageText(&NSString::from_str("Open the GitHub comparison?"));
        alert.setInformativeText(&NSString::from_str(target));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.addButtonWithTitle(&NSString::from_str("Open GitHub"));
        Some((alert, url))
    }

    pub(super) fn open_compare(&self) {
        let Some((alert, url)) = self.compare_confirmation() else {
            return;
        };
        if alert.runModal() == NSAlertSecondButtonReturn
            && !NSWorkspace::sharedWorkspace().openURL(&url)
        {
            self.set_status("Could not open the GitHub comparison.");
        }
    }
}
