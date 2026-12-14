//! The message editor. Files and images dropped or pasted on it become
//! attachments instead of text: AppKit's default would insert the file's path.

use super::*;
use crate::workspace_file::{is_image_path, read_image};
use objc2::Message;
use objc2::rc::Weak;
use objc2::runtime::Bool;
use objc2_foundation::NSArray;
use std::cell::Cell;

const IMAGE_TYPES: [(&str, &str); 5] = [
    ("public.png", "png"),
    ("public.jpeg", "jpg"),
    ("com.compuserve.gif", "gif"),
    ("org.webmproject.webp", "webp"),
    ("public.tiff", "png"),
];
const MESSAGE_PLACEHOLDER: &str = "Write a message…";

pub(super) struct ComposerLayout {
    pane: Retained<NSView>,
    transcript: Retained<NSView>,
    moved_views: Vec<Retained<NSView>>,
    wide_at: f64,
    wrapped: Cell<bool>,
}

impl ComposerLayout {
    pub(super) fn new(pane: &NSView, transcript: &NSView, moved_views: &[&NSView], wide_at: f64) -> Self {
        Self {
            pane: pane.retain(),
            transcript: transcript.retain(),
            moved_views: moved_views.iter().map(|view| (*view).retain()).collect(),
            wide_at,
            wrapped: Cell::new(false),
        }
    }

    pub(super) fn update(&self, width: f64) {
        // Below this width, the right-aligned approval button reaches the options.
        let wrapped = width < self.wide_at;
        if self.wrapped.replace(wrapped) == wrapped {
            return;
        }
        let offset = if wrapped { 32. } else { -32. };
        let mut pane = self.pane.frame();
        pane.size.height += offset;
        self.pane.setFrame(pane);
        for view in &self.moved_views {
            let mut origin = view.frame().origin;
            origin.y += offset;
            view.setFrameOrigin(origin);
        }
        let mut transcript = self.transcript.frame();
        transcript.origin.y += offset;
        transcript.size.height -= offset;
        self.transcript.setFrame(transcript);
    }
}

pub(super) struct AttachmentStrip {
    scroll: Retained<NSScrollView>,
    document: Retained<NSView>,
    controller: Weak<Controller>,
    files: RefCell<Vec<PathBuf>>,
}

impl AttachmentStrip {
    pub(super) fn view(&self) -> &NSView {
        &self.scroll
    }

    pub(super) fn new(
        mtm: MainThreadMarker,
        controller: &Retained<Controller>,
        parent: &NSView,
        frame: NSRect,
    ) -> Self {
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setDrawsBackground(false);
        scroll.setHasHorizontalScroller(true);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setAutohidesScrollers(true);
        scroll.setHidden(true);
        let document =
            NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 0., frame.size.height));
        scroll.setDocumentView(Some(&document));
        parent.addSubview(&scroll);
        Self {
            scroll,
            document,
            controller: Weak::from_retained(controller),
            files: RefCell::new(Vec::new()),
        }
    }

    pub(super) fn update(&self, files: &[PathBuf]) {
        const CHIP_WIDTH: f64 = 116.;
        const STEP: f64 = CHIP_WIDTH + 5.;
        let mut previous = self.files.borrow_mut();
        let Some(controller) = self.controller.load() else {
            return;
        };
        if previous.as_slice() == files {
            return;
        }
        let reveal_added = files.len() > previous.len() && files.starts_with(&previous);
        let clip = self.scroll.contentView();
        let old_x = clip.bounds().origin.x;
        let mtm = self.document.mtm();
        for view in self.document.subviews().iter() {
            view.removeFromSuperview();
        }
        let total_width = if files.is_empty() {
            0.
        } else {
            STEP * files.len() as f64 - 5.
        };
        self.document.setFrameSize(NSSize::new(total_width, 30.));
        for (index, file) in files.iter().enumerate() {
            let name = file
                .file_name()
                .unwrap_or(file.as_os_str())
                .to_string_lossy();
            let chip = panel(
                mtm,
                rect(STEP * index as f64, 2., CHIP_WIDTH, 26.),
                &NSColor::textBackgroundColor(),
                5.,
                &self.document,
            );
            chip.setBorderWidth(1.);
            chip.setBorderColor(&NSColor::separatorColor());
            chip.setContentViewMargins(NSSize::new(0., 0.));
            let content = chip.contentView().expect("attachment chip content");
            content.setToolTip(Some(&NSString::from_str(&name)));
            let preview =
                NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(4., 3., 23., 20.));
            let image = read_image(None, file)
                .ok()
                .and_then(|bytes| window_inline_images::thumbnail(&bytes, preview.frame().size))
                .or_else(|| {
                    let icon = if is_image_path(file) { "photo" } else { "doc" };
                    NSImage::imageWithSystemSymbolName_accessibilityDescription(
                        &NSString::from_str(icon),
                        None,
                    )
                });
            preview.setImage(image.as_deref());
            preview.setImageScaling(NSImageScaling::ScaleProportionallyDown);
            content.addSubview(&preview);
            let caption = label(mtm, &name, rect(30., 5., 63., 15.), &content);
            caption.setFont(Some(&NSFont::systemFontOfSize(11.)));
            caption.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            let remove = button(
                mtm,
                "",
                rect(94., 4., 17., 18.),
                &controller,
                sel!(removePromptAttachment:),
                &content,
            );
            remove.setBordered(false);
            remove.setTag(index as isize);
            symbol(
                &remove,
                "xmark",
                &format!("Remove {name}"),
                NSCellImagePosition::ImageOnly,
            );
            remove.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        }
        self.scroll.setHidden(files.is_empty());
        let end_x = (total_width - clip.bounds().size.width).max(0.);
        clip.scrollToPoint(NSPoint::new(
            if reveal_added {
                end_x
            } else {
                old_x.min(end_x)
            },
            0.,
        ));
        self.scroll.reflectScrolledClipView(&clip);
        previous.clear();
        previous.extend_from_slice(files);
    }
}

pub(super) struct ComposerInput {
    attachments: bool,
    sending_return: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSTextView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ComposerInput]
    pub(super) struct ComposerTextView;

    impl ComposerTextView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            let () = unsafe { msg_send![super(self), drawRect: dirty] };
            if !self.shows_placeholder() {
                return;
            }
            let Some(font) = self.font() else { return };
            let color = NSColor::secondaryLabelColor();
            let padding = unsafe { self.textContainer() }.map_or(0., |container| container.lineFragmentPadding());
            let mut origin = self.textContainerOrigin();
            origin.x += padding + 2.;
            let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
            let attributes = NSDictionary::from_slices(&keys, &[font.as_ref(), color.as_ref()]);
            unsafe { NSString::from_str(MESSAGE_PLACEHOLDER).drawAtPoint_withAttributes(origin, Some(&attributes)) };
        }

        #[unsafe(method(setString:))]
        fn set_string(&self, value: &NSString) {
            let () = unsafe { msg_send![super(self), setString: value] };
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(didChangeText))]
        fn did_change_text(&self) {
            let () = unsafe { msg_send![super(self), didChangeText] };
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let modifiers = event.modifierFlags();
            let native_shortcut = NSEventModifierFlags::Option | NSEventModifierFlags::Control
                | NSEventModifierFlags::Command | NSEventModifierFlags::Function;
            if !modifiers.intersects(native_shortcut)
                && event.charactersIgnoringModifiers().is_some_and(|key| {
                    matches!(key.to_string().as_str(), "\t" | "\u{19}")
                })
                && !NSTextInputClient::hasMarkedText(&**self)
                && let Some(window) = self.window()
            {
                if modifiers.contains(NSEventModifierFlags::Shift) {
                    window.selectPreviousKeyView(None);
                } else {
                    window.selectNextKeyView(None);
                }
                return;
            }
            let marked = NSTextInputClient::hasMarkedText(&**self);
            let sending_return = matches!(event.keyCode(), 36 | 76)
                && !modifiers.contains(NSEventModifierFlags::Shift) && !marked;
            // Text input services also call the newline action outside a Return key event.
            let previous = self.ivars().sending_return.replace(sending_return);
            unsafe { let (): () = msg_send![super(self), keyDown: event]; }
            self.ivars().sending_return.set(previous);
        }

        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if self.ivars().attachments && attachment_drag(sender) { return NSDragOperation::Copy; }
            unsafe { msg_send![super(self), draggingEntered: sender] }
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            if self.ivars().attachments && attachment_drag(sender) { return NSDragOperation::Copy; }
            unsafe { msg_send![super(self), draggingUpdated: sender] }
        }

        #[unsafe(method(prepareForDragOperation:))]
        fn prepare_drag(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Bool {
            if self.ivars().attachments && attachment_drag(sender) { return Bool::YES; }
            unsafe { msg_send![super(self), prepareForDragOperation: sender] }
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Bool {
            if self.attach(&sender.draggingPasteboard(), true) {
                return Bool::YES;
            }
            unsafe { msg_send![super(self), performDragOperation: sender] }
        }

        #[unsafe(method(paste:))]
        fn paste(&self, sender: Option<&AnyObject>) {
            if !self.attach(&NSPasteboard::generalPasteboard(), false) {
                let _: () = unsafe { msg_send![super(self), paste: sender] };
            }
        }
    }
);

impl ComposerTextView {
    pub(super) fn new(mtm: MainThreadMarker, frame: NSRect, attachments: bool) -> Retained<Self> {
        let view: Retained<Self> = unsafe {
            let allocated = Self::alloc(mtm).set_ivars(ComposerInput {
                attachments,
                sending_return: Cell::new(false),
            });
            msg_send![super(allocated), initWithFrame: frame]
        };
        view.setAccessibilityPlaceholderValue(Some(&NSString::from_str(MESSAGE_PLACEHOLDER)));
        if attachments {
            view.registerForDraggedTypes(&attachment_types());
        }
        view
    }

    pub(super) fn shows_placeholder(&self) -> bool {
        self.isEditable() && self.string().length() == 0 && !NSTextInputClient::hasMarkedText(&**self)
    }

    pub(super) fn is_sending_return(&self) -> bool {
        self.ivars().sending_return.get()
    }

    /// Hands the pasteboard's files to the controller (the editor's delegate).
    /// False when there is nothing to attach, so AppKit handles it as text.
    pub(super) fn attach(&self, pasteboard: &NSPasteboard, dragged: bool) -> bool {
        if !self.ivars().attachments {
            return false;
        }
        let files = pasteboard_attachments(pasteboard, dragged);
        if files.is_empty() {
            return false;
        }
        let Some(delegate) = self.delegate() else {
            return false;
        };
        let paths: Vec<Retained<NSString>> = files
            .iter()
            .filter_map(|file| file.to_str().map(NSString::from_str))
            .collect();
        let paths = NSArray::from_retained_slice(&paths);
        let target: &AnyObject = delegate.as_ref();
        let _: () = unsafe { msg_send![target, attachDroppedFiles: &*paths] };
        true
    }
}

fn attachment_types() -> Retained<NSArray<NSString>> {
    let mut types: Vec<_> = IMAGE_TYPES
        .iter()
        .map(|(kind, _)| NSString::from_str(kind))
        .collect();
    types.push(unsafe { NSPasteboardTypeFileURL }.retain());
    NSArray::from_retained_slice(&types)
}

fn attachment_drag(sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
    sender
        .draggingSourceOperationMask()
        .contains(NSDragOperation::Copy)
        && sender
            .draggingPasteboard()
            .availableTypeFromArray(&attachment_types())
            .is_some()
}

/// Files on a pasteboard, or an image saved locally when it carries image
/// data but no file (a screenshot copied to the clipboard, an image dragged
/// out of a browser). A paste with text keeps pasting the text.
fn pasteboard_attachments(pasteboard: &NSPasteboard, dragged: bool) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(items) = pasteboard.pasteboardItems() {
        for item in items.iter() {
            let path = item
                .stringForType(unsafe { NSPasteboardTypeFileURL })
                .and_then(|url| NSURL::URLWithString(&url))
                .filter(|url| url.isFileURL())
                .and_then(|url| url.path())
                .map(|path| PathBuf::from(path.to_string()));
            files.extend(path);
        }
    }
    if !files.is_empty() {
        return files;
    }
    if !dragged
        && pasteboard
            .stringForType(unsafe { NSPasteboardTypeString })
            .is_some()
    {
        return files;
    }
    files.extend(save_image(pasteboard));
    files
}

fn save_image(pasteboard: &NSPasteboard) -> Option<PathBuf> {
    let (kind, extension, data) = IMAGE_TYPES.iter().find_map(|&(kind, extension)| {
        Some((
            kind,
            extension,
            pasteboard.dataForType(&NSString::from_str(kind))?,
        ))
    })?;
    let data = if kind == "public.tiff" {
        let image = NSBitmapImageRep::imageRepWithData(&data)?;
        unsafe {
            image.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }?
    } else {
        data
    };
    write_attachment(&format!("Pasted image.{extension}"), &data)
}

fn write_attachment(name: &str, data: &NSData) -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("HOME")?)
        .join("Library/Application Support")
        .join(crate::app_name())
        .join("Attachments")
        .join(NSUUID::UUID().UUIDString().to_string());
    std::fs::create_dir_all(&folder).ok()?;
    let file = folder.join(name);
    std::fs::write(&file, data.to_vec()).ok()?;
    Some(file)
}

/// A JPEG copy of a HEIC/HEIF photo, which neither the transcript's image
/// allowlist nor Claude's API accepts. Other files, or a failed decode, pass through.
pub(super) fn viewable_attachment(path: PathBuf) -> PathBuf {
    let heic = path.extension().and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("heic") || e.eq_ignore_ascii_case("heif"));
    if !heic {
        return path;
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    jpeg(&path)
        .and_then(|data| write_attachment(&format!("{stem}.jpg"), &data))
        .unwrap_or(path)
}

fn jpeg(path: &Path) -> Option<Retained<NSData>> {
    let image = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(&std::fs::read(path).ok()?))?;
    let quality = objc2_foundation::NSNumber::new_f64(0.8);
    let quality: &AnyObject = &quality;
    let options = NSDictionary::from_slices(&[unsafe { NSImageCompressionFactor }], &[quality]);
    unsafe { image.representationUsingType_properties(NSBitmapImageFileType::JPEG, &options) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn heic_converts_to_jpeg() {
        let dir = std::env::temp_dir().join(format!("kraken-heic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let heic = dir.join("a.heic");
        let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("macos/icon/AppIcon.icns");
        let made = std::process::Command::new("sips").args(["-s", "format", "heic"]).arg(icon)
            .arg("--out").arg(&heic).output().unwrap();
        assert!(made.status.success());
        let data = super::jpeg(&heic).expect("HEIC decodes");
        assert_eq!(crate::workspace_file::image_extension(&data.to_vec()), Some("jpg"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
