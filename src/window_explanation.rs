use super::*;
use crate::engine::ExplanationJob;
use objc2::rc::Weak;
use objc2_foundation::{NSDefaultRunLoopMode, NSRunLoop};

const EXPLANATION_HEIGHT: f64 = 148.;

struct ExplanationState {
    alert: Weak<NSAlert>,
    explainer: Option<PopupExplainer>,
    context: PopupContext,
    response: Retained<NSScrollView>,
    expanded_height: Cell<f64>,
    explained: Cell<bool>,
    pending: RefCell<Option<(ExplanationJob, Retained<NSTimer>)>>,
}

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ExplanationState]
    struct ExplainButton;

    impl ExplainButton {
        #[unsafe(method(krakenExplainPopup:))]
        fn explain(&self, _: Option<&AnyObject>) {
            let state = self.ivars();
            if state.explained.get() {
                let show = state.response.isHidden();
                self.resize_response(if show { EXPLANATION_HEIGHT } else { 0. });
                self.setTitle(&NSString::from_str(if show {
                    "Hide explanation"
                } else {
                    "What is this?"
                }));
                return;
            }
            if state.pending.borrow().is_some() {
                return;
            }
            let job = state
                .explainer
                .as_ref()
                .ok_or("Explanation requires Claude Code.")
                .and_then(|explainer| explainer.start(&state.context));
            let job = match job {
                Ok(job) => job,
                Err(message) => {
                    self.show_response(message, 36.);
                    return;
                }
            };
            self.setEnabled(false);
            self.show_response("Asking Claude Haiku…", 36.);
            let timer = unsafe {
                NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                    0.05, self, sel!(krakenPollExplanation:), None, true,
                )
            };
            let run_loop = NSRunLoop::currentRunLoop();
            unsafe {
                run_loop.addTimer_forMode(&timer, NSDefaultRunLoopMode);
                run_loop.addTimer_forMode(&timer, NSModalPanelRunLoopMode);
            }
            state.pending.replace(Some((job, timer)));
        }

        #[unsafe(method(krakenPollExplanation:))]
        fn poll(&self, _: &NSTimer) {
            let result = self.ivars().pending.borrow().as_ref().and_then(|(job, _)| job.take_result());
            let Some(result) = result else { return };
            self.cancel();
            self.setEnabled(true);
            match result {
                Ok(text) => {
                    self.ivars().explained.set(true);
                    self.setTitle(&NSString::from_str("Hide explanation"));
                    let response = &self.ivars().response;
                    let source = format!("**Claude’s explanation**\n\n{text}");
                    style_preview(response, crate::transcript::popup_markdown(&source, false));
                    self.resize_response(EXPLANATION_HEIGHT);
                }
                Err(message) => self.show_response(message, 36.),
            }
        }
    }
);

impl ExplainButton {
    fn cancel(&self) {
        if let Some((_job, timer)) = self.ivars().pending.take() {
            timer.invalidate();
        }
    }

    fn show_response(&self, text: &str, height: f64) {
        if let Some(view) = self
            .ivars()
            .response
            .documentView()
            .and_then(|view| view.downcast::<NSTextView>().ok())
        {
            view.setString(&NSString::from_str(text));
            view.scrollRangeToVisible(NSRange::new(0, 0));
        }
        self.resize_response(height);
    }

    fn resize_response(&self, height: f64) {
        let state = self.ivars();
        let Some(alert) = state.alert.load() else {
            return;
        };
        let Some(panel) = alert.accessoryView() else {
            return;
        };
        let delta = height - state.expanded_height.replace(height);
        let response: &NSView = &state.response;
        for view in panel.subviews() {
            if std::ptr::eq(&*view, response) {
                continue;
            }
            let origin = view.frame().origin;
            view.setFrameOrigin(NSPoint::new(origin.x, origin.y + delta));
        }
        let size = panel.frame().size;
        response.setFrameSize(NSSize::new(size.width, (height - 6.).max(0.)));
        response.setHidden(height == 0.);
        panel.setFrameSize(NSSize::new(size.width, size.height + delta));
        alert.layout();
    }
}

/// Dropping the control when the popup ends invalidates its timer and cancels
/// any subprocess. A reply belongs only to the control that requested it.
pub(super) struct ExplanationControl(Retained<ExplainButton>);

impl ExplanationControl {
    pub(super) fn attach(
        alert: &NSAlert,
        explainer: Option<PopupExplainer>,
        context: PopupContext,
    ) -> Self {
        let mtm = alert.mtm();
        let panel = alert.accessoryView().expect("decision popup contents");
        let size = panel.frame().size;
        for view in panel.subviews() {
            let origin = view.frame().origin;
            view.setFrameOrigin(NSPoint::new(origin.x, origin.y + 32.));
        }
        panel.setFrameSize(NSSize::new(size.width, size.height + 32.));
        let response = scroll_preview(mtm, "", size.width, 30., &NSFont::systemFontOfSize(13.));
        response.setAutohidesScrollers(true);
        response.setHidden(true);
        panel.addSubview(&response);
        let button: Retained<ExplainButton> = unsafe {
            msg_send![
                super(ExplainButton::alloc(mtm).set_ivars(ExplanationState {
                    alert: Weak::from(alert),
                    explainer,
                    context,
                    response,
                    expanded_height: Cell::new(0.),
                    explained: Cell::new(false),
                    pending: RefCell::new(None),
                })),
                initWithFrame: rect(0., 4., 125., 24.)
            ]
        };
        button.setTitle(&NSString::from_str("What is this?"));
        button.setControlSize(NSControlSize::Small);
        button.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        button.setToolTip(Some(&NSString::from_str(
            "Ask Claude Haiku about this request",
        )));
        unsafe {
            button.setTarget(Some(&button));
            button.setAction(Some(sel!(krakenExplainPopup:)));
        }
        panel.addSubview(&button);
        Self(button)
    }
}

impl Drop for ExplanationControl {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[path = "window_explanation_fixture.rs"]
mod fixture;
pub(super) use fixture::capture_fixture;
