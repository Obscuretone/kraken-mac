use super::*;
use std::time::{Duration, Instant};

impl Controller {
    pub(super) fn capture_owner_accounts(&self, window: &NSWindow, output: &Path) {
        let menu = accounts_menu(self.mtm(), self);
        let codex = menu.itemAtIndex(0).expect("Codex account menu item");
        let claude_status = menu.itemAtIndex(5).expect("Claude status menu item");
        let wait = |ready: fn(&State) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(12);
            loop {
                let mut ivars = self.ivars().0.borrow_mut();
                let state = ivars.as_mut().expect("owner accounts fixture");
                assert!(state.poll(self).is_none());
                if ready(state) {
                    return;
                }
                drop(ivars);
                assert!(Instant::now() < deadline, "owner account state timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        menu.update();
        assert!(codex.isEnabled());
        assert_eq!(codex.title().to_string(), "Sign In to Codex…");
        assert_eq!(claude_status.title().to_string(), "Claude Account Status · Signed Out");
        menu.performActionForItemAtIndex(0);
        wait(|state| state.login_browser_open && state.owner_accounts.is_some_and(|status| status.can_cancel_codex));
        menu.update();
        assert_eq!(codex.title().to_string(), "Cancel Codex Sign-In");
        assert!(capture(window, output));
        menu.performActionForItemAtIndex(0);
        wait(|state| !state.login_browser_open && state.status_text.borrow().as_str() == "Sign-in canceled.");
        assert!(capture(window, &output.with_extension("canceled.png")));

        menu.update();
        assert!(menu.itemAtIndex(3).unwrap().isEnabled());
        menu.performActionForItemAtIndex(3);
        wait(|state| state.owner_accounts.is_some_and(|status| status.claude == ProviderAccount::SignedIn)
            && state.status_text.borrow().as_str() == "Signed in to Claude.");
        menu.update();
        assert_eq!(claude_status.title().to_string(), "Claude Account Status · Signed In");
        assert!(capture(window, &output.with_extension("claude.png")));

        wait(|state| !state.connected && state.owner_accounts.is_none());
        menu.update();
        assert!(!codex.isEnabled());
        assert_eq!(codex.title().to_string(), "Codex Account · Owner disconnected");
        assert!(capture(window, &output.with_extension("offline.png")));
        wait(|state| state.connected && state.owner_accounts.is_some_and(|status| {
            status.codex == ProviderAccount::SignedOut && status.claude == ProviderAccount::SignedIn
        }));
        menu.update();
        assert!(codex.isEnabled());
        assert_eq!(codex.title().to_string(), "Sign In to Codex…");
        assert_eq!(claude_status.title().to_string(), "Claude Account Status · Signed In");
        assert!(capture(window, &output.with_extension("reconnected.png")));
        eprintln!("Verified the Mac Accounts menu, Codex browser sign-in and cancel, Claude sign-in, and owner reconnect");
    }
}
