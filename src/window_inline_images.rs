use super::*;
use crate::transcript::{ImageSource, InlineImage};
use crate::workspace_file::{FileReference, image_extension, read_image};
use objc2_core_foundation::{CFRetained, CFType};
use objc2_core_graphics::CGImage;
use objc2_foundation::NSNumber;
use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::{NonNull, null};

pub(super) const IMAGE_PREVIEW_LINK: &str = "kraken:preview-image";
const THUMBNAIL_READERS: usize = 2;

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImageSourceCreateThumbnailFromImageAlways: *const NSString;
    static kCGImageSourceCreateThumbnailWithTransform: *const NSString;
    static kCGImageSourceThumbnailMaxPixelSize: *const NSString;

    fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *mut CFType;
    fn CGImageSourceCreateThumbnailAtIndex(
        source: *const CFType,
        index: usize,
        options: *const c_void,
    ) -> *mut CGImage;
}

#[derive(Default)]
pub(super) struct ImageCache {
    workspace: PathBuf,
    socket: Option<PathBuf>,
    page: usize,
    generation: u64,
    desired: Vec<InlineImage>,
    thumbnails: HashMap<ImageSource, Retained<NSImage>>,
    unavailable: HashSet<ImageSource>,
    pending: HashSet<ImageSource>,
    reading: usize,
}

pub(super) struct ImageLoad {
    workspace: PathBuf,
    socket: Option<PathBuf>,
    source: ImageSource,
    generation: u64,
}

impl ImageLoad {
    pub(super) fn read(&self) -> Option<Vec<u8>> {
        read_source(&self.workspace, self.socket.as_deref(), &self.source).map(|(_, bytes)| bytes)
    }
}

impl ImageCache {
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn offset(&self, image: usize) -> Option<usize> {
        let entry = self.desired.get(image)?;
        self.thumbnails.contains_key(&entry.source).then_some(entry.offset)
    }

    pub(super) fn source_at(&self, index: usize) -> Option<&ImageSource> {
        self.desired
            .iter()
            .find(|image| image.offset == index)
            .filter(|image| self.thumbnails.contains_key(&image.source))
            .map(|image| &image.source)
    }

    pub(super) fn settled(&self) -> bool {
        self.desired.iter().all(|entry| {
            self.thumbnails.contains_key(&entry.source) || self.unavailable.contains(&entry.source)
        })
    }

    pub(super) fn prepare(
        &mut self,
        workspace: &Path,
        socket: Option<&Path>,
        page: usize,
        text: &NSMutableAttributedString,
        images: Vec<InlineImage>,
        mtm: MainThreadMarker,
    ) {
        let workspace_changed = self.workspace != workspace || self.socket.as_deref() != socket;
        if workspace_changed {
            self.thumbnails.clear();
            self.unavailable.clear();
            self.workspace = workspace.to_owned();
            self.socket = socket.map(Path::to_owned);
        }
        let images_changed = self.desired.len() != images.len()
            || self.desired.iter().zip(&images).any(|(previous, current)| {
                previous.source != current.source || previous.offset != current.offset
            });
        if workspace_changed || self.page != page || images_changed {
            self.generation = self.generation.wrapping_add(1);
            self.pending.clear();
            self.page = page;
            self.thumbnails.retain(|source, _| images.iter().any(|entry| &entry.source == source));
            self.unavailable.retain(|source| images.iter().any(|entry| &entry.source == source));
            self.desired = images;
        }
        for entry in &self.desired {
            if let Some(image) = self.thumbnails.get(&entry.source) {
                attach_thumbnail(text, entry.offset, image, mtm);
            } else {
                // Preserve the two UTF-16 units occupied by the image and its
                // newline, so filename links and copy controls keep their offsets.
                text.replaceCharactersInRange_withString(
                    NSRange::new(entry.offset, 2),
                    &NSString::from_str("▧ "),
                );
            }
        }
    }

    pub(super) fn take_loads(&mut self) -> Vec<ImageLoad> {
        let mut loads = Vec::new();
        for entry in &self.desired {
            if self.reading == THUMBNAIL_READERS {
                break;
            }
            if self.thumbnails.contains_key(&entry.source)
                || self.unavailable.contains(&entry.source)
                || !self.pending.insert(entry.source.clone())
            {
                continue;
            }
            self.reading += 1;
            loads.push(ImageLoad {
                workspace: self.workspace.clone(),
                socket: self.socket.clone(),
                source: entry.source.clone(),
                generation: self.generation,
            });
        }
        loads
    }

    pub(super) fn finish(&mut self, load: ImageLoad, bytes: Option<Vec<u8>>) -> Option<(Retained<NSImage>, Vec<usize>)> {
        self.reading -= 1;
        if load.generation != self.generation || load.workspace != self.workspace {
            return None;
        }
        self.pending.remove(&load.source);
        let Some(image) = bytes.as_deref().and_then(|bytes| thumbnail(bytes, NSSize::new(320., 220.))) else {
            self.unavailable.insert(load.source);
            return None;
        };
        let offsets = self.desired.iter().filter_map(|entry| (entry.source == load.source).then_some(entry.offset)).collect();
        self.thumbnails.insert(load.source, image.clone());
        Some((image, offsets))
    }
}

pub(super) fn attach_thumbnail(
    text: &NSMutableAttributedString,
    offset: usize,
    image: &NSImage,
    mtm: MainThreadMarker,
) {
    let cell = NSTextAttachmentCell::initImageCell(NSTextAttachmentCell::alloc(mtm), Some(image));
    let attachment = NSTextAttachment::new();
    let range = NSRange::new(offset, 1);
    unsafe {
        attachment.setAttachmentCell(Some(ProtocolObject::from_ref(&*cell)));
        text.addAttribute_value_range(NSAttachmentAttributeName, &attachment, range);
        text.addAttribute_value_range(NSLinkAttributeName, &NSString::from_str(IMAGE_PREVIEW_LINK), range);
    }
}

pub(super) fn read_source(workspace: &Path, socket: Option<&Path>, source: &ImageSource) -> Option<(String, Vec<u8>)> {
    let (root, path) = match source {
        ImageSource::Workspace(target) => {
            let reference = FileReference::parse(target)?;
            (Some(workspace), reference.path)
        }
        ImageSource::Attachment(path) => (None, path.clone()),
    };
    let name = path.file_name()?.to_string_lossy().into_owned();
    let content = match socket {
        Some(socket) => kraken::desktop_bridge::attachment::download(socket, workspace, &workspace.join(&path)),
        None => read_image(root, &path),
    };
    Some((name, content.ok()?))
}

pub(super) fn thumbnail(bytes: &[u8], size: NSSize) -> Option<Retained<NSImage>> {
    make_image(bytes, (2. * size.width.max(size.height)) as i32, Some(size))
}

pub(super) fn preview_image(bytes: &[u8]) -> Option<Retained<NSImage>> {
    make_image(bytes, 4096, None)
}

fn make_image(
    bytes: &[u8],
    pixel_limit: i32,
    display_limit: Option<NSSize>,
) -> Option<Retained<NSImage>> {
    image_extension(bytes)?;
    let data = NSData::with_bytes(bytes);
    let yes = NSNumber::new_bool(true);
    let limit = NSNumber::new_i32(pixel_limit);
    // Bound the decoded size for both thumbnails and expanded previews.
    let image = unsafe {
        let source = CGImageSourceCreateWithData((&*data as *const NSData).cast(), null());
        let source = CFRetained::from_raw(NonNull::new(source)?);
        let options = NSDictionary::from_slices(
            &[
                &*kCGImageSourceCreateThumbnailFromImageAlways,
                &*kCGImageSourceCreateThumbnailWithTransform,
                &*kCGImageSourceThumbnailMaxPixelSize,
            ],
            &[&*yes, &*yes, &*limit],
        );
        let image = CGImageSourceCreateThumbnailAtIndex(
            &*source,
            0,
            (&*options as *const NSDictionary<NSString, NSNumber>).cast(),
        );
        CFRetained::from_raw(NonNull::new(image)?)
    };
    let width = CGImage::width(Some(&image)) as f64;
    let height = CGImage::height(Some(&image)) as f64;
    let scale = display_limit.map_or(1., |size| {
        (size.width / width).min(size.height / height).min(1.)
    });
    Some(NSImage::initWithCGImage_size(
        NSImage::alloc(),
        &image,
        NSSize::new(width * scale, height * scale),
    ))
}
