use super::*;
use crate::workspace_file::WorkspacePreview;
use objc2_foundation::{NSData, NSDataWritingOptions};

pub(super) struct FilePreviewWindow {
    pub(super) window: Retained<NSWindow>,
    preview: WorkspacePreview,
}

impl FilePreviewWindow {
    pub(super) fn open(controller: &Controller, preview: WorkspacePreview, demo: bool) -> Self {
        let mtm = controller.mtm();
        let frame = rect(0., 0., 760., 420.);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Workspace File Preview"));
        window.setMinSize(NSSize::new(485., 250.));
        window.setDelegate(Some(ProtocolObject::from_ref(controller)));
        if demo {
            let appearance = NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua });
            window.setAppearance(appearance.as_deref());
        }
        let body = NSView::initWithFrame(NSView::alloc(mtm), frame);
        window.setContentView(Some(&body));
        let top = NSAutoresizingMaskOptions::ViewMinYMargin;
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        let background = panel(mtm, frame, &NSColor::windowBackgroundColor(), 0., &body);
        background.setAutoresizingMask(width | height);
        let heading = label(
            mtm,
            &preview.path.to_string_lossy(),
            rect(22., 380., 585., 26.),
            &body,
        );
        heading.setFont(Some(&semibold(18.)));
        heading.setLineBreakMode(NSLineBreakMode::ByTruncatingHead);
        heading.setAutoresizingMask(top | width);
        let range = preview.line_range();
        let mut detail = match (preview.line, range) {
            (Some(line), Some(_)) => format!("Line {line}"),
            (Some(line), None) => format!("Line {line} is outside the preview"),
            _ => "UTF-8 text".into(),
        };
        if preview.truncated {
            detail.push_str("  ·  Preview limited to 80 KiB");
        }
        let subtitle = label(mtm, &detail, rect(22., 353., 585., 21.), &body);
        subtitle.setTextColor(Some(&NSColor::secondaryLabelColor()));
        subtitle.setAutoresizingMask(top | width);
        let save = button(
            mtm,
            "Save Copy…",
            rect(620., 377., 118., 30.),
            controller,
            sel!(saveWorkspaceCopy:),
            &body,
        );
        save.setAutoresizingMask(top | NSAutoresizingMaskOptions::ViewMinXMargin);
        save.setEnabled(!preview.truncated);
        if preview.truncated {
            save.setToolTip(Some(&NSString::from_str(
                "Save Copy is available for complete previews.",
            )));
        }
        let font = NSFont::monospacedSystemFontOfSize_weight(13., unsafe { NSFontWeightRegular });
        let scroll = scroll_preview(mtm, &preview.text, 716., 321., &font);
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setFrameOrigin(NSPoint::new(22., 19.));
        scroll.setAutoresizingMask(width | height);
        body.addSubview(&scroll);
        window.center();
        window.makeKeyAndOrderFront(None);
        if let Some(view) = scroll
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
        {
            view.setSelectable(true);
            view.setAutoresizingMask(width);
            window.makeFirstResponder(Some(&view));
            if let Some((offset, size)) = range {
                let selection = NSRange::new(offset, size);
                view.setSelectedRange(selection);
                view.scrollRangeToVisible(selection);
            }
        }
        Self { window, preview }
    }

    pub(super) fn export_data(&self) -> Option<(Retained<NSString>, Retained<NSData>)> {
        if self.preview.truncated {
            return None;
        }
        let name = NSString::from_str(&self.preview.path.file_name()?.to_string_lossy());
        Some((name, NSData::with_bytes(self.preview.text.as_bytes())))
    }

    pub(super) fn verify_owner_snapshot(&self, copy: &Path) {
        let content = self.window.contentView().expect("file preview content");
        let view = content.subviews().iter().find_map(|child| {
            let scroll = child.clone().downcast::<NSScrollView>().ok()?;
            scroll.documentView()?.downcast::<NSTextView>().ok()
        }).expect("file preview text");
        let range = NSTextInputClient::selectedRange(&*view);
        assert_eq!(view.string().substringWithRange(range).to_string(), "Review this line 🦀");
        assert_eq!(self.preview.line, Some(6));
        let (name, data) = self.export_data().expect("complete file preview");
        assert_eq!(name.to_string(), "review-notes.md");
        let url = NSURL::fileURLWithPath(&NSString::from_str(&copy.to_string_lossy()));
        write_copy(&data, &url).expect("export fixture copy");
        assert_eq!(std::fs::read(copy).unwrap(), self.preview.text.as_bytes());
        eprintln!("Verified line 6 selection and exact Save Copy bytes in the owner-attached window");
    }
}

pub(super) fn save_copy(mtm: MainThreadMarker, name: &NSString, data: &NSData) {
    save_as(mtm, name, data, "Save Copy");
}

pub(super) fn save_as(mtm: MainThreadMarker, name: &NSString, data: &NSData, prompt: &str) {
    let panel = NSSavePanel::savePanel(mtm);
    panel.setNameFieldStringValue(name);
    panel.setPrompt(Some(&NSString::from_str(prompt)));
    panel.setCanCreateDirectories(true);
    if panel.runModal() != NSModalResponseOK {
        return;
    }
    if let Some(destination) = panel.URL()
        && let Err(error) = write_copy(data, &destination)
    {
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("Couldn’t save the copy"));
        alert.setInformativeText(&error.localizedDescription());
        alert.runModal();
    }
}

pub(super) fn write_copy(
    data: &NSData,
    destination: &NSURL,
) -> Result<(), Retained<objc2_foundation::NSError>> {
    data.writeToURL_options_error(destination, NSDataWritingOptions::Atomic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_the_preview_bytes_to_the_selected_file() {
        let workspace =
            std::env::temp_dir().join(format!("codex-preview-export-{}", std::process::id()));
        std::fs::create_dir(&workspace).unwrap();
        let path = workspace.join("Review copy.txt");
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let source = "🦀 Review\r\nSecond line\n".as_bytes();
        write_copy(&NSData::with_bytes(source), &url).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), source);
        let missing = workspace.join("missing/copy.txt");
        let url = NSURL::fileURLWithPath(&NSString::from_str(&missing.to_string_lossy()));
        assert!(write_copy(&NSData::with_bytes(source), &url).is_err());
        std::fs::remove_dir_all(workspace).unwrap();
    }
}
