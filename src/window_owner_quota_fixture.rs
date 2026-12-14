use super::*;
use std::time::{Duration, Instant};

impl Controller {
    pub(super) fn capture_owner_quota(&self, output: &Path) {
        let (codex, claude, refresh, details, popover) = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().expect("owner quota fixture");
            assert_eq!(
                state.owner_quota,
                Some(UsageStatus { codex: UsageState::Ready, claude: UsageState::Ready }),
            );
            let quota = &state.views.quota;
            assert_eq!(quota.tiles[1].percent.stringValue().to_string(), "76% left");
            assert_eq!(quota.tiles[0].percent.stringValue().to_string(), "62% left");
            (
                quota.tiles[1].button.clone(),
                quota.tiles[0].button.clone(),
                quota.refresh.clone(),
                quota.details.clone(),
                quota.popover.clone(),
            )
        };
        let sidebar = unsafe { codex.superview() }.expect("quota sidebar");
        assert!(capture_view(&sidebar, output));

        let capture_details = |name| {
            let content = popover.contentViewController().expect("quota popover").view();
            assert!(popover.isShown());
            assert!(capture_view(&content, &output.with_extension(name)));
        };
        unsafe { claude.performClick(None) };
        assert!(details.string().to_string().contains("Claude Max"));
        assert!(details.string().to_string().contains("Resets "));
        capture_details("claude.png");
        unsafe { codex.performClick(None) };
        assert!(details.string().to_string().contains("Resets "));
        capture_details("codex.png");

        let wait = |ready: fn(&State) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(12);
            loop {
                let mut ivars = self.ivars().0.borrow_mut();
                let state = ivars.as_mut().expect("owner quota fixture");
                assert!(state.poll(self).is_none());
                if ready(state) {
                    return;
                }
                drop(ivars);
                assert!(Instant::now() < deadline, "owner quota state timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        assert!(refresh.isEnabled());
        unsafe { refresh.performClick(None) };
        wait(|state| !state.quota_loading && state.owner_quota.is_some_and(|status| {
            status.codex == UsageState::RefreshFailed && status.claude == UsageState::Ready
        }));
        assert!(details.string().to_string().contains("Quota refresh failed. Showing the last reported values."));
        capture_details("failed.png");

        unsafe { refresh.performClick(None) };
        wait(|state| !state.quota_loading && state.owner_quota.is_some_and(|status| {
            status.codex == UsageState::Ready && status.claude == UsageState::Ready
        }));
        assert!(details.string().to_string().contains("72% left"));
        capture_details("refreshed.png");

        wait(|state| !state.connected && state.owner_quota.is_none() && state.quota.is_none());
        assert!(!refresh.isEnabled());
        assert_eq!(details.string().to_string(), "Workspace owner disconnected.");
        capture_details("offline.png");

        wait(|state| state.connected && state.owner_quota.is_some_and(|status| {
            status.codex == UsageState::SignedOut && status.claude == UsageState::Ready
        }));
        assert_eq!(details.string().to_string(), "Sign in to ChatGPT to see your plan quota.");
        assert!(refresh.isEnabled());
        capture_details("signed-out.png");
        eprintln!("Verified both Mac quota rings, Refresh, a failed read, and account state after owner restart");
    }
}
