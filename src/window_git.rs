use super::*;
use crate::git_view::{
    CommitAction, CommitUpdate, DiffLineKind, IndexUpdate, PullRequestPreview, PullRequestQuery,
    ReviewFile, ReviewHunk, ReviewQuery, ReviewScope, ReviewSnapshot, unified_review_lines,
};
#[path = "window_git_commit.rs"]
mod commit;
use commit::CommitPane;
#[path = "window_git_feedback.rs"]
mod feedback;
use feedback::{FeedbackLines, FeedbackPane};
#[path = "window_git_pull_request.rs"]
mod pull_request;
use pull_request::PullRequestPane;
#[path = "window_git_split.rs"]
mod split;
use split::SplitDiff;

pub(super) fn worktree_picker(
    mtm: MainThreadMarker,
    worktrees: &[Worktree],
) -> (Retained<NSAlert>, Retained<NSPopUpButton>) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Switch Git Worktree"));
    alert.setInformativeText(&NSString::from_str("Each checkout keeps its own chats and drafts."));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(0., 0., 520., 28.),
        false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str("Git worktree")));
    for worktree in worktrees {
        let branch = worktree.branch.as_deref().unwrap_or("Detached HEAD");
        let folder = worktree.folder.to_string_lossy().escape_debug().to_string();
        picker.addItemWithTitle(&NSString::from_str(&format!("{branch} · {folder}")));
    }
    alert.setAccessoryView(Some(&picker));
    alert.addButtonWithTitle(&NSString::from_str("Open Worktree"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    (alert, picker)
}

#[derive(Clone)]
struct DraftTarget {
    chat: u64,
    thread: Option<String>,
}

impl From<&ChatState> for DraftTarget {
    fn from(tab: &ChatState) -> Self {
        Self {
            chat: tab.id,
            thread: tab.thread.clone(),
        }
    }
}

pub(super) struct GitReviewWindow {
    pub(super) window: Retained<NSWindow>,
    workspace: PathBuf,
    remote: bool,
    online: bool,
    reviewed: Option<String>,
    draft_target: DraftTarget,
    body: Retained<NSView>,
    commit: CommitPane,
    feedback: FeedbackPane,
    feedback_button: Retained<NSButton>,
    pull_request: PullRequestPane,
    pull_request_button: Retained<NSButton>,
    commit_button: Retained<NSButton>,
    commit_notice: Option<String>,
    scope: Retained<NSSegmentedControl>,
    layout: Retained<NSSegmentedControl>,
    files: Retained<NSPopUpButton>,
    previous: Retained<NSButton>,
    next: Retained<NSButton>,
    refresh: Retained<NSButton>,
    update_index: Retained<NSButton>,
    hunk_picker: Retained<NSPopUpButton>,
    update_hunk: Retained<NSButton>,
    path: Retained<NSTextField>,
    totals: Retained<NSTextField>,
    status: Retained<NSTextField>,
    patch: Retained<NSTextView>,
    unified: Retained<NSScrollView>,
    split: SplitDiff,
    source: String,
    hunks: Vec<ReviewHunk>,
    entries: Vec<ReviewFile>,
}

impl GitReviewWindow {
    fn new(
        controller: &Controller,
        workspace: PathBuf,
        project: &str,
        remote: bool,
        demo: bool,
        draft_target: DraftTarget,
    ) -> Self {
        let mtm = controller.mtm();
        let frame = rect(0., 0., 900., 574.);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(&if remote {
            format!("Git Changes · {project}")
        } else {
            "Git Changes".into()
        }));
        window.setMinSize(NSSize::new(710., 435.));
        window.setDelegate(Some(ProtocolObject::from_ref(controller)));
        if demo {
            window.setAppearance(NSApplication::sharedApplication(mtm).appearance().as_deref());
        }
        let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
        window.setContentView(Some(&root));
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let right = NSAutoresizingMaskOptions::ViewMinXMargin;
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
        view.setAutoresizingMask(width | height);
        root.addSubview(&view);
        let background = panel(mtm, frame, &NSColor::textBackgroundColor(), 0., &view);
        background.setAutoresizingMask(width | height);

        let project_label = label(mtm, project, rect(30., 535., 580., 18.), &view);
        project_label.setFont(Some(&semibold(12.)));
        project_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        project_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        project_label.setAutoresizingMask(top | width);
        let title = label(mtm, "Git Changes", rect(28., 491., 480., 38.), &view);
        title.setFont(Some(&semibold(27.)));
        title.setAutoresizingMask(top);
        let commit_button = button(
            mtm,
            "Commit…",
            rect(748., 493., 125., 31.),
            controller,
            sel!(prepareGitCommit:),
            &view,
        );
        commit_button.setAutoresizingMask(top | right);
        let pull_request_button = button(
            mtm,
            "Pull Request…",
            rect(600., 493., 142., 31.),
            controller,
            sel!(prepareGitPullRequest:),
            &view,
        );
        pull_request_button.setAutoresizingMask(top | right);
        commit_button.setHidden(remote);
        pull_request_button.setHidden(remote);
        let scope = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(mtm),
            rect(27., 443., 230., 30.),
        );
        scope.setSegmentCount(2);
        scope.setSegmentDistribution(NSSegmentDistribution::FillEqually);
        scope.setLabel_forSegment(&NSString::from_str("Unstaged"), 0);
        scope.setLabel_forSegment(&NSString::from_str("Staged"), 1);
        scope.setAccessibilityLabel(Some(&NSString::from_str("Change scope")));
        scope.setAutoresizingMask(top);
        // The window sends these selectors to the same main-thread controller as the chat.
        unsafe {
            scope.setTarget(Some(controller));
            scope.setAction(Some(sel!(gitReviewScope:)));
        }
        view.addSubview(&scope);
        let layout = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(mtm),
            rect(267., 443., 182., 30.),
        );
        layout.setSegmentCount(2);
        layout.setSegmentDistribution(NSSegmentDistribution::FillEqually);
        layout.setLabel_forSegment(&NSString::from_str("Unified"), 0);
        layout.setLabel_forSegment(&NSString::from_str("Split"), 1);
        layout.setSelectedSegment(0);
        layout.setAccessibilityLabel(Some(&NSString::from_str("Diff layout")));
        layout.setAutoresizingMask(top);
        unsafe {
            layout.setTarget(Some(controller));
            layout.setAction(Some(sel!(gitReviewLayout:)));
        }
        view.addSubview(&layout);

        let refresh = button(
            mtm,
            "Refresh",
            rect(649., 442., 94., 31.),
            controller,
            sel!(refreshGitReview:),
            &view,
        );
        refresh.setAutoresizingMask(top | right);
        let update_index = button(
            mtm,
            "Stage File",
            rect(748., 442., 125., 31.),
            controller,
            sel!(updateGitReviewIndex:),
            &view,
        );
        update_index.setAutoresizingMask(top | right);
        let files = popup(
            mtm,
            &[],
            rect(27., 393., 665., 31.),
            controller,
            sel!(selectGitReviewFile:),
            &view,
        );
        files.setAccessibilityLabel(Some(&NSString::from_str("Changed files")));
        files.setAutoresizingMask(top | width);
        let previous = button(
            mtm,
            "Previous",
            rect(700., 393., 84., 31.),
            controller,
            sel!(stepGitReviewFile:),
            &view,
        );
        previous.setAutoresizingMask(top | right);
        previous.setTag(-1);
        let next = button(
            mtm,
            "Next",
            rect(789., 393., 84., 31.),
            controller,
            sel!(stepGitReviewFile:),
            &view,
        );
        next.setAutoresizingMask(top | right);
        next.setTag(1);
        let path = label(mtm, "", rect(30., 350., 181., 20.), &view);
        path.setFont(Some(&semibold(13.)));
        path.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        path.setAutoresizingMask(top);
        let hunk_picker = popup(
            mtm,
            &[],
            rect(214., 345., 379., 30.),
            controller,
            sel!(selectGitReviewHunk:),
            &view,
        );
        hunk_picker.setAccessibilityLabel(Some(&NSString::from_str("Diff hunk")));
        hunk_picker.setAutoresizingMask(top | width);
        let update_hunk = button(
            mtm,
            "Stage Hunk",
            rect(600., 345., 128., 30.),
            controller,
            sel!(updateGitReviewHunk:),
            &view,
        );
        update_hunk.setAutoresizingMask(top | right);
        hunk_picker.setHidden(true);
        update_hunk.setHidden(true);
        let totals = label(mtm, "", rect(727., 350., 142., 20.), &view);
        totals.setTextColor(Some(&NSColor::secondaryLabelColor()));
        totals.setAlignment(NSTextAlignment::Right);
        totals.setAutoresizingMask(top | right);

        let scroll = scroll_preview(mtm, "", 844., 285., &diff_font());
        scroll.setFrameOrigin(NSPoint::new(28., 54.));
        scroll.setAutoresizingMask(width | height);
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setAutohidesScrollers(true);
        let patch = scroll
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
            .expect("Git diff preview uses a text view");
        patch.setSelectable(true);
        patch.setTextContainerInset(NSSize::new(13., 12.));
        patch.setAutoresizingMask(width);
        patch.setAccessibilityLabel(Some(&NSString::from_str("Unified diff")));
        view.addSubview(&scroll);
        let split = SplitDiff::new(mtm, scroll.frame(), &view);
        let status = label(mtm, "", rect(30., 20., 680., 18.), &view);
        status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        status.setAutoresizingMask(width);
        let feedback_button = button(
            mtm,
            "Comment…",
            rect(724., 15., 149., 31.),
            controller,
            sel!(openGitFeedback:),
            &view,
        );
        feedback_button.setAutoresizingMask(right);
        feedback_button.setToolTip(Some(&NSString::from_str(
            "Select a line in the diff, then add a review comment.",
        )));
        let commit = CommitPane::new(controller, frame, &root);
        let feedback = FeedbackPane::new(controller, frame, &root);
        let pull_request = PullRequestPane::new(controller, frame, &root);
        window.setContentSize(NSSize::new(1060., frame.size.height));
        window.center();
        Self {
            window,
            workspace,
            remote,
            online: true,
            reviewed: None,
            draft_target,
            body: view,
            commit,
            feedback,
            feedback_button,
            pull_request,
            pull_request_button,
            commit_button,
            commit_notice: None,
            scope,
            layout,
            files,
            previous,
            next,
            refresh,
            update_index,
            hunk_picker,
            update_hunk,
            path,
            totals,
            status,
            patch,
            unified: scroll,
            split,
            source: String::new(),
            hunks: Vec::new(),
            entries: Vec::new(),
        }
    }

    fn select_scope(&mut self, scope: ReviewScope) {
        self.reviewed = None;
        self.scope
            .setSelectedSegment(isize::from(scope == ReviewScope::Staged));
        self.entries.clear();
        self.files.removeAllItems();
        self.files
            .addItemWithTitle(&NSString::from_str("Reading changes…"));
        self.path.setStringValue(&NSString::from_str(""));
        self.totals.setStringValue(&NSString::from_str(""));
        self.show_patch(String::new(), Vec::new());
    }

    fn selected_index(&self) -> Option<usize> {
        usize::try_from(self.files.indexOfSelectedItem())
            .ok()
            .filter(|index| *index < self.entries.len())
    }

    fn current_scope(&self) -> ReviewScope {
        if self.scope.selectedSegment() == 1 {
            ReviewScope::Staged
        } else {
            ReviewScope::Unstaged
        }
    }

    fn query(&self, update_index: Option<IndexUpdate>) -> ReviewQuery {
        ReviewQuery {
            workspace: self.workspace.clone(),
            scope: self.current_scope(),
            selected: self
                .selected_index()
                .map(|index| self.entries[index].path.clone()),
            update_index,
            reviewed: self.reviewed.clone(),
        }
    }

    fn selected_hunk(&self) -> Option<(usize, &ReviewHunk)> {
        let index = usize::try_from(self.hunk_picker.indexOfSelectedItem()).ok()?;
        Some((index, self.hunks.get(index)?))
    }

    fn selected_update(&self, hunk: bool) -> Option<IndexUpdate> {
        if !hunk {
            return self.update_index.isEnabled().then_some(IndexUpdate::File);
        }
        let (index, _) = self.selected_hunk().filter(|_| self.update_hunk.isEnabled())?;
        Some(IndexUpdate::Hunk { index, preview: self.source.clone() })
    }

    fn set_busy(&self, busy: bool) {
        let busy = busy || !self.online;
        self.commit.set_busy(busy);
        self.commit_button.setEnabled(!busy);
        self.pull_request.set_busy(busy);
        self.pull_request_button.setEnabled(!busy);
        let index = self.selected_index();
        self.feedback_button.setEnabled(
            !busy && index.is_some() && self.source.lines().any(|line| line.starts_with("@@ ")),
        );
        self.scope.setEnabled(!busy);
        self.files.setEnabled(!busy && index.is_some());
        self.previous
            .setEnabled(!busy && index.is_some_and(|index| index > 0));
        self.next
            .setEnabled(!busy && index.is_some_and(|index| index + 1 < self.entries.len()));
        self.refresh.setEnabled(!busy);
        let can_update = !busy && (!self.remote || self.reviewed.is_some());
        self.update_index.setEnabled(can_update && index.is_some());
        self.hunk_picker.setEnabled(!busy && !self.hunks.is_empty());
        self.update_hunk
            .setEnabled(can_update && self.selected_hunk().is_some());
        let (file_title, hunk_title) = if self.current_scope() == ReviewScope::Staged {
            ("Unstage File", "Unstage Hunk")
        } else {
            ("Stage File", "Stage Hunk")
        };
        self.update_index.setTitle(&NSString::from_str(file_title));
        self.update_hunk.setTitle(&NSString::from_str(hunk_title));
    }

    fn show_result(&mut self, result: Result<ReviewSnapshot, String>) {
        match result {
            Ok(snapshot) => self.show_snapshot(snapshot),
            Err(error) => {
                self.reviewed = None;
                let error = match self.commit_notice.take() {
                    Some(notice) => format!("{notice} Refresh failed. {error}"),
                    None => error,
                };
                let path = self
                    .selected_index()
                    .map_or("Diff", |index| &self.entries[index].path);
                self.path.setStringValue(&NSString::from_str(path));
                self.totals.setStringValue(&NSString::from_str(""));
                self.show_patch("Diff unavailable. Refresh to try again.".into(), Vec::new());
                self.status.setStringValue(&NSString::from_str(&error));
                self.status.setToolTip(Some(&NSString::from_str(&error)));
                if self.entries.is_empty() {
                    self.files.removeAllItems();
                    self.files
                        .addItemWithTitle(&NSString::from_str("Changes unavailable"));
                }
            }
        }
        self.set_busy(false);
    }

    fn show_snapshot(&mut self, snapshot: ReviewSnapshot) {
        self.reviewed = snapshot.reviewed;
        self.entries = snapshot.files;
        self.files.removeAllItems();
        for file in &self.entries {
            self.files.addItemWithTitle(&NSString::from_str(&format!(
                "{}   {}",
                file.status, file.path
            )));
        }
        let selected = snapshot.selected.is_some_and(|index| self.entries.get(index).is_some());
        if let Some(index) = snapshot.selected {
            self.files.selectItemAtIndex(index as isize);
        } else {
            self.files
                .addItemWithTitle(&NSString::from_str("No changed files"));
        }
        let comparison = if !selected {
            "Diff"
        } else if self.scope.selectedSegment() == 1 {
            "HEAD → index"
        } else {
            "Index → working tree"
        };
        self.path.setStringValue(&NSString::from_str(comparison));
        let patch = if selected {
            snapshot.patch
        } else {
            "There are no changes in this view.".into()
        };
        self.show_patch(patch, snapshot.hunks);
        let mut status = if self.entries.len() == 1 {
            "1 changed file".to_owned()
        } else {
            format!("{} changed files", self.entries.len())
        };
        if snapshot.list_limited {
            status.push_str(" · File list limited");
        }
        if self.remote && selected && self.reviewed.is_none() {
            status.push_str(" · Index actions unavailable for this preview");
        }
        if let Some(update) = snapshot.index_update {
            status = format!("{update}  {status}");
        }
        if let Some(notice) = self.commit_notice.take() {
            status = format!("{notice}  {status}");
        }
        self.status.setStringValue(&NSString::from_str(&status));
        self.status.setToolTip(Some(&NSString::from_str(&status)));
    }

    fn show_patch(&mut self, source: String, hunks: Vec<ReviewHunk>) {
        let (text, additions, deletions) = styled_patch(&source, dark_appearance(&self.patch));
        self.source = source;
        self.hunks = hunks;
        self.hunk_picker.removeAllItems();
        for (index, hunk) in self.hunks.iter().enumerate() {
            let ranges = hunk
                .header
                .split("@@")
                .nth(1)
                .unwrap_or(&hunk.header)
                .trim();
            self.hunk_picker
                .addItemWithTitle(&NSString::from_str(&format!(
                    "Hunk {} · {ranges}",
                    index + 1
                )));
        }
        self.hunk_picker.setHidden(self.hunks.is_empty());
        self.update_hunk.setHidden(self.hunks.is_empty());
        if let Some(storage) = unsafe { self.patch.textStorage() } {
            storage.setAttributedString(&text);
        }
        self.patch.setSelectedRange(NSRange::new(0, 0));
        self.patch.scrollRangeToVisible(NSRange::new(0, 0));
        self.totals
            .setStringValue(&NSString::from_str(&if additions + deletions > 0 {
                format!("+{additions}  −{deletions}")
            } else {
                String::new()
            }));
        self.show_layout();
    }

    fn show_layout(&self) {
        let split = self.layout.selectedSegment() == 1;
        self.unified.setHidden(split);
        self.split.scroll.setHidden(!split);
        if split {
            self.split.show_patch(&self.source);
        }
    }

    fn jump_to_hunk(&self) {
        let Some((_, hunk)) = self.selected_hunk() else {
            return;
        };
        if self.layout.selectedSegment() == 1 {
            if self.split.show_hunk(&hunk.header) {
                return;
            }
            self.layout.setSelectedSegment(0);
            self.show_layout();
        }
        let offset = self.source[..hunk.offset].encode_utf16().count();
        self.patch
            .scrollRangeToVisible(NSRange::new(offset, hunk.header.encode_utf16().count()));
    }

    fn close_commit(&mut self) {
        self.commit.preview = None;
        self.commit.view.setHidden(true);
        self.body.setHidden(false);
    }

    fn close_pull_request(&mut self) {
        self.pull_request.clear();
        self.pull_request.view.setHidden(true);
        self.body.setHidden(false);
    }

    fn feedback_lines(&self) -> Option<FeedbackLines> {
        let path = self.entries.get(self.selected_index()?)?.path.clone();
        let lines = if self.layout.selectedSegment() == 1 {
            self.split.selected_lines()
        } else {
            unified_review_lines(
                &self.source,
                NSTextInputClient::selectedRange(&*self.patch).location,
            )
        };
        (!lines.is_empty()).then_some(FeedbackLines {
            path,
            scope: self.current_scope(),
            lines,
        })
    }

    fn close_feedback(&mut self) {
        self.feedback.close();
        self.body.setHidden(false);
    }

    fn feedback_notice(&self, notice: &str) {
        let notice = NSString::from_str(notice);
        self.status.setStringValue(&notice);
        self.status.setToolTip(Some(&notice));
    }
}

fn diff_font() -> Retained<NSFont> {
    NSFont::monospacedSystemFontOfSize_weight(12.5, unsafe { NSFontWeightRegular })
}

/// The chat a review comment goes to: the one on screen, or a parked one.
fn originating_chat<'a>(
    current: &'a mut ChatState,
    parked: &'a mut HashMap<ChatKey, ChatState>,
    target: &DraftTarget,
    workspace: &Path,
) -> Option<(&'a mut ChatState, bool)> {
    let matches = |chat: &ChatState| {
        chat.id == target.chat && chat.thread == target.thread && chat.workspace == workspace
    };
    if matches(current) {
        return Some((current, true));
    }
    parked
        .get_mut(&(workspace.to_owned(), target.thread.clone()))
        .filter(|chat| matches(chat))
        .map(|chat| (chat, false))
}

fn dark_appearance(view: &NSView) -> bool {
    view.effectiveAppearance()
        .name()
        .to_string()
        .contains("Dark")
}

fn diff_color(kind: DiffLineKind, dark: bool) -> Retained<NSColor> {
    match (kind, dark) {
        (DiffLineKind::Context, _) => NSColor::labelColor(),
        (DiffLineKind::Addition, true) => rgb(0x6dd9a2),
        (DiffLineKind::Addition, false) => rgb(0x167047),
        (DiffLineKind::Deletion, true) => rgb(0xff988f),
        (DiffLineKind::Deletion, false) => rgb(0xb83228),
        (DiffLineKind::Heading, true) => rgb(0x75cce0),
        (DiffLineKind::Heading, false) => rgb(0x176d85),
    }
}

fn styled_patch(patch: &str, dark: bool) -> (Retained<NSMutableAttributedString>, usize, usize) {
    let source = NSString::from_str(patch);
    let text =
        NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &source);
    let full = NSRange::new(0, source.length());
    // These AppKit attribute keys apply to UTF-16 ranges.
    unsafe {
        text.addAttribute_value_range(NSFontAttributeName, &diff_font(), full);
        text.addAttribute_value_range(NSForegroundColorAttributeName, &NSColor::labelColor(), full);
    }
    let mut offset = 0;
    let mut in_hunk = false;
    let mut additions = 0;
    let mut deletions = 0;
    let heading = diff_color(DiffLineKind::Heading, dark);
    let addition = diff_color(DiffLineKind::Addition, dark);
    let deletion = diff_color(DiffLineKind::Deletion, dark);
    let metadata = NSColor::secondaryLabelColor();
    for line in patch.split_inclusive('\n') {
        let range = NSRange::new(offset, line.encode_utf16().count());
        offset += range.length;
        let color = if line.starts_with("@@") {
            in_hunk = true;
            Some(&heading)
        } else if in_hunk && line.starts_with('+') {
            additions += 1;
            Some(&addition)
        } else if in_hunk && line.starts_with('-') {
            deletions += 1;
            Some(&deletion)
        } else if !in_hunk {
            Some(&metadata)
        } else {
            None
        };
        if let Some(color) = color {
            unsafe { text.addAttribute_value_range(NSForegroundColorAttributeName, color, range) };
        }
    }
    (text, additions, deletions)
}

impl Controller {
    pub(super) fn approve_git_update(&self, hunk: bool) {
        let (query, confirmation) = {
            let state = self.ivars().0.borrow();
            let Some(state) = state.as_ref().filter(|state| !state.git_review_pending) else { return };
            let Some(review) = state.git_review.as_ref() else { return };
            let Some(update) = review.selected_update(hunk) else { return };
            let query = review.query(Some(update));
            let confirmation = state.inspection_only().then(|| review.git_update_alert(self.mtm(), &query));
            (query, confirmation)
        };
        if let Some(alert) = confirmation && alert.runModal() != NSAlertSecondButtonReturn {
            return;
        }
        self.update(|state| state.request_git_query(query));
    }
}

impl GitReviewWindow {
    fn git_update_alert(&self, mtm: MainThreadMarker, query: &ReviewQuery) -> Retained<NSAlert> {
        let stage = query.scope == ReviewScope::Unstaged;
        let (message, apply) = if stage {
            ("Approve Staging on the Remote Owner", "Stage Reviewed Change")
        } else {
            ("Approve Unstaging on the Remote Owner", "Unstage Reviewed Change")
        };
        let selection = match query.update_index.as_ref() {
            Some(IndexUpdate::Hunk { index, .. }) => self.hunks.get(*index).map_or("", |hunk| &hunk.header),
            _ => "Entire file",
        };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(message));
        let detail = format!(
            "{}\n{}\n{}\n{}",
            self.window.title(),
            query.workspace.display(),
            query.selected.as_deref().unwrap_or_default(),
            selection,
        );
        alert.setInformativeText(&NSString::from_str(&detail));
        let diff = terminal_preview(mtm, &self.source, None, 620., 290.);
        alert.setAccessoryView(Some(&diff));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.addButtonWithTitle(&NSString::from_str(apply));
        alert
    }
}

impl State {
    #[cfg(debug_assertions)]
    pub(super) fn verify_paired_git_snapshot(&self, screenshot: &Path) {
        assert!(self.demo);
        let review = self.git_review.as_ref().expect("remote Git review window");
        assert!(review.window.title().to_string().contains("fixture-owner"));
        assert!(review.source.contains("REMOTE-OWNER-GIT-DIFF"));
        assert!(!review.source.contains("LOCAL-MAC-GIT-DIFF"));
        assert!(review.reviewed.is_some() && review.update_index.isEnabled());
        assert!(review.commit_button.isHidden() && review.pull_request_button.isHidden());
        if self.inspection_only() {
            assert!(!self.views.send.isEnabled() && !self.views.terminal_button.isEnabled());
            assert!(!self.views.new.isEnabled() && !self.views.account_button.isEnabled());
            assert!(self.views.project_name.stringValue().to_string().contains("Inspection"));
            let mtm = MainThreadMarker::new().expect("main thread");
            let query = review.query(Some(IndexUpdate::File));
            let alert = review.git_update_alert(mtm, &query);
            alert.layout();
            let window = alert.window();
            window.makeKeyAndOrderFront(None);
            assert!(capture(&window, &screenshot.with_extension("approval.png")));
            window.orderOut(None);
        }
    }

    pub(super) fn owner_git_connection_changed(&mut self, online: bool) {
        let Some(review) = self.git_review.as_mut().filter(|review| review.remote) else { return };
        review.online = online;
        review.reviewed = None;
        self.git_review_pending = false;
        let message = if online { "Refresh to verify this review on the remote owner." } else { "Remote workspace disconnected." };
        review.status.setStringValue(&NSString::from_str(message));
        review.set_busy(false);
    }

    pub(super) fn prepare_worktree_chat(&mut self) {
        if !self.can_send() || self.streaming() || !self.queue.is_empty() {
            self.notice("Finish current and queued work before continuing a chat in the primary checkout.");
            return;
        }
        let Some(thread) = self.chat.thread.as_ref().filter(|thread| !claude_store::is_thread(thread)) else {
            self.notice("Open a saved Codex chat to continue it in the primary checkout.");
            return;
        };
        self.waiting = self.request(Action::PrepareWorktreeChat {
            thread: thread.clone(), workspace: self.projects.current().to_owned(),
        }, "Finding the primary checkout…");
    }

    pub(super) fn worktree_chat_matches(&self, handoff: &WorktreeChat) -> bool {
        self.projects.current() == handoff.workspace
            && self.chat.thread.as_deref() == Some(handoff.thread.as_str())
            && self.can_send() && !self.streaming() && self.queue.is_empty()
    }

    pub(super) fn continue_worktree_chat(&mut self, handoff: WorktreeChat) {
        if self.worktree_chat_matches(&handoff) {
            self.waiting = self.request(Action::ContinueWorktreeChat(handoff), "Continuing chat in the primary checkout…");
        }
    }

    pub(super) fn open_worktree_continuation(&mut self, handoff: WorktreeChat, thread: ThreadSummary) {
        if !self.worktree_chat_matches(&handoff) {
            self.notice("The continuation is available in the primary checkout.");
            return;
        }
        let draft = self.editor_prompt();
        let options = self.turn_options();
        let workspace = handoff.destination;
        self.open_key((workspace.clone(), Some(thread.id.clone())), || {
            let mut chat = ChatState::blank(workspace);
            chat.thread = Some(thread.id);
            chat.title = thread.title;
            chat.draft = draft;
            chat.options = options;
            chat
        });
    }

    pub(super) fn stage_worktree_changes(&mut self, transfer: WorktreeTransfer) {
        if self.connected && !self.waiting
            && self.projects.current().starts_with(transfer.source())
        {
            self.waiting = self.request(Action::ApplyWorktreeTransfer(transfer), "Staging worktree changes…");
        }
    }

    pub(super) fn open_listed_worktree(&mut self, workspace: &Path, worktree: &Worktree) {
        if !self.connected || self.waiting || self.projects.current() != workspace {
            return;
        }
        if worktree.folder.canonicalize().ok().as_deref() != Some(worktree.folder.as_path())
            || !worktree.folder.join(".git").exists()
        {
            self.notice("That worktree is no longer available. Refresh the worktree list.");
            return;
        }
        self.switch_project(&worktree.folder);
    }

    pub(super) fn open_git_review(&mut self, controller: &Controller, scope: ReviewScope) {
        if self.projects.remote_host().is_some() && !self.connected {
            return;
        }
        if self.git_review_pending
            || self
                .git_review
                .as_ref()
                .is_some_and(|review| !review.feedback.view.isHidden())
        {
            if let Some(review) = &self.git_review {
                review.window.makeKeyAndOrderFront(None);
            }
            return;
        }
        let workspace = self.projects.current().to_owned();
        let draft_target = DraftTarget::from(&self.chat);
        if self
            .git_review
            .as_ref()
            .is_some_and(|review| review.workspace != workspace)
        {
            // Order out the old view without re-entering the window-close delegate.
            if let Some(old) = self.git_review.take() {
                old.window.orderOut(None);
            }
        }
        let review = self.git_review.get_or_insert_with(|| {
            let project = self.views.project_name.stringValue().to_string();
            GitReviewWindow::new(
                controller,
                workspace,
                &project,
                self.projects.remote_host().is_some(),
                self.demo,
                draft_target.clone(),
            )
        });
        review.draft_target = draft_target;
        review.close_commit();
        review.close_pull_request();
        review.select_scope(scope);
        if self.snapshot_git_review
            && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").is_ok_and(|value| value == "git-split")
        {
            review.layout.setSelectedSegment(1);
            review.show_layout();
        }
        review.window.makeKeyAndOrderFront(None);
        self.request_git_review(None);
    }

    pub(super) fn request_git_review(&mut self, update_index: Option<IndexUpdate>) {
        let Some(review) = self.git_review.as_ref() else { return };
        let query = review.query(update_index);
        self.request_git_query(query);
    }

    fn request_git_query(&mut self, query: ReviewQuery) {
        if self.git_review_pending || query.workspace != self.projects.current() {
            return;
        }
        let Some(review) = self.git_review.as_mut() else {
            return;
        };
        if !review.online || (review.remote && query.update_index.is_some() &&
            (query.reviewed.is_none() || query.reviewed != review.reviewed))
        {
            return;
        }
        let status = if query.update_index.is_some() {
            "Updating the Git index…"
        } else {
            "Reading changes…"
        };
        let action = Action::GitReview(query);
        let result = self
            .engine
            .as_ref()
            .ok_or("App Server disconnected.")
            .and_then(|engine| engine.send(action));
        match result {
            Ok(()) => {
                self.git_review_pending = true;
                review.set_busy(true);
                review.status.setStringValue(&NSString::from_str(status));
            }
            Err(error) => review.show_result(Err(error.into())),
        }
    }

    pub(super) fn git_review_result(&mut self, result: Result<ReviewSnapshot, String>) {
        self.git_review_pending = false;
        if let Some(review) = self.git_review.as_mut() {
            if !review.pull_request.view.isHidden() {
                if let Err(error) = result {
                    review.pull_request.show_result(Err(error));
                }
                review.set_busy(false);
            } else if !review.commit.view.isHidden() {
                if let Err(error) = result {
                    review.commit.show_status(&error);
                }
                review.set_busy(false);
            } else {
                review.show_result(result);
            }
        }
    }

    pub(super) fn git_review_blocked(&mut self, message: &str) {
        self.git_review_pending = false;
        if let Some(review) = self.git_review.as_mut() {
            let message = NSString::from_str(message);
            review.set_busy(false);
            review.status.setStringValue(&message);
            review.status.setToolTip(Some(&message));
        }
    }

    pub(super) fn git_review_scope_changed(&mut self) {
        if self.git_review_pending {
            return;
        }
        if let Some(review) = self.git_review.as_mut() {
            review.select_scope(review.current_scope());
        }
        self.request_git_review(None);
    }

    pub(super) fn step_git_review_file(&mut self, direction: isize) {
        if self.git_review_pending {
            return;
        }
        let Some(review) = self.git_review.as_ref() else {
            return;
        };
        let Some(index) = review
            .selected_index()
            .and_then(|index| index.checked_add_signed(direction))
        else {
            return;
        };
        if index < review.entries.len() {
            review.files.selectItemAtIndex(index as isize);
            self.request_git_review(None);
        }
    }

    pub(super) fn git_review_layout_changed(&self) {
        if let Some(review) = &self.git_review {
            review.show_layout();
            review.jump_to_hunk();
        }
    }

    pub(super) fn select_git_hunk(&self) {
        if let Some(review) = &self.git_review {
            review.jump_to_hunk();
        }
    }

    pub(super) fn prepare_git_commit(&mut self) {
        let Some(review) = self.git_review.as_ref().filter(|review| !review.remote) else {
            return;
        };
        self.request_git_commit(
            CommitAction::Prepare(review.workspace.clone()),
            "Reading the staged snapshot…",
        );
    }

    pub(super) fn create_git_commit(&mut self) {
        let Some(review) = self
            .git_review
            .as_ref()
            .filter(|review| !review.commit.view.isHidden())
        else {
            return;
        };
        let (Some(preview), Some(message)) = (review.commit.preview.clone(), review.commit.draft())
        else {
            return;
        };
        self.request_git_commit(
            CommitAction::Create { preview, message },
            "Creating the local commit…",
        );
    }

    pub(super) fn close_git_commit(&mut self) {
        if let Some(review) = self
            .git_review
            .as_mut()
            .filter(|_| !self.git_review_pending)
        {
            review.close_commit();
            review
                .window
                .makeFirstResponder(Some(&review.commit_button));
        }
    }

    fn request_git_commit(&mut self, action: CommitAction, status: &str) {
        if self.git_review_pending {
            return;
        }
        let Some(review) = self.git_review.as_mut() else {
            return;
        };
        let result = self
            .engine
            .as_ref()
            .ok_or("App Server disconnected.")
            .and_then(|engine| engine.send(Action::GitCommit(action)));
        let status = match result {
            Ok(()) => {
                self.git_review_pending = true;
                review.set_busy(true);
                status
            }
            Err(error) => error,
        };
        if review.commit.view.isHidden() {
            review.status.setStringValue(&NSString::from_str(status));
        } else {
            review.commit.show_status(status);
        }
    }

    pub(super) fn git_commit_result(&mut self, update: CommitUpdate) {
        self.git_review_pending = false;
        let Some(review) = self.git_review.as_mut() else {
            return;
        };
        match update {
            CommitUpdate::Prepared(preview) => {
                review.commit.show_preview(preview);
                review.body.setHidden(true);
                review.commit.view.setHidden(false);
                if self.demo
                    && self.snapshot.is_some()
                    && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
                        .is_ok_and(|value| value == "git-commit")
                {
                    review.commit.message.setString(&NSString::from_str("Clarify checkout review status\n\nShow when staged changes are ready for review."));
                }
                review.set_busy(false);
                review
                    .window
                    .makeFirstResponder(Some(&review.commit.message));
            }
            CommitUpdate::Created(id) => {
                review.commit.message.setString(&NSString::from_str(""));
                review.close_commit();
                review.commit_notice = Some(format!("Commit {id} created."));
                review.select_scope(ReviewScope::Staged);
                self.request_git_review(None);
            }
            CommitUpdate::Failed(error) => {
                if review.commit.view.isHidden() {
                    review.status.setStringValue(&NSString::from_str(&error));
                    review.status.setToolTip(Some(&NSString::from_str(&error)));
                } else {
                    review.commit.preview = None;
                    review.commit.show_status(&error);
                }
                review.set_busy(false);
            }
        }
    }

    pub(super) fn open_git_feedback(&mut self) {
        let Some(review) = self
            .git_review
            .as_mut()
            .filter(|review| !self.git_review_pending && !review.body.isHidden())
        else {
            return;
        };
        let Some((chat, _)) = originating_chat(
            &mut self.chat,
            &mut self.parked,
            &review.draft_target,
            &review.workspace,
        ) else {
            review.feedback_notice("Reopen Git Changes from the chat you want to use.");
            return;
        };
        let title = chat.title.clone();
        let Some(lines) = review.feedback_lines() else {
            review.feedback_notice("Select a code line in the diff, then choose Comment.");
            return;
        };
        review.feedback.show(lines, &title);
        review.body.setHidden(true);
        review
            .window
            .makeFirstResponder(Some(&review.feedback.message));
    }

    pub(super) fn close_git_feedback(&mut self) {
        if let Some(review) = self
            .git_review
            .as_mut()
            .filter(|review| !review.feedback.view.isHidden())
        {
            review.close_feedback();
            review
                .window
                .makeFirstResponder(Some(&review.feedback_button));
        }
    }

    pub(super) fn select_git_feedback_line(&self) {
        if let Some(review) = self.git_review.as_ref() {
            review.feedback.show_excerpt();
        }
    }

    pub(super) fn add_git_feedback(&mut self) {
        let Some(review) = self
            .git_review
            .as_mut()
            .filter(|review| !review.feedback.view.isHidden())
        else {
            return;
        };
        let Some((tab, active)) = originating_chat(
            &mut self.chat,
            &mut self.parked,
            &review.draft_target,
            &review.workspace,
        ) else {
            review
                .feedback
                .status("The target chat changed or closed. Copy this comment before returning to the diff.");
            return;
        };
        let text = if active {
            self.views.input.string().to_string()
        } else {
            tab.draft.text.clone()
        };
        let draft = match review.feedback.append_to(&text) {
            Ok(draft) => draft,
            Err(error) => {
                review.feedback.status(error);
                return;
            }
        };
        let notice = format!("Review comment added to {} draft.", tab.title);
        tab.draft.text = draft;
        if active {
            self.views
                .input
                .setString(&NSString::from_str(&tab.draft.text));
            let offset = text.encode_utf16().count() + if text.is_empty() { 0 } else { 2 };
            self.views.input.setSelectedRange(NSRange::new(offset, 0));
            self.views
                .input
                .scrollRangeToVisible(NSRange::new(offset, 0));
        }
        review.close_feedback();
        review.feedback_notice(&notice);
        if active {
            self.show_scheduled(false);
            self.status(&notice);
            self.presentation_window().makeKeyAndOrderFront(None);
            self.views
                .window
                .makeFirstResponder(Some(&self.views.input));
        }
    }

    pub(super) fn preview_git_feedback(&mut self, draft: bool) {
        let Some(review) = self.git_review.as_ref() else {
            return;
        };
        if draft {
            let mut offset = 0;
            let mut hunk = false;
            for line in review.source.split_inclusive('\n') {
                hunk |= line.starts_with("@@ ");
                if hunk && line.starts_with('+') {
                    review.patch.setSelectedRange(NSRange::new(offset + 1, 0));
                    break;
                }
                offset += line.encode_utf16().count();
            }
        } else {
            review.layout.setSelectedSegment(1);
            review.show_layout();
            review.split.select_first_addition_for_snapshot();
        }
        self.open_git_feedback();
        if let Some(review) = self
            .git_review
            .as_ref()
            .filter(|review| !review.feedback.view.isHidden())
        {
            review.feedback.message.setString(&NSString::from_str(
                "Could we reuse the normalized branch name in the review summary, too?",
            ));
            if draft {
                self.add_git_feedback();
            }
        }
    }

    pub(super) fn open_git_pull_request(&mut self) {
        let Some(review) = self
            .git_review
            .as_mut()
            .filter(|review| !review.remote && !self.git_review_pending && !review.body.isHidden())
        else {
            return;
        };
        review.pull_request.clear();
        review.body.setHidden(true);
        review.pull_request.view.setHidden(false);
        self.refresh_git_pull_request();
    }

    pub(super) fn close_git_pull_request(&mut self) {
        if let Some(review) = self
            .git_review
            .as_mut()
            .filter(|review| !self.git_review_pending && !review.pull_request.view.isHidden())
        {
            review.close_pull_request();
            review
                .window
                .makeFirstResponder(Some(&review.pull_request_button));
        }
    }

    pub(super) fn refresh_git_pull_request(&mut self) {
        let Some(review) = self
            .git_review
            .as_mut()
            .filter(|review| !self.git_review_pending && !review.pull_request.view.isHidden())
        else {
            return;
        };
        let query = PullRequestQuery {
            workspace: review.workspace.clone(),
            base: review.pull_request.selected_base(),
        };
        let result = self
            .engine
            .as_ref()
            .ok_or("App Server disconnected.")
            .and_then(|engine| engine.send(Action::GitPullRequest(query)));
        match result {
            Ok(()) => {
                self.git_review_pending = true;
                review.set_busy(true);
                review
                    .pull_request
                    .set_status("Reading the branch comparison…");
            }
            Err(error) => review.pull_request.show_result(Err(error.into())),
        }
    }

    pub(super) fn git_pull_request_result(&mut self, result: Result<PullRequestPreview, String>) {
        self.git_review_pending = false;
        if let Some(review) = self.git_review.as_mut() {
            review.pull_request.show_result(result);
            if self.demo
                && self.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
                    .is_ok_and(|value| value == "git-pr-files")
            {
                review.pull_request.show_files_for_snapshot();
            }
            review.set_busy(false);
        }
    }

    pub(super) fn select_git_pull_request_section(&self) {
        if let Some(review) = &self.git_review {
            review.pull_request.show_section();
        }
    }

    pub(super) fn copy_git_pull_request(&self) {
        if let Some(review) = self
            .git_review
            .as_ref()
            .filter(|review| !review.pull_request.view.isHidden())
        {
            review.pull_request.copy_draft();
        }
    }

    pub(super) fn open_git_pull_request_link(&self) {
        if let Some(review) = self
            .git_review
            .as_ref()
            .filter(|review| !review.pull_request.view.isHidden())
        {
            review.pull_request.open_compare();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_feedback_follows_its_chat_on_screen_or_parked() {
        let project = PathBuf::from("/fixture/project");
        let other = PathBuf::from("/fixture/other");
        let mut current = ChatState::blank(project.clone());
        current.thread = Some("reviewed".into());
        let mut parked = HashMap::new();
        let target = DraftTarget::from(&current);
        let found = |current: &mut ChatState, parked: &mut HashMap<_, _>, folder: &Path| {
            originating_chat(current, parked, &target, folder).map(|(chat, active)| (chat.id, active))
        };
        let id = current.id;
        assert_eq!(found(&mut current, &mut parked, &project), Some((id, true)));
        assert_eq!(found(&mut current, &mut parked, &other), None);
        // Switching chats parks it; comments still reach its draft.
        let reviewed = std::mem::replace(&mut current, ChatState::blank(project.clone()));
        parked.insert(reviewed.key(), reviewed);
        assert_eq!(found(&mut current, &mut parked, &project), Some((id, false)));
        // A different conversation under the same key is not the target.
        parked.values_mut().for_each(|chat| chat.id = 0);
        assert_eq!(found(&mut current, &mut parked, &project), None);
    }
}
