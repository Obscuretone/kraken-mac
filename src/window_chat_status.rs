use super::NSBox;
use objc2_app_kit::NSProgressIndicator;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ChatStatus {
    #[default]
    Idle,
    Running,
    FinishedUnread,
}

impl ChatStatus {
    pub(super) fn label(self) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::Running => Some("Running"),
            Self::FinishedUnread => Some("Finished, unread"),
        }
    }

    /// Running chats spin; finished-unread chats get a solid dot.
    pub(super) fn update_dot(self, dot: &NSBox, spinner: &NSProgressIndicator) {
        if self == Self::Running {
            unsafe { spinner.startAnimation(None) };
        } else {
            unsafe { spinner.stopAnimation(None) };
        }
        dot.setHidden(self != Self::FinishedUnread);
    }
}

/// Live sidebar state keyed by provider thread ID.
#[derive(Default)]
pub(super) struct ChatStatuses {
    pub(super) running: HashSet<String>,
    unread: HashSet<String>,
    last_activity: HashMap<String, Duration>,
}

impl ChatStatuses {
    pub(super) fn status(&self, thread: &str) -> ChatStatus {
        if self.running.contains(thread) {
            ChatStatus::Running
        } else if self.unread.contains(thread) {
            ChatStatus::FinishedUnread
        } else {
            ChatStatus::Idle
        }
    }

    pub(super) fn start(&mut self, thread: String) {
        self.note_activity(&thread);
        self.running.insert(thread);
    }

    pub(super) fn finish(&mut self, thread: &str, viewed: bool) {
        if self.running.remove(thread) {
            self.note_activity(thread);
            if !viewed {
                self.unread.insert(thread.to_owned());
            }
        }
    }

    pub(super) fn sync_running(&mut self, running: Vec<String>, viewed: Option<&str>) -> bool {
        let running: HashSet<_> = running.into_iter().collect();
        if running == self.running {
            return false;
        }
        let completed: Vec<_> = self.running.difference(&running).cloned().collect();
        for thread in completed {
            self.finish(&thread, viewed == Some(thread.as_str()));
        }
        for thread in running {
            if !self.running.contains(&thread) {
                self.start(thread);
            }
        }
        true
    }

    fn note_activity(&mut self, thread: &str) {
        if let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) {
            self.last_activity.insert(thread.to_owned(), now);
        }
    }

    pub(super) fn last_activity(&self, thread: &str) -> Option<Duration> {
        self.last_activity.get(thread).copied()
    }

    pub(super) fn mark_viewed(&mut self, thread: &str) -> bool {
        self.unread.remove(thread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_store;
    use crate::engine::{Action, ClaudeSetup, Engine, Event, ThreadQuery, TurnOptions};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    #[test]
    fn owner_snapshot_marks_only_background_completions_unread() {
        let mut state = ChatStatuses::default();
        assert!(state.sync_running(vec!["alpha".into(), "bravo".into()], Some("bravo")));
        assert_eq!(state.status("alpha"), ChatStatus::Running);
        assert_eq!(state.status("bravo"), ChatStatus::Running);
        assert!(state.sync_running(Vec::new(), Some("bravo")));
        assert_eq!(state.status("alpha"), ChatStatus::FinishedUnread);
        assert_eq!(state.status("bravo"), ChatStatus::Idle);
        assert!(!state.sync_running(Vec::new(), None));
        assert!(state.mark_viewed("alpha"));
        assert_eq!(state.status("alpha"), ChatStatus::Idle);
    }

    #[test]
    fn background_turns_stay_unread_until_their_thread_is_viewed() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
        let workspace =
            std::env::temp_dir().join(format!("kraken-sidebar-status-{}", std::process::id()));
        fs::create_dir(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let engine = Engine::launch_with_claude(
            fixtures.join("fake_server.py"),
            workspace.clone(),
            Some(ClaudeSetup {
                binary: fixtures.join("fake_claude.py"),
                config_dir: Some(workspace.join("claude-config")),
            }),
        )
        .unwrap();
        let until = |matches: &dyn Fn(&Event) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let event = engine
                    .events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                if matches(&event) {
                    break event;
                }
            }
        };
        let send = |text: &str, model: Option<&str>| {
            engine
                .send(Action::Send {
                    workspace: workspace.clone(),
                    prompt: text.into(),
                    options: TurnOptions {
                        model: model.map(str::to_owned),
                        ..TurnOptions::default()
                    },
                })
                .unwrap();
        };
        let resume = |id: &str| {
            engine.send(Action::Resume(id.into())).unwrap();
            until(
                &|event| matches!(event, Event::History { thread, older: false, .. } if thread == id),
            );
        };
        let mut statuses = ChatStatuses::default();
        let codex = "fixture-thread";
        let foreground = "fixture-older";

        until(&|event| matches!(event, Event::Account { .. }));
        resume(codex);
        assert_eq!(statuses.status(codex), ChatStatus::Idle);
        send("Hold the background turn", None);
        until(&|event| matches!(event, Event::TurnAccepted { thread } if thread == codex));
        statuses.start(codex.into());

        engine.send(Action::New).unwrap();
        send("Hold the Claude sidebar turn", Some("claude/opus"));
        let Event::Attached(claude) =
            until(&|event| matches!(event, Event::Attached(id) if claude_store::is_thread(id)))
        else {
            unreachable!()
        };
        until(&|event| matches!(event, Event::TurnAccepted { thread } if thread == &claude));
        statuses.start(claude.clone());
        until(&|event| matches!(event, Event::Delta { thread, .. } if thread == &claude));
        engine
            .send(Action::List(ThreadQuery {
                workspace: workspace.clone(),
                search: String::new(),
                archived: false,
                pinned_only: false,
                cursor: None,
            }))
            .unwrap();
        let Event::Threads(page) = until(&|event| matches!(event, Event::Threads(_))) else {
            unreachable!()
        };
        assert!(page.rows.iter().any(|row| row.id == claude));
        assert!(page.rows.iter().any(|row| row.id == codex));
        assert_eq!(statuses.status(&claude), ChatStatus::Running);
        assert_eq!(statuses.status(codex), ChatStatus::Running);

        resume(foreground);
        send("Finish foreground and background turns", None);
        until(&|event| matches!(event, Event::TurnAccepted { thread } if thread == foreground));
        statuses.start(foreground.into());
        until(
            &|event| matches!(event, Event::TurnFinished { thread, status, .. } if thread == codex && status == "Ready"),
        );
        statuses.finish(codex, false);
        until(
            &|event| matches!(event, Event::TurnFinished { thread, status, .. } if thread == foreground && status == "Ready"),
        );
        statuses.finish(foreground, true);
        assert_eq!(statuses.status(codex), ChatStatus::FinishedUnread);
        assert_eq!(statuses.status(&claude), ChatStatus::Running);
        assert_eq!(statuses.status(foreground), ChatStatus::Idle);

        fs::write(workspace.join("release-claude-sidebar"), []).unwrap();
        until(
            &|event| matches!(event, Event::TurnFinished { thread, status, .. } if thread == &claude && status == "Ready"),
        );
        statuses.finish(&claude, false);
        assert_eq!(statuses.status(&claude), ChatStatus::FinishedUnread);
        resume(codex);
        assert!(statuses.mark_viewed(codex));
        assert_eq!(statuses.status(codex), ChatStatus::Idle);
        assert_eq!(statuses.status(&claude), ChatStatus::FinishedUnread);
        resume(&claude);
        assert!(statuses.mark_viewed(&claude));
        assert_eq!(statuses.status(&claude), ChatStatus::Idle);
        engine.stop();
        fs::remove_dir_all(&workspace).unwrap();
    }

    #[test]
    fn a_new_background_turn_takes_precedence_over_unread() {
        let mut statuses = ChatStatuses::default();
        statuses.finish("chat", false);
        assert_eq!(statuses.status("chat"), ChatStatus::Idle);
        statuses.start("chat".into());
        statuses.finish("chat", false);
        assert_eq!(statuses.status("chat"), ChatStatus::FinishedUnread);
        statuses.start("chat".into());
        assert_eq!(statuses.status("chat"), ChatStatus::Running);
        assert!(statuses.mark_viewed("chat"));
        assert_eq!(statuses.status("chat"), ChatStatus::Running);
        statuses.finish("chat", true);
        assert_eq!(statuses.status("chat"), ChatStatus::Idle);
    }
}
