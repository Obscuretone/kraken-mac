use super::*;
use crate::transcript::ImageSource;
use objc2_foundation::NSRunLoop;
use std::ptr::NonNull;
use window_inline_images::{preview_image, read_source};

define_class!(
    #[unsafe(super(NSClipView))]
    #[thread_kind = MainThreadOnly]
    struct CenteredImageClip;

    impl CenteredImageClip {
        #[unsafe(method(constrainBoundsRect:))]
        fn constrain(&self, proposed: NSRect) -> NSRect {
            let mut bounds: NSRect = unsafe { msg_send![super(self), constrainBoundsRect: proposed] };
            if let Some(document) = self.documentView() {
                let frame = document.frame();
                if frame.size.width < bounds.size.width {
                    bounds.origin.x = frame.origin.x + (frame.size.width - bounds.size.width) / 2.;
                }
                if frame.size.height < bounds.size.height {
                    bounds.origin.y = frame.origin.y + (frame.size.height - bounds.size.height) / 2.;
                }
            }
            bounds
        }
    }
);

pub(super) struct ImagePreview {
    pub(super) window: Retained<NSWindow>,
    scroll: Retained<NSScrollView>,
    image_size: NSSize,
    name: Retained<NSString>,
    data: Retained<NSData>,
}

impl ImagePreview {
    pub(super) fn new(
        controller: &Controller,
        parent: &NSWindow,
        name: String,
        bytes: Vec<u8>,
    ) -> Option<Self> {
        let image = preview_image(&bytes)?;
        let image_size = image.size();
        let mtm = controller.mtm();
        let available = parent.contentView()?.bounds().size;
        let width = (available.width - 72.).min(980.);
        let image_height = (width - 60.) * image_size.height / image_size.width;
        let height = (image_height + 123.)
            .max(370.)
            .min(available.height - 56.)
            .min(730.);
        let frame = rect(0., 0., width, height);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Image Preview"));
        window.setAppearance(Some(&parent.effectiveAppearance()));
        let body = NSView::initWithFrame(NSView::alloc(mtm), frame);
        window.setContentView(Some(&body));
        panel(mtm, frame, &NSColor::windowBackgroundColor(), 0., &body);
        let heading = label(mtm, &name, rect(20., height - 37., width - 40., 23.), &body);
        heading.setFont(Some(&semibold(15.)));
        heading.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        heading.setTextColor(Some(&NSColor::labelColor()));

        let viewport = rect(20., 57., width - 40., height - 103.);
        panel(
            mtm,
            viewport,
            &NSColor::underPageBackgroundColor(),
            0.,
            &body,
        );
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), viewport);
        let clip: Retained<CenteredImageClip> = unsafe {
            msg_send![CenteredImageClip::alloc(mtm), initWithFrame: scroll.contentView().frame()]
        };
        clip.setDrawsBackground(false);
        scroll.setContentView(&clip);
        scroll.setDrawsBackground(false);
        scroll.setHasHorizontalScroller(true);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setAllowsMagnification(true);
        scroll.setMinMagnification(0.05);
        scroll.setMaxMagnification(4.);
        let picture = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            rect(0., 0., image_size.width, image_size.height),
        );
        picture.setImage(Some(&image));
        picture.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        picture.setAccessibilityLabel(Some(&NSString::from_str(&name)));
        scroll.setDocumentView(Some(&picture));
        body.addSubview(&scroll);

        for (title, help, x, width, tag) in [
            ("−", "Zoom out", 16., 38., -1),
            ("Fit", "Fit image to the preview", 56., 54., 0),
            ("100%", "Show image at actual size", 112., 66., 2),
            ("+", "Zoom in", 180., 38., 1),
        ] {
            let control = button(
                mtm,
                title,
                rect(x, 14., width, 30.),
                controller,
                sel!(zoomTranscriptImage:),
                &body,
            );
            control.setTag(tag);
            control.setToolTip(Some(&NSString::from_str(help)));
            control.setAccessibilityLabel(Some(&NSString::from_str(help)));
        }
        let save = button(
            mtm,
            "Save As…",
            rect(width - 195., 14., 107., 30.),
            controller,
            sel!(saveTranscriptImage:),
            &body,
        );
        save.setKeyEquivalent(&NSString::from_str("s"));
        save.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
        );
        let done = button(
            mtm,
            "Done",
            rect(width - 86., 14., 70., 30.),
            controller,
            sel!(closeTranscriptImage:),
            &body,
        );
        done.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        done.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());

        let preview = Self {
            window,
            scroll,
            image_size,
            name: NSString::from_str(&name),
            data: NSData::with_bytes(&bytes),
        };
        preview.zoom(0);
        Some(preview)
    }

    pub(super) fn zoom(&self, action: isize) {
        let clip = self.scroll.contentView();
        let bounds = clip.bounds();
        let middle = bounds.mid();
        let center = NSPoint::new(self.image_size.width / 2., self.image_size.height / 2.);
        let current = self.scroll.magnification();
        let (scale, focus) = match action {
            -1 => (current / 1.25, middle),
            1 => (current * 1.25, middle),
            2 => (1., center),
            _ => {
                let size = clip.frame().size;
                let fit = ((size.width - 20.) / self.image_size.width)
                    .min((size.height - 20.) / self.image_size.height);
                (fit, center)
            }
        };
        self.scroll.setMagnification_centeredAtPoint(
            scale.clamp(
                self.scroll.minMagnification(),
                self.scroll.maxMagnification(),
            ),
            focus,
        );
    }

    pub(super) fn export_data(&self) -> (Retained<NSString>, Retained<NSData>) {
        (self.name.clone(), self.data.clone())
    }

    pub(super) fn verify_snapshot(&self, workspace: &Path, source: &ImageSource) {
        let (name, bytes) = read_source(workspace, None, source).expect("fixture image");
        let (export_name, export_bytes) = self.export_data();
        assert_eq!(export_name.to_string(), name);
        assert_eq!(export_bytes, NSData::with_bytes(&bytes));
        let directory =
            std::env::temp_dir().join(format!("kraken-image-save-{}", std::process::id()));
        std::fs::create_dir(&directory).expect("isolated save folder");
        let output = directory.join(&name);
        let url = NSURL::fileURLWithPath(&NSString::from_str(&output.to_string_lossy()));
        window_file_preview::write_copy(&export_bytes, &url).expect("write fixture image");
        assert_eq!(std::fs::read(&output).expect("saved image"), bytes);
        std::fs::remove_file(output).expect("remove fixture export");
        std::fs::remove_dir(directory).expect("remove fixture folder");
        let fit = self.scroll.magnification();
        self.zoom(1);
        assert!(self.scroll.magnification() > fit);
        self.zoom(-1);
        assert!((self.scroll.magnification() - fit).abs() < 0.01);
        self.zoom(2);
        assert_eq!(self.scroll.magnification(), 1.);
        self.zoom(0);
        eprintln!(
            "Verified preview at {}×{}, Fit at {:.0}%, zoom controls and original Save As bytes",
            self.image_size.width,
            self.image_size.height,
            self.scroll.magnification() * 100.
        );
    }
}

pub(super) fn verify_save_panel_for_snapshot(
    window: &NSWindow,
    workspace: &Path,
    source: &ImageSource,
) {
    let (name, _) = read_source(workspace, None, source).expect("fixture image");
    let app = NSApplication::sharedApplication(window.mtm());
    let complete = block2::RcBlock::new(move |_: NonNull<NSTimer>| {
        let panel = app
            .modalWindow()
            .and_then(|window| window.downcast::<NSSavePanel>().ok())
            .expect("Save As opened the native save panel");
        assert_eq!(panel.nameFieldStringValue().to_string(), name);
        unsafe { panel.cancel(None) };
    });
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(0.5, false, &complete) };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode) };
    let save = window
        .contentView()
        .expect("image preview contents")
        .subviews()
        .iter()
        .filter_map(|view| view.downcast::<NSButton>().ok())
        .find(|button| button.title().to_string() == "Save As…")
        .expect("image preview Save As button");
    // The Save As button is wired to the live Controller for this sheet.
    unsafe { save.performClick(None) };
    timer.invalidate();
    eprintln!("Verified native Save As panel, original file name and cancellation");
}
