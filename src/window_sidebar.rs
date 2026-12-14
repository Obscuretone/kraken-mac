use super::rect;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSEvent, NSEventModifierFlags, NSEventType,
    NSSplitView, NSSplitViewDelegate, NSSplitViewDividerStyle, NSView, NSWindow,
};
use objc2_foundation::{NSNotification, NSPoint, NSRect, NSSize, NSUserDefaults, ns_string};
use std::cell::Cell;

pub(super) const SIDEBAR_WIDTH: f64 = 248.;
const MAX_SIDEBAR_WIDTH: f64 = 480.;
// Leave space between the model controls and the Send controls as the sidebar grows.
const MIN_WORKSPACE_WIDTH: f64 = 710.;

pub(super) struct SidebarSize {
    preferred: Cell<f64>,
    applying_layout: Cell<bool>,
    defaults: Option<Retained<NSUserDefaults>>,
}

define_class!(
    #[unsafe(super(NSSplitView, NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SidebarSize]
    pub(super) struct SidebarSplit;

    unsafe impl NSObjectProtocol for SidebarSplit {}

    unsafe impl NSSplitViewDelegate for SidebarSplit {
        #[unsafe(method(splitView:constrainMinCoordinate:ofSubviewAt:))]
        fn constrain_min(&self, _split: &NSSplitView, minimum: f64, _divider: isize) -> f64 {
            minimum.max(SIDEBAR_WIDTH)
        }

        #[unsafe(method(splitView:constrainMaxCoordinate:ofSubviewAt:))]
        fn constrain_max(&self, _split: &NSSplitView, maximum: f64, _divider: isize) -> f64 {
            maximum.min(self.maximum_sidebar_width())
        }

        #[unsafe(method(splitView:effectiveRect:forDrawnRect:ofDividerAtIndex:))]
        fn divider_hit_rect(
            &self,
            _split: &NSSplitView,
            mut effective: NSRect,
            _drawn: NSRect,
            _divider: isize,
        ) -> NSRect {
            effective.origin.x -= 4.;
            effective.size.width += 8.;
            effective
        }

        #[unsafe(method(splitView:resizeSubviewsWithOldSize:))]
        fn resize_panes(&self, _split: &NSSplitView, _old_size: NSSize) {
            self.apply_preferred_width();
        }

        #[unsafe(method(splitViewDidResizeSubviews:))]
        fn remember_width(&self, _notification: &NSNotification) {
            if self.ivars().applying_layout.get() {
                return;
            }
            let sidebar = self.subviews().objectAtIndex(0);
            let width = sidebar.frame().size.width;
            if width == self.fitted_width() {
                return;
            }
            self.ivars().preferred.set(width);
            if let Some(defaults) = &self.ivars().defaults {
                defaults.setDouble_forKey(width, ns_string!("SidebarWidth"));
            }
        }
    }
);

impl SidebarSplit {
    pub(super) fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        remember: bool,
    ) -> (Retained<Self>, Retained<NSView>, Retained<NSView>) {
        let defaults = remember.then(NSUserDefaults::standardUserDefaults);
        let width = defaults
            .as_ref()
            .map(|defaults| defaults.doubleForKey(ns_string!("SidebarWidth")))
            .filter(|width| width.is_finite())
            .unwrap_or(SIDEBAR_WIDTH)
            .clamp(SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
        // AppKit initializes the split view with the standard view initializer.
        let split: Retained<Self> = unsafe {
            msg_send![super(Self::alloc(mtm).set_ivars(SidebarSize {
                preferred: Cell::new(width),
                applying_layout: Cell::new(false),
                defaults,
            })), initWithFrame: frame]
        };
        split.setVertical(true);
        split.setDividerStyle(NSSplitViewDividerStyle::Thin);
        let resizable = NSAutoresizingMaskOptions::ViewWidthSizable
            | NSAutoresizingMaskOptions::ViewHeightSizable;
        split.setAutoresizingMask(resizable);

        let sidebar = NSView::initWithFrame(
            NSView::alloc(mtm),
            rect(0., 0., SIDEBAR_WIDTH, frame.size.height),
        );
        let workspace = NSView::initWithFrame(
            NSView::alloc(mtm),
            rect(
                SIDEBAR_WIDTH,
                0.,
                frame.size.width - SIDEBAR_WIDTH,
                frame.size.height,
            ),
        );
        workspace.setClipsToBounds(true);
        split.addSubview(&sidebar);
        split.addSubview(&workspace);
        split.setDelegate(Some(ProtocolObject::from_ref(&*split)));

        // Chat and Scheduled share the original window coordinates. Keep their
        // left inset relative to the split while the right edge stays at the window edge.
        let surface = NSView::initWithFrame(
            NSView::alloc(mtm),
            rect(-SIDEBAR_WIDTH, 0., frame.size.width, frame.size.height),
        );
        surface.setAutoresizingMask(resizable);
        workspace.addSubview(&surface);
        (split, sidebar, surface)
    }

    fn maximum_sidebar_width(&self) -> f64 {
        (self.bounds().size.width - self.dividerThickness() - MIN_WORKSPACE_WIDTH)
            .floor()
            .clamp(SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH)
    }

    fn fitted_width(&self) -> f64 {
        self.ivars()
            .preferred
            .get()
            .clamp(SIDEBAR_WIDTH, self.maximum_sidebar_width())
    }

    pub(super) fn apply_preferred_width(&self) {
        let panes = self.subviews();
        let sidebar_width = self.fitted_width();
        let workspace_x = sidebar_width + self.dividerThickness();
        let size = self.bounds().size;
        self.ivars().applying_layout.set(true);
        panes
            .objectAtIndex(0)
            .setFrame(rect(0., 0., sidebar_width, size.height));
        panes.objectAtIndex(1).setFrame(rect(
            workspace_x,
            0.,
            size.width - workspace_x,
            size.height,
        ));
        self.ivars().applying_layout.set(false);
    }

    /// Exercise the AppKit drag path for the wide-sidebar screenshot fixture.
    pub(super) fn drag_for_snapshot(&self, window: &NSWindow) {
        let app = NSApplication::sharedApplication(self.mtm());
        let sidebar = self.subviews().objectAtIndex(0);
        let start = sidebar.frame().size.width;
        let target = 420_f64.min(self.maximum_sidebar_width());
        let event = |kind, x| {
            let location = self.convertPoint_toView(NSPoint::new(x, 320.), None);
            NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                kind, location, NSEventModifierFlags::empty(), 0., window.windowNumber(), None, 0, 1, 1.,
            ).expect("sidebar drag event")
        };
        app.postEvent_atStart(&event(NSEventType::LeftMouseUp, target), true);
        app.postEvent_atStart(&event(NSEventType::LeftMouseDragged, target), true);
        window.sendEvent(&event(NSEventType::LeftMouseDown, start));
        assert_eq!(sidebar.frame().size.width, target);
        assert_eq!(self.ivars().preferred.get(), target);
        let frame = window.frame();
        window.setContentSize(NSSize::new(840., self.bounds().size.height));
        assert_eq!(sidebar.frame().size.width, SIDEBAR_WIDTH);
        window.setFrame_display(frame, false);
        assert_eq!(sidebar.frame().size.width, target);
    }
}
