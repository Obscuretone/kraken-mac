use crate::engine::TurnNotice;
use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{ClassType, class, define_class, extern_protocol, msg_send};
use objc2_foundation::{NSBundle, NSError, NSString, NSUUID};

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

const ALERT: usize = 1 << 2; // UNAuthorizationOptionAlert
const AUTHORIZED: isize = 2; // UNAuthorizationStatusAuthorized
const BANNER_AND_LIST: usize = (1 << 4) | (1 << 3);
const APPROVAL: &str = "A chat needs your approval.";

extern_protocol!(
    unsafe trait UNUserNotificationCenterDelegate: NSObjectProtocol {
        #[optional]
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn present(
            &self,
            center: &AnyObject,
            notice: &AnyObject,
            completion: &Block<dyn Fn(usize)>,
        );
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn present(
            &self,
            _center: &AnyObject,
            _notice: &AnyObject,
            completion: &Block<dyn Fn(usize)>,
        ) {
            completion.call((BANNER_AND_LIST,));
        }
    }
);

fn center() -> Option<Retained<AnyObject>> {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier()?;
    // UserNotifications requires an application bundle. Development runs can be bare binaries.
    if !bundle.bundleURL().path()?.to_string().ends_with(".app") {
        return None;
    }
    let center: Retained<AnyObject> =
        unsafe { msg_send![class!(UNUserNotificationCenter), currentNotificationCenter] };
    thread_local! {
        static DELEGATE: Retained<NotificationDelegate> = unsafe { msg_send![NotificationDelegate::class(), new] };
    }
    DELEGATE.with(|delegate| {
        let () = unsafe { msg_send![&*center, setDelegate: &**delegate] };
    });
    Some(center)
}

pub(super) fn enable(finished: impl Fn(bool) + 'static) {
    let Some(center) = center() else {
        finished(false);
        return;
    };
    let completion = RcBlock::new(move |granted: objc2::runtime::Bool, error: *mut NSError| {
        finished(granted.as_bool() && error.is_null());
    });
    let completion: &Block<dyn Fn(objc2::runtime::Bool, *mut NSError)> = &completion;
    unsafe {
        msg_send![&*center, requestAuthorizationWithOptions: ALERT, completionHandler: completion]
    }
}

pub(super) fn approval(app_active: bool) {
    if !app_active {
        post(APPROVAL);
    }
}

pub(super) fn turn(notice: TurnNotice, viewed: bool) {
    if !viewed {
        post(turn_message(notice));
    }
}

fn turn_message(notice: TurnNotice) -> &'static str {
    match notice {
        TurnNotice::Completed => "A background turn finished.",
        TurnNotice::Failed => "A background turn failed.",
    }
}

fn post(body: &'static str) {
    let Some(center) = center() else { return };
    let callback_center = center.clone();
    let completion = RcBlock::new(move |settings: std::ptr::NonNull<AnyObject>| {
        let status: isize = unsafe { msg_send![settings.as_ref(), authorizationStatus] };
        if status == AUTHORIZED {
            let request = make_request(body);
            let completion: Option<&Block<dyn Fn(*mut NSError)>> = None;
            unsafe {
                msg_send![&*callback_center, addNotificationRequest: &*request, withCompletionHandler: completion]
            }
        }
    });
    let completion: &Block<dyn Fn(std::ptr::NonNull<AnyObject>)> = &completion;
    unsafe { msg_send![&*center, getNotificationSettingsWithCompletionHandler: completion] }
}

fn make_request(body: &str) -> Retained<AnyObject> {
    let content: Retained<AnyObject> =
        unsafe { msg_send![class!(UNMutableNotificationContent), new] };
    let title = NSString::from_str(crate::app_name());
    let body = NSString::from_str(body);
    let id = NSUUID::UUID().UUIDString();
    let trigger: Option<&AnyObject> = None;
    unsafe {
        let () = msg_send![&*content, setTitle: &*title];
        let () = msg_send![&*content, setBody: &*body];
        msg_send![class!(UNNotificationRequest), requestWithIdentifier: &*id, content: &*content, trigger: trigger]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSDictionary;

    #[test]
    fn mac_notification_payloads_contain_only_generic_text() {
        for body in [
            APPROVAL,
            turn_message(TurnNotice::Completed),
            turn_message(TurnNotice::Failed),
        ] {
            let request = make_request(body);
            let content: Retained<AnyObject> = unsafe { msg_send![&*request, content] };
            let actual: Retained<NSString> = unsafe { msg_send![&*content, body] };
            let info: Retained<NSDictionary> = unsafe { msg_send![&*content, userInfo] };
            assert_eq!(actual.to_string(), body);
            assert_eq!(info.count(), 0);
        }
    }

    #[test]
    fn delegate_adopts_the_native_notification_protocol() {
        use objc2::ProtocolType;
        let delegate: Retained<NotificationDelegate> =
            unsafe { msg_send![NotificationDelegate::class(), new] };
        let protocol = <dyn UNUserNotificationCenterDelegate>::protocol()
            .expect("UserNotifications delegate protocol");
        assert!(delegate.conformsToProtocol(protocol));
    }
}
