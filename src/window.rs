use crate::claude_store;
use crate::cloud::CloudAction;
use crate::engine::{
    ATTACHMENT_LIMIT, Action, CLAUDE_MODEL_PREFIX, ClaudeAccountChange, ContextUsage,
    ChatPermissionsResult, CLAUDE_OWNER_RECOVERING, CODEX_RECONNECTING, CodexWriter, CommandApprovalChoices, DEFAULT_AUTO_COMPACTION_PERCENT, Engine,
    Event, Followup, Goal, GoalAction, GoalLaunch, INPUT_LIMIT, Inventory, ModelChoice, NativeSendError, OwnerAccountStatus,
    PermissionProfile, PermissionScope, PopupContext, ProviderAccount,
    PopupExplainer, ProjectChatDecision, ProjectCodexView, Prompt, PROVIDER_INTERRUPTED, Question, QueuedPrompt, TokenCounts, ReviewTarget,
    SHELL_LIMIT, SHELL_WRITE_LIMIT, SkillChoice,
    ThreadChange, ThreadCursor, ThreadQuery, ThreadSummary, TitleSuggestion, TurnOptions,
    WorktreeChat, WorktreeChatUpdate, is_local_ollama_model,
};
use crate::git_view::{GitChange, GitView, ReviewScope, Worktree, WorktreeTransfer, WorktreeTransferUpdate};
use kraken::mcp_elicitation::Elicitation;
use crate::projects::ProjectBook;
use crate::quota::{Provider as QuotaProvider, Quota, UsageState, UsageStatus, Window as QuotaWindow};
use crate::tabs_store::{SavedTab, SavedTabs};
use crate::transcript::{self, Role as TranscriptRole, Transcript};
use crate::workspace_file::FileReference;
use dispatch2::{DispatchQueue, MainThreadBound};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::*;
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSDictionary, NSMutableAttributedString,
    NSNotification, NSNotificationCenter, NSPoint, NSRange, NSRect, NSRectEdge, NSSize, NSString,
    NSStringCompareOptions, NSActivityOptions, NSData, NSNumber, NSNumberFormatter,
    NSNumberFormatterStyle, NSProcessInfo, NSTimer, NSURL, NSUUID,
    NSUserDefaults,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[path = "window_schedules.rs"]
mod window_schedules;
use window_schedules::{SchedulePane, ScheduleUi};
#[path = "window_settings.rs"]
mod window_settings;
#[path = "window_notifications.rs"]
mod window_notifications;
#[path = "window_project_codex.rs"]
mod window_project_codex;
#[path = "window_mcp_login.rs"]
mod window_mcp_login;
use window_mcp_login::WindowMcpLogin;
#[path = "window_connected_apps.rs"]
mod window_connected_apps;
#[path = "window_plugins.rs"]
mod window_plugins;
use window_settings::SettingsWindow;
#[path = "window_skills.rs"]
mod window_skills;
#[path = "window_skill_library.rs"]
mod window_skill_library;
#[path = "window_remote_projects.rs"]
mod window_remote_projects;
#[path = "window_installations.rs"]
mod window_installations;
#[path = "window_workspace_transfer.rs"]
mod window_workspace_transfer;
#[path = "window_chat_takeover.rs"]
mod window_chat_takeover;
#[path = "window_managed_jobs.rs"]
mod window_managed_jobs;
#[path = "window_managed_file_edits.rs"]
mod window_managed_file_edits;
#[path = "window_dictation.rs"]
mod window_dictation;
use window_skills::SkillsWindow;
#[path = "window_skill_consent.rs"]
mod window_skill_consent;
use window_skill_consent::PendingSkillUse;
#[path = "window_git.rs"]
mod window_git;
use window_git::GitReviewWindow;
#[path = "window_transcript.rs"]
mod window_transcript;
use window_transcript::{TranscriptPosition, TranscriptScrollView, TranscriptView, at_transcript_end, show_transcript, style_rendered};
#[path = "window_transcript_find.rs"]
mod window_transcript_find;
use window_transcript_find::HistoryFind;
#[path = "window_inline_images.rs"]
mod window_inline_images;
#[path = "window_copy.rs"]
mod window_copy;
use window_copy::{COPY_HEIGHT, COPY_WIDTH, CopyButton};
#[path = "window_edit_message.rs"]
mod window_edit_message;
use window_edit_message::PendingMessageEdit;
#[path = "window_explanation.rs"]
mod window_explanation;
use window_explanation::ExplanationControl;
#[path = "window_mcp.rs"]
mod window_mcp;
#[path = "window_file_preview.rs"]
mod window_file_preview;
#[path = "window_image_preview.rs"]
mod window_image_preview;
#[path = "window_chat_actions.rs"]
mod window_chat_actions;
#[path = "window_open_chats.rs"]
mod window_open_chats;
use window_open_chats::{AllProjectChats, ThreadRows};
#[path = "window_chat_status.rs"]
mod window_chat_status;
use window_chat_status::ChatStatuses;

#[path = "window_composer.rs"]
mod window_composer;
use window_composer::AttachmentStrip;
#[path = "window_handoff.rs"]
mod window_handoff;
use window_file_preview::FilePreviewWindow;
use window_image_preview::ImagePreview;
#[path = "window_sidebar.rs"]
mod window_sidebar;
use window_sidebar::{SIDEBAR_WIDTH, SidebarSplit};
#[path = "window_chat_loading.rs"]
mod window_chat_loading;

#[path = "window_terminal.rs"]
mod window_terminal;
use window_terminal::{TerminalScreen, TerminalTranscript, grid_size};

const GOAL_BANNER_HEIGHT: f64 = 60.;
const TITLE_BANNER_HEIGHT: f64 = 48.;
const CHAT_CONTEXT_LIMIT: usize = 20;
const STEER_BUTTON_SPACE: f64 = 70.;
static NEXT_CHAT_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_FOLLOW_UP_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Submit {
    /// Return or Send: starts a turn or queues behind a running turn.
    Send,
    /// Steer: adds input to the running turn.
    Steer,
}

/// The chat shown in the window. Chats you leave are parked by workspace and
/// thread, so their draft and model choice come back when you return.
struct ChatState {
    id: u64,
    workspace: PathBuf,
    thread: Option<String>,
    takeover: Option<String>,
    parent: Option<String>,
    title: String,
    draft: Prompt,
    options: TurnOptions,
    model_chosen: bool,
    handoff: Option<window_handoff::ProviderHandoff>,
    context_usage: Option<ContextUsage>,
    request_usage: Option<TokenCounts>,
    turn_usage: Option<TokenCounts>,
    title_suggestion: Option<TitleSuggestion>,
    recovery_notice: Option<&'static str>,
}

impl ChatState {
    fn blank(workspace: PathBuf) -> Self {
        Self {
            id: NEXT_CHAT_ID.fetch_add(1, Ordering::Relaxed),
            workspace,
            thread: None,
            takeover: None,
            parent: None,
            title: "New Chat".into(),
            draft: Prompt::default(),
            options: TurnOptions::default(),
            model_chosen: false,
            handoff: None,
            context_usage: None,
            request_usage: None,
            turn_usage: None,
            title_suggestion: None,
            recovery_notice: None,
        }
    }

    fn key(&self) -> ChatKey {
        (self.workspace.clone(), self.thread.clone())
    }

    fn automatic_model(&self) -> bool {
        self.thread.is_none() && self.options.model.is_none() && !self.model_chosen
    }

    /// Worth parking: it has a saved thread, or an unsent draft.
    fn worth_parking(&self) -> bool {
        self.thread.is_some() || !self.draft.is_empty()
    }
}

type ChatKey = (PathBuf, Option<String>);

struct Views {
    window: Retained<NSWindow>,
    workspace_surface: Retained<NSView>,
    chat_surface: Retained<NSView>,
    chat_loading: window_chat_loading::ChatLoadingView,
    schedule_pane: SchedulePane,
    schedule_highlight: Retained<NSBox>,
    schedule_button: Retained<NSButton>,
    goal_banner: GoalBanner,
    title_suggestion: TitleSuggestionView,
    context_meter: ContextMeter,
    composer_layout: window_composer::ComposerLayout,
    transcript_scroll: Retained<NSScrollView>,
    projects: Retained<NSPopUpButton>,
    project_actions: Retained<NSPopUpButton>,
    status: Retained<NSTextField>,
    account_button: Retained<NSButton>,
    yolo: Retained<NSButton>,
    yolo_fill: Retained<NSBox>,
    terminal_button: Retained<NSButton>,
    run_location: Retained<NSPopUpButton>,
    cloud_menu: Retained<NSPopUpButton>,
    chat_title: Retained<NSTextField>,
    execution_host: Retained<NSTextField>,
    back_to_parent: Retained<NSButton>,
    project_name: Retained<NSTextField>,
    chat_heading: Retained<NSTextField>,
    chat_scope: Retained<NSPopUpButton>,
    quota: QuotaViews,
    threads: ThreadRows,
    chat_actions: Retained<NSButton>,
    edit_message: Retained<NSButton>,
    search: Retained<NSSearchField>,
    archives: Retained<NSButton>,
    pinned_filter: Retained<NSButton>,
    chat_context: Retained<NSPopUpButton>,
    queue: Retained<NSPopUpButton>,
    attach: Retained<NSButton>,
    clear_attachments: Retained<NSButton>,
    attachment_strip: AttachmentStrip,
    steer: Retained<NSButton>,
    transcript: Retained<TranscriptView>,
    transcript_jump: Retained<NSButton>,
    older_history: Retained<NSButton>,
    newer_history: Retained<NSButton>,
    latest_history: Retained<NSButton>,
    review: Retained<NSPopUpButton>,
    git: Retained<NSPopUpButton>,
    goal: Retained<NSPopUpButton>,
    plan: Retained<NSButton>,
    input: Retained<NSTextView>,
    message_label: Retained<NSTextField>,
    speed: Retained<NSPopUpButton>,
    models: Retained<NSPopUpButton>,
    efforts: Retained<NSPopUpButton>,
    load_models: Retained<NSButton>,
    send: Retained<NSButton>,
    send_fill: Retained<NSBox>,
    stop: Retained<NSButton>,
    new: Retained<NSButton>,
    browse: Retained<NSButton>,
}

enum Dialog {
    McpInventory { scope: crate::engine::McpLoginScope, text: String, servers: Vec<crate::engine::McpLoginServer>, needs_load: bool },
    AppInventory { scope: crate::engine::AppInventoryScope, result: crate::engine::AppInventoryResult, cursor: Option<String> },
    Plugins { workspace: PathBuf, result: crate::engine::PluginResult },
    WorktreePicker { workspace: PathBuf, worktrees: Vec<Worktree> },
    WorktreeTransfer(WorktreeTransfer),
    WorktreeChat(WorktreeChat),
    ProjectCodexSettings { workspace: PathBuf, view: ProjectCodexView },
    ChatPermissionProfiles {
        workspace: PathBuf,
        thread: String,
        profiles: Vec<PermissionProfile>,
    },
    ChooseSkill {
        workspace: PathBuf,
        choices: Vec<SkillChoice>,
    },
    SkillConsent {
        pending: PendingSkillUse,
        review: crate::engine::SkillConsentReview,
        remembered: std::collections::BTreeSet<String>,
    },
    Text {
        title: String,
        text: String,
        monospaced: bool,
    },
    Goal,
    ConnectedApps(Vec<(String, String)>),
    Confirm {
        request: u64,
        details: String,
        command: Option<String>,
        choices: CommandApprovalChoices,
    },
    ProjectChatApproval {
        request: u64,
        details: String,
        prompt_start: Option<usize>,
        can_allow_for_turn: bool,
    },
    Questions {
        request: u64,
        questions: Vec<Question>,
    },
    McpElicitation {
        request: u64,
        background: Option<String>,
        prompt: Elicitation,
    },
    Permissions {
        request: u64,
        details: String,
        filesystem: bool,
        network: bool,
        can_allow_for_session: bool,
    },
}

impl Dialog {
    fn interaction_request(&self) -> Option<u64> {
        match self {
            Self::Confirm { request, .. }
            | Self::ProjectChatApproval { request, .. }
            | Self::Questions { request, .. }
            | Self::McpElicitation { request, .. }
            | Self::Permissions { request, .. } => Some(*request),
            Self::McpInventory { .. } | Self::AppInventory { .. } | Self::Plugins { .. } | Self::ProjectCodexSettings { .. } | Self::ChatPermissionProfiles { .. }
            | Self::ChooseSkill { .. } | Self::SkillConsent { .. } | Self::WorktreePicker { .. } | Self::WorktreeTransfer(_) | Self::Text { .. }
            | Self::WorktreeChat(_)
            | Self::Goal | Self::ConnectedApps(_) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct HistoryPage {
    history: usize,
    display: usize,
}

struct StartupSelection {
    saved: Option<SavedTabs>,
    threads: Vec<String>,
}

struct State {
    follow_up_request: Option<(u64, bool, String)>,
    follow_up_suggestion: Option<(String, String)>,
    owner_link: Option<kraken::owner_link::Link>,
    chat_takeover_busy: bool,
    chat_takeover_pending: Option<String>,
    incoming_takeover: Option<window_chat_takeover::Incoming>,
    owner_reconnecting: bool,
    owner_open_request: u64,
    pending_owner_open: Option<window_installations::PendingOwnerOpen>,
    embedded_chat: Option<window_installations::EmbeddedChat>,
    sidebar_open: Option<window_chat_loading::SidebarOpen>,
    /// Saved Remote workspaces offered by the "Runs on" picker.
    run_locations: Vec<crate::projects::RemoteProject>,
    run_location_signature: RefCell<String>,
    managed_job_key: Option<String>,
    managed_jobs_busy: bool,
    engine: Option<Engine>,
    owner_turn_target: Option<crate::engine::OwnerTurnTarget>,
    mcp_oauth: WindowMcpLogin,
    app_inventory_pending: Option<(crate::engine::AppInventoryScope, crate::engine::AppInventoryQuery)>,
    plugin_workspace: Option<PathBuf>,
    skill_use: Option<PendingSkillUse>,
    skill_use_request: u64,
    interaction_queue: VecDeque<Dialog>,
    interaction_sheet: Option<(u64, Retained<NSWindow>)>,
    interaction_to_dismiss: Option<Retained<NSWindow>>,
    projects: ProjectBook,
    schedules: ScheduleUi,
    settings: Option<SettingsWindow>,
    owner_auto_compaction_percent: Option<u8>,
    views: Views,
    account: &'static str,
    owner_accounts: Option<OwnerAccountStatus>,
    login_request: bool,
    login_browser_open: bool,
    quota: Option<Quota>,
    owner_quota: Option<UsageStatus>,
    quota_loading: bool,
    quota_failed: bool,
    threads: Vec<ThreadSummary>,
    linked_catalog_revision: u64,
    linked_chat_change_source: Option<objc2::rc::Weak<Controller>>,
    all_project_chats: Option<AllProjectChats>,
    project_chat_request: u64,
    next_cursor: Option<ThreadCursor>,
    thread_list_expanded: bool,
    owner_catalog_changed: bool,
    search: String,
    archived: bool,
    codex_writer: Option<CodexWriter>,
    pinned_only: bool,
    active_thread: Option<String>,
    models: Vec<ModelChoice>,
    loading_models: Option<bool>,
    hosted_codex_provider: Option<crate::handoff::HostedCodexProvider>,
    claude_signed_in: Option<bool>,
    /// Why the Codex App Server is not running, while Claude keeps working.
    codex_down: Option<String>,
    pending_prompt: Option<(Prompt, Option<Followup>)>,
    pending_attachment_sources: Vec<PathBuf>,
    attachment_upload_percent: Option<u8>,
    attachment_target: window_workspace_transfer::Target,
    #[cfg(debug_assertions)]
    attachment_fixture_step: u8,
    pending_chat_quote: Option<u64>,
    pending_message_edit: Option<PendingMessageEdit>,
    attachments: Vec<PathBuf>,
    queue: Vec<QueuedPrompt>,
    queue_error: Option<String>,
    provider_status: Option<String>,
    goal: Option<Goal>,
    goal_launching: bool,
    pending_goal_draft: Option<String>,
    plan: String,
    shells: Vec<ShellPanel>,
    file_preview: Option<FilePreviewWindow>,
    image_preview: Option<ImagePreview>,
    image_preview_loading: bool,
    skills_window: Option<SkillsWindow>,
    file_preview_target: Option<(u64, Option<String>)>,
    git_review: Option<GitReviewWindow>,
    git_review_pending: bool,
    chat: ChatState,
    parked: HashMap<ChatKey, ChatState>,
    project_selection: HashMap<PathBuf, Option<String>>,
    reload_after_attach: bool,
    transcript: Transcript,
    earlier_pages: Vec<(Transcript, Option<String>, String)>,
    history_origin: Option<String>,
    history_index: usize,
    scroll_older_page: Option<HistoryPage>,
    scroll_history_loading: Option<HistoryPage>,
    history_find: Option<HistoryFind>,
    display_page: Cell<Option<usize>>,
    painted_display_page: Cell<usize>,
    first_page_cursor: Option<String>,
    waiting: bool,
    chat_statuses: ChatStatuses,
    /// Keep the Mac from idle-sleeping while any turn runs (Agent menu).
    keep_awake: bool,
    /// The activity that holds off idle sleep while turns run.
    awake: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>>,
    /// The last status message; the provider prefix is added when shown.
    status_text: RefCell<String>,
    connected: bool,
    demo: bool,
    startup_selection: Option<StartupSelection>,
    chats_file: Option<PathBuf>,
    snapshot: Option<PathBuf>,
    snapshot_maximized: bool,
    snapshot_file_preview: bool,
    snapshot_image_preview: Option<usize>,
    snapshot_title: Option<TitleSnapshot>,
    snapshot_title_started: bool,
    snapshot_git_review: bool,
    snapshot_git_commit: bool,
    snapshot_git_feedback: Option<bool>,
    snapshot_git_pull_request: bool,
    snapshot_handoff: bool,
    continuations: crate::handoff::Continuations,
    handoff_revision: u64,
    switching_provider: Option<(String, TurnOptions)>,
    pin_after_switch: HashMap<String, PathBuf>,
}

impl State {
    fn presentation_window(&self) -> Retained<NSWindow> {
        self.views.chat_surface.window().unwrap_or_else(|| self.views.window.clone())
    }

    fn can_dictate(&self) -> bool {
        !self.views.chat_surface.isHidden()
            && self.views.input.isEditable()
            && self.presentation_window().attachedSheet().is_none()
    }

    fn show_scheduled(&self, show: bool) {
        self.views.chat_surface.setHidden(show || self.embedded_chat.is_some());
        self.views.schedule_pane.view.setHidden(!show);
        self.views.schedule_highlight.setHidden(!show);
    }

    fn mark_active_chat_viewed(&mut self) {
        if !self.views.chat_surface.isHidden()
            && let Some(thread) = self.active_thread.as_deref()
            && self.chat_statuses.mark_viewed(thread)
        {
            self.show_threads();
        }
    }

    fn request(&mut self, action: Action, status: &str) -> bool {
        let result = self
            .engine
            .as_ref()
            .ok_or("Engine disconnected.")
            .and_then(|engine| engine.send(action));
        if let Err(error) = result {
            self.status(error);
            return false;
        }
        self.status(status);
        true
    }

    /// A message the user needs to see: shown in the chat as a system notice,
    /// not only in the status line, where it would flash past.
    /// Holds off idle system sleep (not display sleep) while any turn runs.
    fn sync_awake(&self) {
        let wanted = self.keep_awake && !self.chat_statuses.running.is_empty();
        let mut awake = self.awake.borrow_mut();
        if wanted && awake.is_none() {
            *awake = Some(NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiated,
                &NSString::from_str("A Kraken chat is running"),
            ));
        } else if !wanted && let Some(activity) = awake.take() {
            // The activity came from beginActivityWithOptions:reason: above.
            unsafe { NSProcessInfo::processInfo().endActivity(&activity) };
        }
    }

    fn notice(&mut self, text: &str) {
        self.status(text);
        if self.transcript.entries().last().is_some_and(|entry| {
            matches!(entry.role, TranscriptRole::Detail("Notice")) && entry.text.as_str() == text
        }) {
            return;
        }
        self.transcript.push(TranscriptRole::Detail("Notice"), text.to_owned());
        if self.showing_live_history() {
            self.show_text(TranscriptPosition::Follow);
        }
    }

    fn status(&self, text: &str) {
        text.clone_into(&mut self.status_text.borrow_mut());
        self.show_status();
    }

    fn show_status(&self) {
        let text = self.status_text.borrow();
        let background = self.chat_statuses.running.len() - usize::from(self.streaming());
        let mut status = text.clone();
        if let Some(provider) = &self.provider_status
            && provider != "Idle"
            && !(self.streaming() && provider == "Active")
        {
            status.push_str(&format!("  ·  {provider}"));
        }
        if self.connected && background > 0 {
            status.push_str(&format!("  ·  {background} running in background"));
        }
        if let Some(model) = self.chat.options.model.as_deref().filter(|id| is_local_ollama_model(id))
            && !status.contains("Local Ollama") && !status.contains("local Ollama")
        {
            status.push_str(if self.models.iter().any(|choice| choice.id == model) {
                "  ·  Local Ollama"
            } else {
                "  ·  Local Ollama unavailable"
            });
        }
        if let Some(notice) = self.chat.recovery_notice
            && !status.contains(notice)
        {
            status.push_str("  ·  ");
            status.push_str(notice);
        }
        if let Some(notice) = self.codex_writer.map(CodexWriter::notice)
            && !status.contains(notice)
        {
            status.push_str("  ·  ");
            status.push_str(notice);
        }
        self.views.status.setStringValue(&NSString::from_str(&status));
        self.views.status.setToolTip(self.provider_status.as_deref().map(NSString::from_str).as_deref());
    }

    fn refresh_compaction(&self, force: bool) {
        if let Some(settings) = &self.settings {
            let engine = self
                .engine
                .as_ref()
                .filter(|_| self.connected && self.codex_down.is_none());
            settings.read_compaction(self.projects.current(), engine, force);
        }
    }

    fn show_execution_host(&self) {
        let (text, color) = match self.owner_link.as_ref().map(|link| link.hostname()) {
            None => (
                kraken::owner_link::hostname().map_or_else(|_| "Runs on this Mac".into(), |host| format!("Runs on {host}")),
                NSColor::secondaryLabelColor(),
            ),
            Some(host) if self.connected => (
                if self.inspection_only() {
                    format!("● Connected to {host} · Inspection")
                } else {
                    format!("● Connected to {host}")
                },
                NSColor::systemGreenColor(),
            ),
            Some(host) if self.owner_reconnecting => {
                (format!("● Reconnecting to {host}…"), NSColor::systemOrangeColor())
            }
            Some(host) => (format!("● Disconnected from {host}"), NSColor::systemRedColor()),
        };
        let label = &self.views.execution_host;
        if label.stringValue().to_string() != text {
            label.setStringValue(&NSString::from_str(&text));
            label.setToolTip(Some(&NSString::from_str(&text)));
            label.setTextColor(Some(&color));
        }
        window_installations::show(self);
    }

    fn controls(&self) {
        self.refresh_skill_connections();
        self.sync_awake();
        self.show_status();
        if let Some(settings) = self.settings.as_ref().filter(|settings| settings.window.isVisible()) {
            settings.refresh(&self.models, self.engine.is_some());
            self.refresh_compaction(false);
        }
        let ready = self.connected && !self.waiting;
        let local = self.projects.remote_host().is_none();
        let inspection = self.inspection_only();
        let model_title = self.views.models.titleOfSelectedItem();
        self.views.models.setToolTip(model_title.as_deref());
        let tab = &self.chat;
        let (context, request, turn) = if self.connected && self.active_thread == tab.thread {
            (tab.context_usage, tab.request_usage, tab.turn_usage)
        } else {
            (None, None, None)
        };
        self.views.context_meter.update(context, request, turn);
        self.views.title_suggestion.update(
            &self.views.transcript_scroll,
            &self.views.goal_banner.view,
            tab.title_suggestion
                .as_ref()
                .filter(|_| self.active_thread == tab.thread && !self.archived),
            ready,
        );
        self.views.goal_banner.update(
            &self.views.transcript_scroll,
            self.goal.as_ref(),
            ready && !self.archived && self.codex_writer.is_none(),
        );
        self.update_transcript_jump();
        if !self.views.schedule_pane.view.isHidden() {
            self.refresh_schedule_pane();
        }
        self.show_execution_host();
        let show_reconnect = !local && !self.connected;
        let terminal_title = if show_reconnect { "Reconnect" } else { "Terminal" };
        let terminal_button = &self.views.terminal_button;
        if terminal_button.title().to_string() != terminal_title {
            terminal_button.setTitle(&NSString::from_str(terminal_title));
            // Both actions are implemented by the button's Controller target.
            unsafe { terminal_button.setAction(Some(if show_reconnect {
                sel!(reconnectOwner:)
            } else {
                sel!(openProjectTerminal:)
            })) };
        }
        terminal_button.setEnabled(if !show_reconnect {
            self.connected && !inspection && self.shells.len() < SHELL_LIMIT
        } else {
            !self.connected && !self.waiting && !self.owner_reconnecting
        });
        self.views
            .cloud_menu
            .setEnabled(ready && self.account == "ChatGPT");
        self.views.account_button.setEnabled(self.engine.is_some() && !inspection);
        let can_send = self.can_send();
        let running = self.streaming();
        if self.views.steer.isHidden() == running {
            let offset = if running { -STEER_BUTTON_SPACE } else { STEER_BUTTON_SPACE };
            let shifted: [&NSView; 3] = [&self.views.yolo, &self.views.stop, &self.views.yolo_fill];
            for view in shifted {
                let mut origin = view.frame().origin;
                origin.x += offset;
                view.setFrameOrigin(origin);
            }
            self.views.steer.setHidden(!running);
        }
        self.update_composer_layout();
        self.views.send.setEnabled(can_send);
        let send_label = match self.attachment_upload_percent {
            Some(percent) => format!("{percent}%"),
            None if running => "Queue".into(),
            None => "Send".into(),
        };
        self.views.send.setTitle(&NSString::from_str(&send_label));
        self.views.steer.setEnabled(can_send && running);
        self.views.attach.setEnabled(ready && !inspection && !self.archived && self.attachment_upload_percent.is_none());
        self.views
            .clear_attachments
            .setHidden(self.attachments.is_empty());
        self.views.clear_attachments.setEnabled(self.attachment_upload_percent.is_none());
        self.views.queue.setEnabled(ready && !inspection && self.active_thread.is_some() && self.codex_writer.is_none());
        let send_color = if can_send {
            brand(0x2c7459)
        } else {
            NSColor::controlBackgroundColor()
        };
        self.views.send_fill.setFillColor(&send_color);
        let text_color = if can_send {
            NSColor::whiteColor()
        } else {
            NSColor::disabledControlTextColor()
        };
        self.views.send.setContentTintColor(Some(&text_color));
        self.views.goal.setEnabled(ready && !inspection && !self.archived && self.codex_writer.is_none());
        self.views.plan.setHidden(self.plan.is_empty());
        let goal_status = self
            .goal
            .as_ref()
            .map(|goal| goal.status.as_str())
            .unwrap_or("No goal");
        self.views
            .goal
            .setToolTip(Some(&NSString::from_str(&format!("Goal · {goal_status}"))));
        // An active goal tints the target icon instead of a "Goal •" title.
        let goal_tint = if goal_status == "active" {
            NSColor::controlAccentColor()
        } else {
            NSColor::secondaryLabelColor()
        };
        self.views.goal.setContentTintColor(Some(&goal_tint));
        if let Some(item) = self.views.goal.itemAtIndex(2) {
            let attached = self.engine.as_ref().and_then(Engine::owner_workspace).is_some();
            let codex_chat = self.active_thread.as_deref().map_or_else(
                || self.selected_model().is_none_or(|model| !model.id.starts_with(CLAUDE_MODEL_PREFIX)),
                |thread| !claude_store::is_thread(thread),
            );
            let idle_codex_chat = codex_chat && self.goal.is_none() && !self.waiting && !self.streaming();
            item.setEnabled(!attached || idle_codex_chat);
        }
        for index in [1, 3, 4, 5, 6] {
            if let Some(item) = self.views.goal.itemAtIndex(index) {
                item.setEnabled(self.goal.is_some());
            }
        }
        self.views.git.setEnabled(ready);
        self.views.stop.setEnabled(running && !inspection);
        self.views.review.setEnabled(
            local && ready && self.active_thread.is_some() && !self.streaming() && !self.archived && self.codex_writer.is_none(),
        );
        self.show_message_edit();
        // Paging icons only appear when there is another page to show.
        self.views
            .older_history
            .setHidden(!(ready && self.has_earlier_history()));
        self.views
            .newer_history
            .setHidden(!(ready && !self.showing_live_history()));
        self.views
            .latest_history
            .setHidden(!(ready && !self.showing_live_history()));
        self.views.browse.setEnabled(local && ready);
        self.views
            .new
            .setEnabled(ready && !inspection && !self.archived);
        self.views.projects.setEnabled(local && ready);
        self.views.project_actions.setEnabled(ready && !self.managed_jobs_busy);
        let show_jobs = inspection && !local;
        if let Some(item) = self.views.project_actions.itemAtIndex(20) {
            item.setHidden(local || inspection);
        }
        if let Some(item) = self.views.project_actions.itemAtIndex(17)
            && item.isHidden() == show_jobs
        {
            item.setHidden(!show_jobs);
            for index in [18, 19] {
                if let Some(item) = self.views.project_actions.itemAtIndex(index) {
                    item.setHidden(!show_jobs);
                }
            }
            if !local {
                for index in 1..=19 {
                    if let Some(item) = self.views.project_actions.itemAtIndex(index) {
                        item.setEnabled(if inspection { matches!(index, 17..=19) } else { !matches!(index, 1..=5 | 10 | 15 | 17..=19) });
                    }
                }
            }
        }
        self.views.search.setEnabled(ready);
        self.views.chat_scope.setEnabled(ready);
        self.views.archives.setEnabled(ready);
        self.views.pinned_filter.setEnabled(ready);
        self.views
            .chat_context
            .setEnabled(ready && self.pending_chat_quote.is_none() && self.views.chat_context.numberOfItems() > 1);
        self.views.threads.set_actions_enabled(ready);
        let editing = self.sidebar_open.is_none();
        if self.views.input.isEditable() != editing {
            self.views.input.setEditable(editing);
        }
        self.show_chat_action_button();
        self.views
            .load_models
            .setEnabled(ready && !inspection && self.loading_models.is_none());
        self.views
            .models
            .setEnabled(ready && !self.models.is_empty());
        self.views.efforts.setEnabled(
            ready
                && self
                    .selected_model()
                    .is_some_and(|model| !model.efforts.is_empty()),
        );
        self.views.speed.setEnabled(can_send && !self.streaming());
    }

    fn update_composer_layout(&self) {
        let width = self.views.chat_surface.bounds().size.width;
        let steer_width = if self.views.steer.isHidden() { 0. } else { STEER_BUTTON_SPACE };
        self.views.composer_layout.update(width - steer_width);
    }

    fn can_send(&self) -> bool {
        let local_ready = self.chat.options.model.as_deref().filter(|id| is_local_ollama_model(id))
            .is_none_or(|id| self.models.iter().any(|model| model.id == id));
        let codex_ready = self.codex_down.is_none()
            && self.owner_accounts.is_none_or(|status| {
                !matches!(status.codex, ProviderAccount::Unavailable | ProviderAccount::NotConfigured)
            });
        let claude = self.chat.thread.as_deref().is_some_and(claude_store::is_thread)
            || self.chat.options.model.as_deref().is_some_and(|model| model.starts_with(CLAUDE_MODEL_PREFIX))
            || (self.chat.automatic_model() && self.quota_focus().0 == QuotaProvider::Claude);
        self.connected
            && !self.inspection_only()
            && !self.waiting
            && self.sidebar_open.is_none()
            && self.attachment_upload_percent.is_none()
            && !self.archived
            && self.codex_writer.is_none()
            && self.chat.thread == self.active_thread
            && local_ready
            && !matches!(self.provider_status.as_deref(), Some(CODEX_RECONNECTING | CLAUDE_OWNER_RECOVERING))
            && (codex_ready || claude)
    }

    fn inspection_only(&self) -> bool {
        self.engine.as_ref().is_some_and(Engine::owner_inspection_only)
    }

    fn streaming(&self) -> bool {
        self.active_thread
            .as_ref()
            .is_some_and(|thread| self.chat_statuses.running.contains(thread))
    }

    fn claude_available(&self) -> bool {
        self.models
            .iter()
            .any(|model| model.id.starts_with(CLAUDE_MODEL_PREFIX))
    }

    /// Which provider's usage the meter shows: Claude for a Claude chat or a
    /// new chat with a Claude model selected, otherwise Codex. For Claude it
    /// also names the selected model, whose own weekly limit may apply.
    fn quota_focus(&self) -> (QuotaProvider, Option<&str>) {
        let claude_model = self
            .selected_model()
            .filter(|model| model.id.starts_with(CLAUDE_MODEL_PREFIX));
        let claude_chat = self.chat
            .thread
            .as_deref()
            .is_some_and(claude_store::is_thread);
        if claude_model.is_some() || (claude_chat && self.chat.handoff.is_none()) {
            (
                QuotaProvider::Claude,
                claude_model.map(|model| model.name.as_str()),
            )
        } else {
            (QuotaProvider::Codex, None)
        }
    }

    fn can_refresh_quota(&self) -> bool {
        if !self.connected || self.quota_loading {
            return false;
        }
        if let Some(status) = self.owner_quota {
            return matches!(status.codex, UsageState::Ready | UsageState::RefreshFailed)
                || status.claude != UsageState::NotConfigured;
        }
        self.account != "Workspace owner" && (self.account == "ChatGPT" || self.claude_available())
    }

    fn refresh_quota(&mut self) {
        if !self.can_refresh_quota() {
            return;
        }
        let sent = self
            .engine
            .as_ref()
            .is_some_and(|engine| engine.send(Action::ReadQuota).is_ok());
        self.quota_loading = sent;
        self.quota_failed = !sent;
        self.show_quota();
    }

    fn clear_quota(&mut self) {
        self.quota = None;
        self.owner_quota = None;
        self.quota_loading = false;
        self.quota_failed = false;
    }

    fn clear_owner_accounts(&mut self) {
        self.owner_accounts = None;
        self.login_request = false;
        self.login_browser_open = false;
        self.claude_signed_in = None;
    }

    fn owner_codex_action(&self) -> (&'static str, Option<Action>) {
        if !self.connected {
            return ("Codex Account · Owner disconnected", None);
        }
        let Some(status) = self.owner_accounts else {
            return ("Codex Account · Unavailable", None);
        };
        if self.login_request || status.codex_busy {
            return ("Updating Codex Account…", None);
        }
        if status.codex_browser_open {
            return if status.can_cancel_codex {
                ("Cancel Codex Sign-In", Some(Action::CancelLogin))
            } else {
                ("Codex Sign-In Open in Another Window", None)
            };
        }
        let (title, action) = match status.codex {
            ProviderAccount::SignedOut => ("Sign In to Codex…", Some(Action::BeginLogin)),
            ProviderAccount::ChatGpt => ("Sign Out of Codex (ChatGPT)…", Some(Action::Logout)),
            ProviderAccount::ApiKey => ("Sign Out of Codex (API Key)…", Some(Action::Logout)),
            ProviderAccount::Configured => ("Sign Out of Codex…", Some(Action::Logout)),
            ProviderAccount::NotConfigured => ("Codex Account · Not configured", None),
            _ => ("Codex Account · Unavailable", None),
        };
        (title, action.filter(|_| self.chat_statuses.running.is_empty()))
    }

    fn owner_account_menu_item(&self, item: &NSMenuItem) -> bool {
        let Some(action) = item.action() else { return false };
        if action == sel!(accountAction:) {
            let (title, action) = self.owner_codex_action();
            item.setTitle(&NSString::from_str(title));
            return action.is_some();
        }
        let status = self.owner_accounts.filter(|_| self.connected);
        if action == sel!(restartCodex:) {
            return status.is_some_and(|status| status.codex == ProviderAccount::Unavailable && !status.codex_busy);
        }
        if action == sel!(claudeSignIn:) {
            let (title, enabled) = match status {
                Some(status) if status.claude_busy => ("Updating Claude Account…", false),
                Some(status) if status.can_cancel_claude => ("Cancel Claude Sign-In", true),
                Some(status) if status.claude_browser_open => ("Claude Sign-In Open in Another Window", false),
                Some(status) => ("Sign In to Claude…", matches!(status.claude, ProviderAccount::SignedOut | ProviderAccount::Unavailable)),
                None => ("Sign In to Claude…", false),
            };
            item.setTitle(&NSString::from_str(title));
            return enabled;
        }
        if action == sel!(claudeSignOut:) {
            return status.is_some_and(|status| status.claude == ProviderAccount::SignedIn && !status.claude_busy && !status.claude_browser_open);
        }
        if action == sel!(claudeStatus:) {
            let title = match status.map(|status| status.claude) {
                Some(ProviderAccount::SignedIn) => "Claude Account Status · Signed In",
                Some(ProviderAccount::SignedOut) => "Claude Account Status · Signed Out",
                Some(ProviderAccount::NotConfigured) => "Claude Account Status · Not configured",
                _ => "Claude Account Status · Unavailable",
            };
            item.setTitle(&NSString::from_str(title));
            return status.is_some_and(|status| status.claude != ProviderAccount::NotConfigured
                && !status.claude_busy && !status.claude_browser_open);
        }
        true
    }

    fn has_quota_account(&self, provider: QuotaProvider) -> bool {
        match provider {
            QuotaProvider::Claude => self.claude_signed_in != Some(false),
            QuotaProvider::Codex => self.account == "ChatGPT",
        }
    }

    fn show_quota(&self) {
        let quota = &self.views.quota;
        let snapshot = self.quota.as_ref();
        // A tile shows for each provider with an account; with neither, keep
        // both so the row explains how to sign in.
        let any = quota.tiles.iter().any(|tile| self.has_quota_account(tile.provider));
        let mut x = 14.;
        for tile in &quota.tiles {
            let visible = if let Some(status) = self.owner_quota {
                status.for_provider(tile.provider) != UsageState::NotConfigured
            } else {
                self.account == "Workspace owner" || !any || self.has_quota_account(tile.provider)
            };
            tile.set_hidden(!visible);
            if !visible {
                continue;
            }
            tile.place(x);
            x += QuotaTile::WIDTH;
            let summary = snapshot.and_then(|snapshot| snapshot.summary_for(tile.provider, None));
            let left = summary.map(|(_, value)| 100 - value.used_percent.min(100));
            let name = if self.demo { "Demo" } else { tile.provider.name() };
            let mut tip = match left {
                Some(left) => format!("{name} plan · {left}% left"),
                None => format!("{name} plan quota not reported"),
            };
            if let Some((label, window)) = summary {
                tip.push_str(&format!(" · closest limit: {label}"));
                if let Some(time) = reset_time(window) {
                    tip.push_str(&format!(" · resets {time}"));
                }
            }
            tip.push_str(". Click for details.");
            tile.show(left, &tip);
        }
        self.show_quota_details();
    }

    fn show_quota_details(&self) {
        let quota = &self.views.quota;
        let provider = quota.provider;
        let prefix = if self.demo { "Demo " } else { "" };
        quota.heading.setStringValue(&NSString::from_str(&format!(
            "{prefix}{} plan quota",
            provider.name(),
        )));
        let mut rows = Vec::new();
        if let Some(snapshot) = &self.quota {
            for (_, bucket) in snapshot.buckets_for(provider) {
                let windows: Vec<_> =
                    [("Primary", bucket.primary), ("Secondary", bucket.secondary)]
                        .into_iter()
                        .filter_map(|(name, window)| window.map(|window| quota_line(name, window)))
                        .collect();
                if !windows.is_empty() {
                    rows.push(format!("{}\n{}", bucket.label, windows.join("\n")));
                }
            }
        }
        let owner_status = self.owner_quota.map(|status| status.for_provider(provider));
        let refresh_failed = self.quota_failed || owner_status == Some(UsageState::RefreshFailed);
        let message = if !self.connected {
            if self.account == "Workspace owner" {
                "Workspace owner disconnected."
            } else {
                "App Server disconnected."
            }
        } else if let Some(status) = owner_status {
            match status {
                UsageState::SignedOut => match provider {
                    QuotaProvider::Claude => "Sign in to Claude to see your plan quota.",
                    QuotaProvider::Codex => "Sign in to ChatGPT to see your plan quota.",
                },
                UsageState::NoPlan => "This Codex account does not report ChatGPT plan quota.",
                UsageState::NotConfigured | UsageState::Unavailable => "Provider quota is unavailable.",
                UsageState::Refreshing => "Refreshing quota…",
                UsageState::RefreshFailed => "Quota refresh failed.",
                UsageState::Ready if self.quota_failed => "Quota refresh failed.",
                UsageState::Ready if rows.is_empty() => "No usage window was reported.",
                UsageState::Ready => "",
            }
        } else if self.account == "Workspace owner" && !self.quota_failed {
            "Reading quota from the workspace owner…"
        } else if self.quota_loading {
            "Refreshing quota…"
        } else if self.quota_failed {
            "Quota refresh failed."
        } else if !self.has_quota_account(provider) {
            match provider {
                QuotaProvider::Claude => "Sign in to Claude to see your plan quota.",
                QuotaProvider::Codex => "Sign in to ChatGPT to see your plan quota.",
            }
        } else if rows.is_empty() {
            match provider {
                QuotaProvider::Claude => {
                    "Claude Code has not reported plan usage yet. Refresh to try again."
                }
                QuotaProvider::Codex => "No usage window was reported.",
            }
        } else {
            ""
        };
        if !message.is_empty() {
            let message = if refresh_failed && self.connected && !rows.is_empty() {
                format!("{message} Showing the last reported values.")
            } else {
                message.into()
            };
            if owner_status.is_some() {
                rows.insert(0, message);
            } else {
                rows.push(message);
            }
        }
        quota
            .details
            .setString(&NSString::from_str(&rows.join("\n\n")));
        quota.refresh.setEnabled(self.can_refresh_quota());
    }

    fn fetch_models(&mut self, user_requested: bool) {
        if self.loading_models.is_some()
            || !self
                .engine
                .as_ref()
                .is_some_and(|engine| engine.send(Action::ListModels).is_ok())
        {
            return;
        }
        self.loading_models = Some(user_requested);
        if user_requested {
            self.status("Loading models…");
        }
    }

    fn selected_model(&self) -> Option<&ModelChoice> {
        let index = usize::try_from(self.views.models.indexOfSelectedItem())
            .ok()?
            .checked_sub(1)?;
        self.models.get(index)
    }

    fn update_efforts(&self) {
        self.views.efforts.removeAllItems();
        self.views
            .efforts
            .addItemWithTitle(&NSString::from_str("Effort"));
        if let Some(model) = self.selected_model() {
            for effort in &model.efforts {
                self.views
                    .efforts
                    .addItemWithTitle(&NSString::from_str(effort));
            }
        }
    }

    fn update_speed(&self, selected: Option<&str>) {
        let tiers = self.selected_model().map_or(&[][..], |model| model.service_tiers.as_slice());
        let speed = &self.views.speed;
        speed.setHidden(tiers.is_empty());
        self.views.message_label.setHidden(!tiers.is_empty());
        speed.removeAllItems();
        if tiers.is_empty() {
            return;
        }
        speed.addItemWithTitle(&NSString::from_str("Speed"));
        if let Some(default) = speed.itemAtIndex(0) {
            default.setToolTip(Some(&NSString::from_str("Use the chat’s default speed")));
        }
        speed.addItemWithTitle(&NSString::from_str("Standard"));
        for (index, tier) in tiers.iter().enumerate() {
            let name = NSString::from_str(&tier.name);
            let title = if speed.indexOfItemWithTitle(&name) >= 0 {
                NSString::from_str(&format!("{} ({})", tier.name, tier.id))
            } else {
                name
            };
            speed.addItemWithTitle(&title);
            if !tier.description.is_empty() && let Some(item) = speed.itemAtIndex(index as isize + 2) {
                item.setToolTip(Some(&NSString::from_str(&tier.description)));
            }
        }
        let index = match selected {
            Some("default") => 1,
            Some(id) => tiers.iter().position(|tier| tier.id == id).map_or(0, |index| index as isize + 2),
            None => 0,
        };
        speed.selectItemAtIndex(index);
    }

    fn turn_options(&self) -> TurnOptions {
        let Some(model) = self.selected_model() else {
            return TurnOptions::default();
        };
        let effort = usize::try_from(self.views.efforts.indexOfSelectedItem())
            .ok()
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| model.efforts.get(index))
            .cloned();
        let service_tier = match self.views.speed.indexOfSelectedItem() {
            1 => Some("default".into()),
            index if index >= 2 => model.service_tiers.get(index as usize - 2).map(|tier| tier.id.clone()),
            _ => None,
        };
        TurnOptions { model: Some(model.id.clone()), effort, service_tier }
    }

    fn new_chat_model(&self) -> Option<usize> {
        let preferred = preferred_new_chat_model();
        let now = jiff::Timestamp::now().as_second();
        new_chat_model(&self.models, preferred.as_deref(), |model| {
            let claude = model.filter(|model| model.id.starts_with(CLAUDE_MODEL_PREFIX));
            let provider = if claude.is_some() { QuotaProvider::Claude } else { QuotaProvider::Codex };
            let available = match provider {
                QuotaProvider::Claude => self.claude_signed_in != Some(false),
                QuotaProvider::Codex => self.codex_down.is_none(),
            };
            self.connected
                && available
                && self.owner_quota.is_none_or(|status| matches!(
                    status.for_provider(provider),
                    UsageState::Ready | UsageState::Refreshing | UsageState::RefreshFailed
                ))
                && self.quota.as_ref().is_some_and(|quota| {
                    quota.has_remaining(provider, claude.map(|model| model.name.as_str()), now)
                })
        })
    }

    fn apply_chat_model(&self) {
        let tab = &self.chat;
        let options = tab.handoff.as_ref().map_or(&tab.options, |handoff| &handoff.options);
        let selected = options
            .model
            .as_ref()
            .filter(|id| {
                tab.handoff.is_some() || tab.thread.as_deref().is_none_or(|thread| {
                    claude_store::is_thread(thread) == id.starts_with(CLAUDE_MODEL_PREFIX)
                })
            })
            .and_then(|id| self.models.iter().position(|model| &model.id == id))
            .or_else(|| {
                tab.automatic_model().then(|| self.new_chat_model()).flatten()
            });
        let wants_local = options.model.as_deref().is_some_and(is_local_ollama_model)
            || (tab.automatic_model()
                && preferred_new_chat_model().as_deref().is_some_and(is_local_ollama_model));
        let unavailable_title = NSString::from_str("Local Ollama unavailable");
        let mut unavailable = self.views.models.indexOfItemWithTitle(&unavailable_title);
        if wants_local && selected.is_none() && unavailable < 0 {
            self.views.models.addItemWithTitle(&unavailable_title);
            self.views.models.setAutoenablesItems(false);
            unavailable = self.views.models.indexOfItemWithTitle(&unavailable_title);
            if let Some(item) = self.views.models.itemAtIndex(unavailable) {
                item.setEnabled(false);
            }
        }
        let index = selected.map_or_else(
            || if wants_local && unavailable >= 0 { unavailable } else { 0 },
            |index| index as isize + 1,
        );
        self.views.models.selectItemAtIndex(index);
        self.update_efforts();
        self.update_speed(options.service_tier.as_deref());
        if let Some(index) = self.selected_model().and_then(|model| {
            options
                .effort
                .as_ref()
                .and_then(|effort| model.efforts.iter().position(|value| value == effort))
        }) {
            self.views.efforts.selectItemAtIndex(index as isize + 1);
        }
        self.show_quota();
        self.show_status();
    }

    /// Saved Codex chats in this project, other than the one on screen.
    fn other_chats(&self) -> impl Iterator<Item = &ThreadSummary> {
        let current = self.chat.thread.as_deref();
        self.current_project_threads()
            .iter()
            .filter(move |thread| {
                !self.archived && Some(thread.id.as_str()) != current && !claude_store::is_thread(&thread.id)
            })
            .take(CHAT_CONTEXT_LIMIT)
    }

    fn show_chat_context(&self) {
        let menu = &self.views.chat_context;
        menu.removeAllItems();
        menu.addItemWithTitle(&NSString::from_str("Chat Context"));
        for (index, tab) in self.other_chats().enumerate() {
            let title = NSString::from_str(&tab.title);
            if menu.indexOfItemWithTitle(&title) >= 0 {
                menu.addItemWithTitle(&NSString::from_str(&format!(
                    "{} ({})",
                    tab.title,
                    index + 1
                )));
            } else {
                menu.addItemWithTitle(&title);
            }
        }
    }

    fn editor_prompt(&self) -> Prompt {
        Prompt {
            text: self.views.input.string().to_string(),
            attachments: self.attachments.clone(),
        }
    }

    fn can_draft_follow_up(&self) -> bool {
        self.connected
            && !self.waiting
            && !self.archived
            && !self.inspection_only()
            && !self.streaming()
            && self.showing_live_history()
            && self.chat.thread.is_some()
            && self.chat.thread == self.active_thread
            && self.views.input.string().length() == 0
            && self.attachments.is_empty()
    }

    fn start_follow_up_draft(&mut self, preview: bool) {
        if !self.can_draft_follow_up() || self.follow_up_request.is_some() {
            return;
        }
        let Some(excerpt) = self.transcript.follow_up_excerpt() else { return };
        if preview && self.follow_up_suggestion.as_ref().is_some_and(|(source, _)| source == &excerpt) {
            return;
        }
        if !preview && let Some((_, text)) = self.follow_up_suggestion.take_if(|(source, _)| source == &excerpt) {
            self.fill_follow_up(text);
            return;
        }
        let Some(thread) = self.active_thread.clone() else { return };
        let request = NEXT_FOLLOW_UP_REQUEST.fetch_add(1, Ordering::Relaxed);
        let action = Action::DraftFollowUp {
            thread,
            workspace: self.chat.workspace.clone(),
            excerpt: excerpt.clone(),
            recipient: crate::engine::FollowUpRecipient::Window(request),
        };
        let sent = if preview {
            self.engine.as_ref().is_some_and(|engine| engine.send(action).is_ok())
        } else {
            self.request(action, "Drafting a follow-up…")
        };
        if sent {
            self.follow_up_request = Some((request, preview, excerpt));
        }
    }

    fn finish_follow_up_draft(&mut self, request: u64, result: Result<String, crate::engine::NativeSendError>) {
        let Some((_, preview, excerpt)) = self.follow_up_request.take_if(|pending| pending.0 == request) else {
            return;
        };
        if !self.can_draft_follow_up() || self.transcript.follow_up_excerpt().as_deref() != Some(&excerpt) {
            if !preview && self.status_text.borrow().as_str() == "Drafting a follow-up…" {
                self.status("Follow-up draft dismissed");
            }
            return;
        }
        match result {
            Ok(text) if preview => self.follow_up_suggestion = Some((excerpt, text)),
            Ok(text) => self.fill_follow_up(text),
            Err(_) if !preview => self.status("No follow-up draft available"),
            Err(_) => {}
        }
    }

    fn fill_follow_up(&self, text: String) {
        self.views.input.setString(&NSString::from_str(&text));
        self.presentation_window().makeFirstResponder(Some(&self.views.input));
        self.views.input.setSelectedRange(NSRange::new(text.encode_utf16().count(), 0));
        self.status("Follow-up ready to edit");
    }

    fn finish_chat_quote(&mut self) -> bool {
        if self.pending_chat_quote.take() != Some(self.chat.id) {
            return false;
        }
        self.waiting = false;
        true
    }

    fn add_attachments(&mut self, files: Vec<PathBuf>) {
        if self.inspection_only() || self.archived || self.attachment_upload_percent.is_some() {
            return;
        }
        for path in files.into_iter().map(window_composer::viewable_attachment) {
            if self.attachments.len() == ATTACHMENT_LIMIT {
                self.notice("The draft already has eight attachments.");
                break;
            }
            if !self.attachments.contains(&path) {
                self.attachments.push(path);
            }
        }
        self.show_attachments();
    }

    fn show_attachments(&self) {
        self.views.attachment_strip.update(&self.attachments);
    }

    fn restore_unsent_prompt(&mut self) -> bool {
        let Some((prompt, _)) = self.pending_prompt.take() else {
            return false;
        };
        let draft = self.views.input.string().to_string();
        let restored = if draft.is_empty() {
            prompt.text
        } else if prompt.text.is_empty() {
            draft
        } else {
            format!("{}\n\n{draft}", prompt.text)
        };
        self.views.input.setString(&NSString::from_str(&restored));
        let sources = std::mem::take(&mut self.pending_attachment_sources);
        let attachments = if sources.is_empty() { prompt.attachments } else { sources };
        for file in attachments {
            if !self.attachments.contains(&file) && self.attachments.len() < ATTACHMENT_LIMIT {
                self.attachments.push(file);
            }
        }
        self.show_attachments();
        true
    }

    fn submit(&mut self, how: Submit) {
        if !self.can_send() {
            return;
        }
        let prompt = self.editor_prompt();
        if prompt.is_empty() {
            return;
        }
        if prompt.text.trim() == "/compact" {
            if !prompt.attachments.is_empty() {
                self.status("Remove attachments before running /compact.");
            } else if self.compact_chat(self.active_thread.clone()) {
                self.clear_editor();
            }
            return;
        }
        // Claude Code's sign-in can't run inside a chat; typing it starts the
        // same browser sign-in as Account › Sign In to Claude….
        if prompt.attachments.is_empty()
            && matches!(
                prompt.text.trim(),
                "/login" | "claude auth login" | "claude login"
            )
            && self.quota_focus().0 == QuotaProvider::Claude
        {
            if self.request(
                Action::ClaudeAccount(ClaudeAccountChange::SignIn),
                "Opening Claude sign-in…",
            ) {
                self.views.input.setString(&NSString::from_str(""));
            }
            return;
        }
        if prompt.text.len() > INPUT_LIMIT {
            let size = format!(
                "This message is {} KB. Kraken sends up to {} KB of text at a time.",
                prompt.text.len().div_ceil(1024),
                INPUT_LIMIT / 1024
            );
            self.status("Message too long to send");
            let alert = NSAlert::new(self.views.input.mtm());
            alert.setMessageText(&NSString::from_str("Message too long"));
            alert.setInformativeText(&NSString::from_str(&format!(
                "{size} Your draft is still in the composer. Shorten it, or save the text to a file and attach it."
            )));
            alert.runModal();
            return;
        }
        if !self.stage_skill_use(&prompt, how) {
            self.dispatch(prompt, how);
        }
    }

    fn clear_editor(&mut self) {
        self.views.input.setString(&NSString::from_str(""));
        self.attachments.clear();
        self.show_attachments();
    }

    fn dispatch(&mut self, prompt: Prompt, how: Submit) {
        if self.projects.remote_host().is_some() && !prompt.attachments.is_empty() {
            self.upload_attachments(prompt, how);
            return;
        }
        self.dispatch_prompt(prompt, how);
    }

    fn upload_attachments(&mut self, mut prompt: Prompt, how: Submit) {
        let Some(socket) = self.owner_link.as_ref().map(|link| link.socket().to_owned()) else {
            self.notice("Reconnect to the chat owner, then send again to retry the attachments.");
            return;
        };
        let workspace = self.projects.current().to_owned();
        let chat = self.chat.id;
        let draft = self.editor_prompt();
        let target = Arc::clone(&self.attachment_target);
        self.attachment_upload_percent = Some(0);
        self.status("Uploading attachments…");
        std::thread::spawn(move || {
            use kraken::desktop_bridge::{Operation, Reply, attachment, call};
            use std::io;
            let result = (|| -> io::Result<Vec<PathBuf>> {
                let Reply::Hello { engine } = call(&socket, Operation::OwnerHello { workspace: workspace.clone() })? else {
                    return Err(io::Error::other("The workspace owner is unavailable."));
                };
                let count = prompt.attachments.len() as u64;
                prompt.attachments.iter().enumerate().map(|(index, path)| {
                    if attachment::is_stored(&workspace, path) {
                        return Ok(path.clone());
                    }
                    let mut last = None;
                    attachment::upload(&socket, &workspace, &engine, path, |sent, total| {
                        let fraction = if total == 0 { 100 } else { 100 * sent / total };
                        let percent = ((100 * index as u64 + fraction) / count) as u8;
                        if last == Some(percent) { return Ok(()); }
                        last = Some(percent);
                        let current = window_workspace_transfer::on_main(&target, move |controller| {
                            let mut current = false;
                            controller.update(|state| {
                                current = state.chat.id == chat;
                                if current { state.attachment_upload_percent = Some(percent); }
                            });
                            current
                        })?;
                        if current { Ok(()) } else { Err(io::ErrorKind::Interrupted.into()) }
                    })
                }).collect()
            })();
            let _ = window_workspace_transfer::on_main(&target, move |controller| {
                controller.update(|state| {
                    state.attachment_upload_percent = None;
                    let editor = state.editor_prompt();
                    if state.chat.id != chat || editor.text != draft.text || editor.attachments != draft.attachments {
                        state.status("Draft changed during upload. Send again when ready.");
                        return;
                    }
                    match result {
                        Ok(paths) if state.can_send() => {
                            let sources = std::mem::replace(&mut prompt.attachments, paths);
                            state.dispatch_prompt(prompt, how);
                            if state.waiting && state.pending_prompt.is_some() {
                                state.pending_attachment_sources = sources;
                            }
                        }
                        Ok(_) => state.status("The chat became unavailable. Send again to retry."),
                        Err(error) => state.notice(&format!("Attachment upload failed. Your draft is still here. Send again to retry. {error}")),
                    }
                });
            });
        });
    }

    fn dispatch_prompt(&mut self, prompt: Prompt, how: Submit) {
        let options = self.turn_options();
        if let Some(handoff) = &self.chat.handoff
            && (!self.can_review_model(&handoff.review.model)
                || (handoff.review.hosted.is_some() && handoff.review.hosted != self.hosted_codex_provider)
                || !handoff.review.matches(
                    self.active_thread.as_deref(), self.projects.current(), options.model.as_deref(),
                ))
        {
            self.invalidate_handoff();
            self.notice("Choose the destination model again. Your draft is still here.");
            return;
        }
        if self.active_thread.is_none()
            && (self.chat.options.model.is_some() || self.views.models.indexOfSelectedItem() > 0)
            && self.selected_model().is_none()
        {
            self.notice("Choose an available model for this draft.");
            return;
        }
        let steer = how == Submit::Steer;
        let mode = self.streaming().then_some(if steer {
            Followup::Steer
        } else {
            Followup::Queue
        });
        if steer && mode.is_none() {
            return;
        }
        let (action, status) =
            if let (Some(mode), Some(thread)) = (mode, self.active_thread.clone()) {
                (
                    Action::Followup {
                        thread,
                        prompt: prompt.clone(),
                        mode,
                        id: NSUUID::UUID().UUIDString().to_string(),
                    },
                    if steer { "Steering…" } else { "Queuing…" },
                )
            } else {
                if self.active_thread.is_none()
                    && !self.chat.automatic_model()
                    && let Some(model) = &options.model
                    && !is_local_ollama_model(model)
                {
                    save_preferred_new_chat_model(Some(model));
                }
                let action = if self.model_changes_provider() {
                    let Some(handoff) = &self.chat.handoff else {
                        self.notice("Choose the destination model before sending.");
                        return;
                    };
                    Action::ContinueWithModel {
                        review: handoff.review.clone(),
                        prompt: prompt.clone(),
                        options,
                    }
                } else {
                    Action::Send {
                        workspace: self.projects.current().to_owned(),
                        prompt: prompt.clone(),
                        options,
                    }
                };
                (action, "Working…")
            };
        let switch = match &action {
            Action::ContinueWithModel { review, options, .. } => {
                Some((review.source.clone(), options.clone()))
            }
            _ => None,
        };
        if self.request(action, status) {
            self.pending_attachment_sources.clear();
            self.switching_provider = switch;
            if !self.showing_live_history() {
                self.show_latest_history();
                self.show_text(TranscriptPosition::End);
            }
            self.pending_prompt = Some((prompt, mode));
            self.clear_editor();
            self.waiting = true;
        } else if switch.is_some() {
            self.invalidate_handoff();
        }
    }

    fn show_queue(&self) {
        let menu = &self.views.queue;
        menu.removeAllItems();
        menu.addItemWithTitle(&NSString::from_str(&if self.queue_error.is_some() {
            "Queue unavailable".into()
        } else if self.queue.is_empty() {
            "Queued".into()
        } else {
            format!("Queued · {}", self.queue.len())
        }));
        menu.addItemWithTitle(&NSString::from_str("Refresh Queue"));
        if let Some(error) = &self.queue_error {
            menu.addItemWithTitle(&NSString::from_str(error));
            if let Some(row) = menu.itemAtIndex(2) {
                row.setEnabled(false);
            }
            return;
        }
        for (index, item) in self.queue.iter().enumerate() {
            let title = item
                .preview
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            menu.addItemWithTitle(&NSString::from_str(&format!("Run {} · {title}", index + 1)));
            menu.addItemWithTitle(&NSString::from_str(&format!(
                "Remove {} · {title}",
                index + 1
            )));
        }
    }

    fn refresh_queue(&self) {
        if let (Some(engine), Some(thread)) = (&self.engine, &self.active_thread) {
            let _ = engine.send(Action::ListQueue(thread.clone()));
        }
    }

    fn show_workspace(&self) {
        self.views.projects.removeAllItems();
        for (index, project) in self.projects.entries().iter().enumerate() {
            let title = NSString::from_str(&project.name);
            if self.views.projects.indexOfItemWithTitle(&title) >= 0 {
                self.views
                    .projects
                    .addItemWithTitle(&NSString::from_str(&format!(
                        "{} · {}",
                        project.name,
                        project.folder.display()
                    )));
            } else {
                self.views.projects.addItemWithTitle(&title);
            }
            if project.folder == self.projects.current() {
                self.views.projects.selectItemAtIndex(index as isize);
            }
        }
        let project = self
            .projects
            .entries()
            .iter()
            .find(|project| project.folder == self.projects.current());
        let name = project.map_or("Project", |project| &project.name);
        let folder = self.projects.current().display();
        let (name, location) = match self.projects.remote_host() {
            Some(host) => (name.to_owned(), format!("{host} · {folder}")),
            None => (name.to_owned(), folder.to_string()),
        };
        self.views.project_name.setStringValue(&NSString::from_str(&name));
        self.views.project_name.setToolTip(Some(&NSString::from_str(&location)));
        self.views.projects.setToolTip(Some(&NSString::from_str(&location)));
    }

    fn show_threads(&self) {
        self.views
            .chat_heading
            .setStringValue(&NSString::from_str(if self.archived {
                "Archives"
            } else if self.pinned_only {
                "Pinned Chats"
            } else {
                "Chats"
            }));
        let placeholder = if self.pinned_only {
            "No pinned chats"
        } else if self.archived {
            "No archived chats"
        } else if !self.search.is_empty() {
            "No matching chats"
        } else {
            "No chats yet"
        };
        self.views.threads.update(self, placeholder);
    }

    fn current_project_threads(&self) -> &[ThreadSummary] {
        self.all_project_chats.as_ref().map_or(self.threads.as_slice(), |all| all.project_rows(self.projects.current()))
    }

    fn current_project_threads_mut(&mut self) -> Option<&mut Vec<ThreadSummary>> {
        match &mut self.all_project_chats {
            Some(all) => all.project_rows_mut(self.projects.current()),
            None => Some(&mut self.threads),
        }
    }

    fn sidebar_thread(&self, index: usize) -> Option<(&Path, &ThreadSummary)> {
        match &self.all_project_chats {
            Some(all) => all.rows().nth(index).map(|(project, row)| (project.folder.as_path(), row)),
            None => self.threads.get(index).map(|row| (self.projects.current(), row)),
        }
    }

    fn remember_started_chat(&mut self, thread: &str) {
        if self.archived
            || self.pinned_only
            || !self.search.is_empty()
            || self.chat.thread.as_deref() != Some(thread)
        {
            return;
        }
        let row = ThreadSummary {
            id: thread.to_owned(),
            title: self.chat.title.clone(),
            pinned: false,
            updated_at: None,
            codex_handoff: None,
        };
        let rows = match &mut self.all_project_chats {
            Some(all) => all.project_rows_mut(&self.chat.workspace),
            None => Some(&mut self.threads),
        };
        if let Some(rows) = rows && !rows.iter().any(|saved| saved.id == thread) {
            rows.push(row);
        }
    }

    fn open_file_reference(&mut self, reference: FileReference) {
        let status = if crate::workspace_file::is_image_path(&reference.path) {
            "Opening workspace image…"
        } else {
            "Reading workspace file…"
        };
        if self.file_preview_target.is_none()
            && self.request(
                Action::PreviewFile {
                    workspace: self.projects.current().to_owned(),
                    reference,
                },
                status,
            )
        {
            self.file_preview_target = Some((self.chat.id, self.active_thread.clone()));
        }
    }

    fn accept_file_preview(&mut self) -> bool {
        self.file_preview_target.take().is_some_and(|(chat, thread)| {
            chat == self.chat.id && thread == self.active_thread
        })
    }

    fn history_transcript(&self) -> &Transcript {
        self.loaded_history(self.history_index)
            .expect("the selected transcript page is loaded")
    }

    fn loaded_history(&self, index: usize) -> Option<&Transcript> {
        if index == 0 {
            Some(&self.transcript)
        } else {
            self.earlier_pages.get(index - 1).map(|entry| &entry.0)
        }
    }

    fn older_history_location(&self) -> Option<(&str, Option<&str>)> {
        self.older_history_after(self.history_index)
    }

    fn older_history_after(&self, index: usize) -> Option<(&str, Option<&str>)> {
        let (thread, cursor) = if index == 0 {
            (self.history_origin.as_deref()?, self.first_page_cursor.as_deref())
        } else {
            let (_, cursor, owner) = self.earlier_pages.get(index - 1)?;
            (owner.as_str(), cursor.as_deref())
        };
        if let Some(cursor) = cursor {
            Some((thread, Some(cursor)))
        } else {
            self.continuations.previous(&self.chat.workspace, thread).map(|previous| (previous, None))
        }
    }

    fn earlier_history_request(&self, index: usize) -> Option<(String, Action)> {
        let (thread, cursor) = self.older_history_after(index)?;
        let active = self.active_thread.clone()?;
        let action = if thread == active {
            Action::OlderHistory { thread: active, cursor: cursor?.to_owned() }
        } else {
            Action::ContinuationHistory {
                active,
                thread: thread.to_owned(),
                workspace: self.chat.workspace.clone(),
                cursor: cursor.map(str::to_owned),
            }
        };
        Some((thread.to_owned(), action))
    }

    fn history_display_page(&self) -> usize {
        let latest = self.history_transcript().display_page_count() - 1;
        self.display_page.get().map_or(latest, |page| page.min(latest))
    }

    fn has_earlier_history(&self) -> bool {
        self.history_display_page() > 0
            || self.history_index < self.earlier_pages.len()
            || self.older_history_location().is_some()
    }

    fn select_history_page(&mut self, page: HistoryPage) {
        self.history_index = page.history;
        let last = self.history_transcript().display_page_count() - 1;
        self.display_page.set((page.display < last).then_some(page.display));
    }

    fn current_history_page(&self) -> HistoryPage {
        HistoryPage { history: self.history_index, display: self.history_display_page() }
    }

    fn scroll_history(&mut self, up: bool) -> bool {
        if self.waiting || !self.connected || self.history_find.is_some() || self.scroll_history_loading.is_some() {
            return false;
        }
        let scroll = &self.views.transcript_scroll;
        let clip = scroll.contentView();
        if up && clip.bounds().origin.y <= clip.documentRect().origin.y + 2. {
            let newer = self.scroll_older_page.unwrap_or_else(|| self.current_history_page());
            let older = if let Some(display) = newer.display.checked_sub(1) {
                HistoryPage { display, ..newer }
            } else if let Some(transcript) = self.loaded_history(newer.history + 1) {
                HistoryPage { history: newer.history + 1, display: transcript.display_page_count() - 1 }
            } else {
                if let Some((_, action)) = self.earlier_history_request(newer.history) {
                    self.waiting = self.request(action, "Loading earlier messages…");
                    self.scroll_history_loading = self.waiting.then_some(newer);
                }
                return self.waiting;
            };
            self.select_history_page(newer);
            self.scroll_older_page = Some(older);
            self.show_text(TranscriptPosition::Prepend);
        } else if !up && at_transcript_end(scroll) && !self.showing_live_history() {
            let current = self.current_history_page();
            let newer = if current.display + 1 < self.history_transcript().display_page_count() {
                HistoryPage { display: current.display + 1, ..current }
            } else if let Some(history) = current.history.checked_sub(1) {
                HistoryPage { history, display: 0 }
            } else {
                return false;
            };
            self.select_history_page(newer);
            self.scroll_older_page = Some(current);
            self.show_text(TranscriptPosition::Append);
        } else {
            return false;
        }
        true
    }

    fn showing_live_history(&self) -> bool {
        self.history_index == 0 && self.display_page.get().is_none()
    }

    fn show_working_row(&self) -> bool {
        self.showing_live_history() && self.streaming()
    }

    fn show_latest_history(&mut self) {
        self.history_index = 0;
        self.scroll_older_page = None;
        self.display_page.set(None);
    }

    fn show_text(&self, position: TranscriptPosition) {
        let latest = self.history_display_page();
        let painted = self.painted_display_page.get();
        let page = if matches!(position, TranscriptPosition::Follow)
            && self.showing_live_history()
            && latest > painted
            && !at_transcript_end(&self.views.transcript_scroll)
        {
            self.display_page.set(Some(painted));
            painted
        } else {
            latest
        };
        show_transcript(
            &self.views.transcript,
            &self.views.transcript_scroll,
            self.projects.current(),
            self.owner_link.as_ref().map(|link| link.socket()),
            (self.history_transcript(), page),
            self.scroll_older_page.and_then(|older| self.loaded_history(older.history).map(|history| (history, older.display))),
            position,
            self.show_working_row(),
        );
        self.painted_display_page.set(page);
        self.update_transcript_jump();
    }

    fn update_transcript_jump(&self) {
        let can_jump = !self.waiting
            && (!self.showing_live_history()
                || (self.transcript.entries().next().is_some()
                    && !at_transcript_end(&self.views.transcript_scroll)));
        if self.views.transcript_jump.isHidden() == can_jump {
            self.views.transcript_jump.setHidden(!can_jump);
        }
    }

    fn reload(&mut self) {
        self.views.threads.select_saved(None);
        self.views.threads.scroll_to_top();
        if self.all_project_chats.is_some() {
            self.all_project_chats = Some(AllProjectChats::new(self.projects.entries()));
            self.request_project_chat_pages();
            self.show_chat_header();
        } else {
            self.fetch_threads(None, false);
        }
    }

    fn load_more_chats(&mut self) {
        if !self.connected || self.waiting || !self.views.threads.is_near_end()
            || (self.demo && self.snapshot.is_some()) {
            return;
        }
        if let Some(all) = &mut self.all_project_chats {
            if all.show_more(self.views.threads.linked_chat_count()) {
                self.show_threads();
            }
            self.request_project_chat_pages();
        } else if let Some(cursor) = self.next_cursor.clone() {
            self.fetch_threads(Some(cursor), false);
        }
    }

    fn request_project_chat_pages(&mut self) {
        if !self.connected || self.all_project_chats.is_none() { return; }
        let catalogs = window_installations::linked_catalogs(self);
        if let (Some(all), Some(engine)) = (&mut self.all_project_chats, &self.engine) {
            all.sync_linked(catalogs);
            all.request_pages(engine, &mut self.project_chat_request, &self.search, self.archived, self.pinned_only, &self.views.threads);
        }
    }

    fn apply_continuation_titles(&self, workspace: &Path, page: &mut crate::engine::ThreadPage) {
        page.rows.retain_mut(|row| {
            if self.continuations.head(workspace, &row.id) != row.id {
                return false;
            }
            if let Some((title, _)) = self.continuations.details(workspace, &row.id) {
                row.title = title.to_owned();
            }
            true
        });
    }

    fn refresh_chats_on_focus(&mut self) {
        if !self.demo && self.connected && !self.waiting && !self.thread_list_expanded
            && self.all_project_chats.is_none() {
            self.fetch_threads(None, true);
        }
    }

    fn fetch_threads(&mut self, cursor: Option<ThreadCursor>, passive: bool) {
        let first_page = cursor.is_none();
        let query = ThreadQuery {
            workspace: self.projects.current().to_owned(),
            search: self.search.clone(),
            archived: self.archived,
            pinned_only: self.pinned_only,
            cursor,
        };
        self.next_cursor = None;
        self.waiting = if passive {
            // A sidebar refresh can arrive after a terminal turn status.
            self.engine.as_ref().is_some_and(|engine| engine.send(Action::List(query)).is_ok())
        } else {
            let status = if first_page { "Loading chats…" } else { "Loading more chats…" };
            self.request(Action::List(query), status)
        };
        self.controls();
    }

    fn reset_thread(&mut self) {
        self.follow_up_request = None;
        self.follow_up_suggestion = None;
        self.invalidate_handoff();
        self.clear_mcp_login();
        self.skill_use = None;
        self.history_find = None;
        self.codex_writer = None;
        self.active_thread = None;
        self.queue.clear();
        self.queue_error = None;
        self.provider_status = None;
        self.show_queue();
        self.goal = None;
        self.plan.clear();
        self.earlier_pages.clear();
        self.scroll_history_loading = None;
        self.show_latest_history();
        self.first_page_cursor = None;
        self.history_origin = None;
        self.transcript.clear();
        self.views.threads.select_saved(None);
        self.show_text(TranscriptPosition::Start);
    }

    fn show_chat_header(&self) {
        let title = self.sidebar_open.as_ref().map_or(self.chat.title.as_str(), |open| open.target.title());
        self.views.chat_loading.show(self.sidebar_open.as_ref());
        self.views.status.setHidden(self.sidebar_open.is_some());
        self.views.back_to_parent.setHidden(self.chat.parent.is_none() || self.sidebar_open.is_some());
        self.views
            .chat_title
            .setStringValue(&NSString::from_str(title));
        let app_title = if self.demo {
            "Kraken Demo"
        } else {
            crate::app_name()
        };
        let window_title = match self.projects.remote_host() {
            Some(host) => format!("{title} — {app_title} · {host}"),
            None => format!("{title} — {app_title}"),
        };
        if self.embedded_chat.is_none() {
            let window = self.presentation_window();
            window.setTitle(&NSString::from_str(&window_title));
            if window != self.views.window {
                window_installations::refresh_chat_owners();
            }
        }
        self.show_threads();
        self.show_chat_context();
    }

    fn save_chat_draft(&mut self) -> bool {
        let draft = self.editor_prompt();
        if draft.text.len() > INPUT_LIMIT {
            self.notice("The draft exceeds 256 KiB. Shorten it before switching chats.");
            self.show_chat_header();
            return false;
        }
        self.chat.draft = draft;
        if !self.chat.automatic_model() && self.selected_model().is_some() {
            self.save_model_options();
        }
        true
    }

    fn persist_chats(&mut self) {
        if self.chats_file.is_some() {
            self.restore_unsent_prompt();
            self.persist_selection();
        }
    }

    fn persist_selection(&mut self) {
        if self.chats_file.is_some() && self.save_chat_draft() {
            self.persist_workspace_selection();
        }
    }

    fn persist_workspace_selection(&self) {
        if let Err(error) = self.write_workspace_selection() {
            eprintln!("Could not save the chat drafts: {error}");
        }
    }

    fn write_workspace_selection(&self) -> std::io::Result<()> {
        let Some(file) = &self.chats_file else { return Ok(()) };
        let workspace = &self.chat.workspace;
        let saved = |chat: &ChatState| SavedTab {
            thread: chat.thread.clone(),
            takeover: chat.takeover.clone(),
            parent: chat.parent.clone(),
            title: Some(chat.title.clone()),
            draft: chat.draft.clone(),
            options: chat.options.clone(),
        };
        // The first entry is the chat on screen; the rest are parked drafts.
        let mut chats = vec![saved(&self.chat)];
        chats.extend(
            self.parked
                .values()
                .filter(|chat| &chat.workspace == workspace && (!chat.draft.is_empty() || chat.takeover.is_some()))
                .map(saved),
        );
        crate::tabs_store::save(file, workspace, &SavedTabs { selected: 0, tabs: chats })
    }

    fn persist_owner_selection(&mut self) {
        if self.engine.as_ref().and_then(Engine::owner_workspace).is_some() {
            self.persist_selection();
        }
    }

    fn finish_startup_selection(&mut self) {
        let Some(startup) = self.startup_selection.take() else { return };
        self.waiting = false;
        if let Some(saved) = startup.saved {
            self.restore_chats(saved);
        }
        if let Some(first) = startup.threads.first() {
            let first = self.continuations.head(self.projects.current(), first);
            if let Some(row) = self.current_project_threads().iter().find(|row| row.id == first).cloned() {
                // Only one chat is on screen; the others are in the sidebar.
                self.open_chat(row);
            } else {
                self.status("The requested thread is outside this workspace's recent threads.");
            }
        }
    }

    fn restore_chats(&mut self, saved: SavedTabs) {
        let folder = self.projects.current().to_owned();
        let Some(chat) = self.read_saved_chats(&folder, saved) else { return };
        self.parked.remove(&chat.key());
        self.chat = chat;
        self.views.input.setString(&NSString::from_str(&self.chat.draft.text));
        self.attachments.clone_from(&self.chat.draft.attachments);
        self.apply_chat_model();
        self.show_attachments();
        self.show_chat_header();
        if let Some(id) = self.chat.thread.clone() {
            self.waiting = self.request(Action::Resume(id), "Restoring chat…");
        }
    }

    fn read_saved_chats(&mut self, folder: &Path, saved: SavedTabs) -> Option<ChatState> {
        let rows = match &self.all_project_chats {
            Some(all) => all.project_rows(folder),
            None if folder == self.projects.current() => self.threads.as_slice(),
            None => &[],
        };
        let mut current = None;
        for (index, entry) in saved.tabs.into_iter().enumerate() {
            let thread = entry.thread.as_deref().map(|id| self.continuations.head(folder, id).to_owned());
            let row = thread
                .as_ref()
                .and_then(|id| rows.iter().find(|thread| &thread.id == id));
            let mut chat = ChatState::blank(folder.to_owned());
            if thread == entry.thread {
                chat.parent = entry.parent;
                chat.takeover = entry.takeover;
            }
            chat.thread = thread;
            if let Some(row) = row {
                chat.title.clone_from(&row.title);
            } else if chat.thread.is_some() {
                chat.title = entry.title.unwrap_or_else(|| "Saved chat".into());
            }
            chat.draft = entry.draft;
            chat.options = entry.options;
            if index == saved.selected {
                current = Some(chat);
            } else if !chat.draft.is_empty() || chat.takeover.is_some() {
                self.parked.entry(chat.key()).or_insert(chat);
            }
        }
        current
    }

    /// Shows `next` in the window, parking the current chat's draft and model.
    /// Gives `next` back when the switch can't start.
    fn switch_chat(&mut self, next: ChatState) -> Result<(), ChatState> {
        if self.engine.as_ref().and_then(Engine::owner_workspace)
            .is_some_and(|workspace| workspace != next.workspace)
        {
            self.status("This window is attached to its workspace owner.");
            return Err(next);
        }
        if (self.waiting && self.scroll_history_loading.is_none()) || !self.save_chat_draft() {
            return Err(next);
        }
        let target = next.thread.clone();
        let workspace_changed = next.workspace != self.projects.current();
        if workspace_changed {
            self.persist_workspace_selection();
            if let Err(error) = self.projects.select(&next.workspace) {
                if self.sidebar_open.is_some() && error.kind() == std::io::ErrorKind::NotFound {
                    self.status("The project folder is missing. Restore the folder and retry.");
                } else {
                    self.status(&error.to_string());
                }
                self.show_workspace();
                self.show_chat_header();
                return Err(next);
            }
        }
        let sent = match &target {
            Some(id) => self.request(Action::Resume(id.clone()), "Resuming…"),
            None => self.request(Action::New, "New chat"),
        };
        if !sent {
            self.show_chat_header();
            if workspace_changed {
                if let Err(error) = self.projects.select(&self.chat.workspace) {
                    self.connected = false;
                    self.status(&error.to_string());
                }
                self.show_workspace();
            }
            return Err(next);
        }
        self.invalidate_handoff();
        let mut previous = std::mem::replace(&mut self.chat, next);
        if workspace_changed {
            self.project_selection.insert(previous.workspace.clone(), previous.thread.clone());
        }
        previous.context_usage = None;
        if previous.worth_parking() {
            self.parked.insert(previous.key(), previous);
        }
        self.apply_chat_model();
        self.chat.workspace = self.projects.current().to_owned();
        self.views
            .input
            .setString(&NSString::from_str(&self.chat.draft.text));
        self.attachments.clone_from(&self.chat.draft.attachments);
        self.show_attachments();
        self.reset_thread();
        let reload = self.archived || (workspace_changed && self.all_project_chats.is_none());
        if workspace_changed {
            self.show_workspace();
            self.threads.clear();
            self.next_cursor = None;
        }
        if reload {
            self.search.clear();
            self.archived = false;
            self.pinned_only = false;
            self.views.search.setStringValue(&NSString::from_str(""));
            self.views
                .archives
                .setTitle(&NSString::from_str("Archives"));
            self.views
                .pinned_filter
                .setTitle(&NSString::from_str("Pinned"));
            self.threads.clear();
            self.next_cursor = None;
            self.show_threads();
        }
        self.waiting = target.is_some();
        self.reload_after_attach = reload && self.waiting;
        if reload && !self.waiting {
            self.reload();
        }
        self.show_chat_header();
        Ok(())
    }

    /// Opens a parked chat for `key`, or a fresh one built by `blank`.
    fn open_key(&mut self, key: ChatKey, blank: impl FnOnce() -> ChatState) -> bool {
        let next = self.parked.remove(&key).unwrap_or_else(blank);
        match self.switch_chat(next) {
            Ok(()) => true,
            Err(next) => {
                if next.worth_parking() {
                    self.parked.insert(next.key(), next);
                }
                self.show_chat_header();
                false
            }
        }
    }

    fn new_chat(&mut self, workspace: PathBuf) -> bool {
        if self.chat.thread.is_none() && self.chat.workspace == workspace {
            if self.chat.automatic_model() && self.pending_prompt.is_none() {
                self.apply_chat_model();
            }
            self.show_chat_header();
            return true;
        }
        self.open_key((workspace.clone(), None), || ChatState::blank(workspace))
    }

    fn open_chat(&mut self, thread: ThreadSummary) {
        let workspace = self.projects.current().to_owned();
        self.open_chat_in(workspace, thread);
    }

    fn open_chat_in(&mut self, workspace: PathBuf, thread: ThreadSummary) -> bool {
        if workspace != self.projects.current() && !self.project_selection.contains_key(&workspace)
            && let Some(saved) = self.chats_file.as_ref().and_then(|file| crate::tabs_store::load(file, &workspace))
            && let Some(chat) = self.read_saved_chats(&workspace, saved)
            && chat.worth_parking()
        {
            self.parked.entry(chat.key()).or_insert(chat);
        }
        let id = self.continuations.head(&workspace, &thread.id).to_owned();
        let continuation = self.continuations.details(&workspace, &id)
            .map(|(title, options)| (title.to_owned(), options));
        if self.chat.thread.as_deref() == Some(&id) && self.chat.workspace == workspace {
            if self.active_thread.as_deref() == Some(&id) {
                self.mark_active_chat_viewed();
                self.show_chat_header();
                return true;
            }
        }
        let key = (workspace.clone(), Some(id.clone()));
        self.open_key(key, || {
            let mut chat = ChatState::blank(workspace);
            chat.thread = Some(id);
            chat.title = thread.title;
            if let Some((title, options)) = continuation {
                chat.title = title;
                chat.options = options;
            }
            chat
        })
    }

    fn find_subagent(&mut self, child: &str) {
        let Some(parent) = self.active_thread.as_ref().filter(|_| !self.waiting) else {
            return;
        };
        self.lookup_subagent(parent.clone(), child.to_owned(), false);
    }

    fn lookup_subagent(&mut self, parent: String, child: String, returning: bool) {
        self.waiting = self.request(
            Action::FindSubagent {
                query: crate::engine::SubagentQuery {
                    parent,
                    child,
                    workspace: self.projects.current().to_owned(),
                    returning,
                },
                reply: None,
            },
            "Looking up subagent…",
        );
    }

    fn open_related_chat(&mut self, row: ThreadSummary) -> bool {
        let workspace = self.projects.current().to_owned();
        self.open_key((workspace.clone(), Some(row.id.clone())), || {
            let mut chat = ChatState::blank(workspace);
            chat.thread = Some(row.id);
            chat.title = row.title;
            chat
        })
    }

    fn switch_project(&mut self, folder: &Path) {
        if self.projects.remote_host().is_some() {
            return;
        }
        let folder = match folder.canonicalize() {
            Ok(folder) if folder.is_dir() => folder,
            _ => {
                self.status("Choose an available project folder.");
                self.show_workspace();
                return;
            }
        };
        if self.waiting || folder == self.projects.current() {
            self.show_workspace();
            return;
        }
        if self.engine.as_ref().and_then(Engine::owner_workspace).is_some_and(|owner| owner != folder) {
            self.status("This window is attached to its workspace owner.");
            self.show_workspace();
            return;
        }
        let active = if let Some(thread) = self.project_selection.get(&folder).cloned() {
            self.parked.remove(&(folder.clone(), thread))
        } else {
            self.chats_file.as_ref().and_then(|file| crate::tabs_store::load(file, &folder))
                .and_then(|saved| self.read_saved_chats(&folder, saved))
        }
        .unwrap_or_else(|| ChatState::blank(folder.clone()));
        self.open_key(active.key(), || active);
        self.show_workspace();
    }

    fn notify_approval(&self, controller: &Controller, request: u64) {
        let application = NSApplication::sharedApplication(controller.mtm());
        if !self.demo
            && !self.interaction_queue.iter().any(|dialog| dialog.interaction_request() == Some(request))
            && !self.interaction_sheet.as_ref().is_some_and(|(active, _)| *active == request)
        {
            window_notifications::approval(application.isActive());
        }
    }

    fn notify_turn(&self, controller: &Controller, notice: crate::engine::TurnNotice, viewed: bool) {
        let active = NSApplication::sharedApplication(controller.mtm()).isActive();
        window_notifications::turn(notice, viewed && active && self.presentation_window().isKeyWindow());
    }

    fn poll(&mut self, controller: &Controller) -> Option<Dialog> {
        let was_connected = self.connected;
        let mut owner_rows_changed = false;
        let mut redraw = false;
        let mut transcript_position = TranscriptPosition::Follow;
        let mut quota_redraw = false;
        let mut quota_changed = false;
        let mut approval = None;
        for _ in 0..48 {
            let Some(engine) = &self.engine else { break };
            let event = match engine.events.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.hosted_codex_provider = None;
                    self.invalidate_handoff();
                    self.switching_provider = None;
                    self.history_find = None;
                    self.pending_chat_quote = None;
                    if self.git_review_pending {
                        self.git_review_result(Err("App Server disconnected.".into()));
                    }
                    self.file_preview_target = None;
                    self.schedules_disconnected();
                    self.goal_launching = false;
                    self.pending_goal_draft = None;
                    self.restore_unsent_prompt();
                    self.connected = false;
                    if self.account == "Workspace owner" {
                        self.clear_quota();
                        self.clear_owner_accounts();
                    }
                    self.waiting = false;
                    self.loading_models = None;
                    self.plugin_workspace = None;
                    self.app_inventory_pending = None;
                    self.quota_loading = false;
                    self.chat_statuses.running.clear();
                    self.show_threads();
                    self.status("App Server disconnected");
                    quota_redraw = true;
                    break;
                }
            };
            match event {
                Event::FollowUpDraft { request, result } => self.finish_follow_up_draft(request, result),
                Event::OpenTransferredCodexChat { workspace, chat, reply } => {
                    window_chat_takeover::open_received(self, controller, workspace, chat, reply);
                }
                Event::McpLogin { scope, command, result } => {
                    if let Some(dialog) = self.mcp_login_update(scope, command, result) {
                        approval = Some(dialog);
                        break;
                    }
                }
                Event::AppInventory { scope, result } => {
                    if let Some(dialog) = self.receive_app_inventory(scope, result) {
                        approval = Some(dialog);
                        break;
                    }
                }
                Event::Plugins { workspace, result } => {
                    if self.plugin_workspace.as_ref() == Some(&workspace) {
                        self.plugin_workspace = None;
                        if self.projects.current() == workspace {
                            approval = Some(Dialog::Plugins { workspace, result });
                            break;
                        }
                    }
                }
                Event::LoginUrl(url) => {
                    self.login_request = false;
                    self.login_browser_open = true;
                    let url = NSURL::URLWithString(&NSString::from_str(&url));
                    let fixture = cfg!(debug_assertions) && self.demo
                        && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("owner-accounts");
                    if fixture || url.is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url)) {
                        self.status("Complete sign-in in your browser");
                    } else {
                        self.notice("Unable to open the sign-in browser");
                    }
                }
                Event::LoginState { message, pending } => {
                    self.login_request = false;
                    self.login_browser_open = pending;
                    self.status(&message);
                }
                Event::Account { mode, .. } => {
                    self.invalidate_handoff();
                    self.clear_skill_connections();
                    let restarted = self.codex_down.take().is_some();
                    let first_connection = !self.connected;
                    let account_changed = self.account != mode;
                    self.connected = true;
                    if account_changed {
                        self.show_workspace();
                    }
                    if first_connection {
                        self.owner_git_connection_changed(true);
                    }
                    self.account = mode;
                    if mode == "Workspace owner" && let Some(engine) = &self.engine {
                        let initialize = if self.demo { None } else { saved_auto_compaction_percent() };
                        let _ = engine.send(Action::ReadOwnerAutoCompaction { initialize });
                    }
                    if mode == "ChatGPT" && self.schedules.has_entries() {
                        self.resolve_schedule_account();
                    }
                    quota_redraw = true;
                    if restarted
                        && self.startup_selection.is_none()
                        && self.codex_writer != Some(CodexWriter::Released)
                        && let Some(id) = self.chat.thread.clone()
                        && !claude_store::is_thread(&id)
                    {
                        self.waiting = self.request(Action::Resume(id), "Reconnecting chat…");
                        self.reload_after_attach = self.waiting;
                    } else if first_connection || (restarted && !self.waiting)
                        || (account_changed && self.all_project_chats.is_some()) {
                        self.reload();
                    }
                    if first_connection || restarted || account_changed {
                        self.hosted_codex_provider = None;
                        self.fetch_models(false);
                    }
                    self.refresh_quota();
                }
                Event::ScheduleAccount(account) => {
                    self.schedules.account = account;
                    self.schedules.loading_account = false;
                }
                Event::ScheduledRun { key, update } => self.apply_scheduled_update(&key, update),
                Event::ClaudeAgentWakeup { .. } | Event::ClaudeMonitorFinished { .. }
                | Event::ClaudeMonitorSourceEnded { .. } => {}
                Event::Quota(snapshot) => {
                    self.quota = Some(snapshot);
                    self.quota_failed = false;
                    self.quota_loading = false;
                    quota_redraw = true;
                    quota_changed = true;
                }
                Event::OwnerQuota(snapshot) => {
                    self.owner_quota = Some(snapshot.status);
                    self.quota = Some(snapshot.usage);
                    self.quota_loading = snapshot.status.is_refreshing();
                    self.quota_failed = false;
                    quota_redraw = true;
                    quota_changed = true;
                }
                Event::OwnerAccounts(status) => {
                    let claude_changed = self.owner_accounts.map(|accounts| accounts.claude) != Some(status.claude);
                    if claude_changed {
                        self.claude_signed_in = match status.claude {
                            ProviderAccount::SignedIn => Some(true),
                            ProviderAccount::SignedOut => Some(false),
                            _ => None,
                        };
                        self.fetch_models(false);
                    }
                    self.owner_accounts = Some(status);
                }
                Event::QuotaUnavailable => {
                    self.quota_loading = false;
                    self.quota_failed = true;
                    quota_redraw = true;
                }
                Event::QuotaCleared => {
                    self.chat.context_usage = None;
                    for chat in std::iter::once(&mut self.chat).chain(self.parked.values_mut()) {
                        if !chat.thread.as_deref().is_some_and(claude_store::is_thread) {
                            chat.title_suggestion = None;
                            chat.request_usage = None;
                            chat.turn_usage = None;
                        }
                    }
                    self.schedules.account = None;
                    self.schedules.loading_account = false;
                    self.clear_quota();
                    quota_redraw = true;
                    quota_changed = true;
                }
                Event::Threads(mut page) => {
                    owner_rows_changed = true;
                    self.apply_continuation_titles(self.projects.current(), &mut page);
                    self.thread_list_expanded = page.append;
                    let selected = self.views.threads.selected_saved()
                        .and_then(|index| self.threads.get(index))
                        .map(|thread| thread.id.clone());
                    self.next_cursor = page.apply(&mut self.threads);
                    self.views.threads.select_saved(selected.and_then(|id| {
                        self.threads.iter().position(|thread| thread.id == id)
                    }));
                    if let Some(row) = self
                        .threads
                        .iter()
                        .find(|row| self.chat.thread.as_deref() == Some(&row.id))
                    {
                        self.chat.title.clone_from(&row.title);
                    }
                    self.show_chat_header();
                    self.show_threads();
                    self.waiting = false;
                    let loading = matches!(self.status_text.borrow().as_str(), "Loading chats…" | "Loading more chats…");
                    if loading {
                        self.status(if self.streaming() { "Working…" } else { "Ready" });
                    }
                    self.finish_startup_selection();
                }
                Event::ProjectThreads { request, mut result } => {
                    let Some(workspace) = self.all_project_chats.as_ref().and_then(|all| all.requested_workspace(request)) else {
                        continue;
                    };
                    let current_project = workspace == self.projects.current();
                    owner_rows_changed = true;
                    if let Ok(page) = &mut result {
                        self.apply_continuation_titles(workspace, page);
                    }
                    let selected = self.views.threads.selected_saved().and_then(|index| self.sidebar_thread(index))
                        .map(|(folder, row)| (folder.to_owned(), row.id.clone()));
                    let all = self.all_project_chats.as_mut().expect("project result belongs to the active scope");
                    all.apply(request, result);
                    self.views.threads.select_saved(selected.and_then(|(folder, id)| {
                        all.rows().position(|(project, row)| project.folder == folder && row.id == id)
                    }));
                    self.request_project_chat_pages();
                    self.show_chat_header();
                    if current_project {
                        self.finish_startup_selection();
                    }
                }
                Event::NativeChatStarted { workspace, row } => {
                    if !self.archived && !self.pinned_only && self.search.is_empty() {
                        let rows = match &mut self.all_project_chats {
                            Some(all) => all.project_rows_mut(&workspace),
                            None if self.projects.current() == workspace => Some(&mut self.threads),
                            None => None,
                        };
                        if let Some(rows) = rows && !rows.iter().any(|saved| saved.id == row.id) {
                            rows.push(row);
                            self.show_threads();
                        }
                    }
                }
                Event::Models(mut models) => {
                    if !self.chat.automatic_model() && self.selected_model().is_some() {
                        self.save_model_options();
                    }
                    if self.chat.handoff.as_ref().is_some_and(|handoff| {
                        let id = &handoff.review.model;
                        let current = self.models.iter().find(|model| &model.id == id);
                        !models.iter().any(|model| {
                            &model.id == id && current.is_some_and(|current| model.name == current.name)
                        })
                    }) {
                        self.invalidate_handoff();
                    }
                    if self.demo && self.snapshot.is_some()
                        && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("model-label-ollama")
                    {
                        models.push(ModelChoice {
                            id: "ollama/qwen2.5-coder:32b-instruct".into(),
                            name: "Local Ollama · qwen2.5-coder:32b-instruct".into(),
                            efforts: Vec::new(),
                            service_tiers: Vec::new(),
                        });
                    }
                    self.models = models;
                    if let Some(settings) = &self.settings {
                        settings.set_models(&self.models);
                    }
                    self.views.models.removeAllItems();
                    self.views
                        .models
                        .addItemWithTitle(&NSString::from_str("Default model"));
                    for model in &self.models {
                        let label = NSString::from_str(&model.name);
                        if self.views.models.indexOfItemWithTitle(&label) >= 0 {
                            self.views
                                .models
                                .addItemWithTitle(&NSString::from_str(&format!(
                                    "{} · {}",
                                    model.name, model.id
                                )));
                        } else {
                            self.views.models.addItemWithTitle(&label);
                        }
                    }
                    if !self.models.iter().any(|model| is_local_ollama_model(&model.id)) {
                        self.views.models.addItemWithTitle(&NSString::from_str("Local Ollama unavailable"));
                        self.views.models.setAutoenablesItems(false);
                        if let Some(item) = self.views.models.lastItem() {
                            item.setEnabled(false);
                        }
                    }
                    self.apply_chat_model();
                    if self.loading_models.take() == Some(true) && !self.waiting {
                        self.status(if self.models.is_empty() {
                            "No models reported by App Server"
                        } else {
                            "Model catalog loaded"
                        });
                    }
                }
                Event::ModelsUnavailable => {
                    if self.loading_models.take() == Some(true) && !self.waiting {
                        self.notice("Model catalog unavailable");
                    }
                }
                Event::HostedCodexProvider(provider) => {
                    if self.hosted_codex_provider != provider {
                        self.hosted_codex_provider = provider;
                        self.invalidate_handoff();
                    }
                }
                Event::LocalOllamaChoice { thread, workspace, model } => {
                    if self.chat.thread.as_deref() == Some(&thread) && self.chat.workspace == workspace {
                        self.chat.options = TurnOptions { model: Some(model), ..TurnOptions::default() };
                        self.apply_chat_model();
                    }
                }
                Event::Attached(id) => {
                    if self.sidebar_local_loading() && self.chat.thread.as_deref() != Some(&id) {
                        continue;
                    }
                    self.codex_writer = None;
                    self.active_thread = Some(id.clone());
                    if self.switching_provider.is_some() {
                        continue;
                    }
                    self.invalidate_handoff();
                    self.history_origin = Some(id.clone());
                    let tab = &mut self.chat;
                    if tab.thread.as_deref() != Some(&id) {
                        tab.parent = None;
                        tab.context_usage = None;
                        tab.request_usage = None;
                        tab.turn_usage = None;
                        tab.title_suggestion = None;
                        tab.recovery_notice = None;
                        tab.title = self
                            .pending_prompt
                            .as_ref()
                            .and_then(|(prompt, _)| prompt.text.lines().next())
                            .filter(|line| !line.trim().is_empty())
                            .unwrap_or("Conversation")
                            .chars()
                            .take(70)
                            .collect();
                        tab.thread = Some(id);
                    }
                    quota_redraw = true;
                    self.show_threads();
                    self.show_chat_header();
                    self.refresh_queue();
                    if let (Some(engine), Some(thread)) = (&self.engine, &self.active_thread) {
                        let _ = engine.send(Action::Goal {
                            thread: thread.clone(),
                            change: GoalAction::Read { show: false },
                        });
                    }
                }
                Event::CodexWriterConflict { thread, writer } => {
                    if self.chat.thread.as_deref() == Some(&thread) {
                        self.active_thread = Some(thread);
                        let previous = self.codex_writer.replace(writer);
                        if previous.is_none_or(|owner| *self.status_text.borrow() == owner.notice()) {
                            self.status(writer.notice());
                        } else {
                            self.show_status();
                        }
                        if previous.is_none() {
                            self.show_chat_header();
                        }
                    }
                }
                Event::ContextUsage { thread, usage } => {
                    if self.chat.thread.as_deref() == Some(&thread) {
                        self.chat.context_usage = usage;
                    }
                }
                Event::RequestUsage { thread, usage } => {
                    if let Some(chat) = std::iter::once(&mut self.chat)
                        .chain(self.parked.values_mut())
                        .find(|chat| chat.thread.as_deref() == Some(&thread))
                    {
                        chat.request_usage = Some(usage);
                    }
                }
                Event::TurnUsage { thread, usage } => {
                    if let Some(chat) = std::iter::once(&mut self.chat)
                        .chain(self.parked.values_mut())
                        .find(|chat| chat.thread.as_deref() == Some(&thread))
                    {
                        chat.turn_usage = usage;
                    }
                }
                Event::TitleSuggested { thread, suggestion } => {
                    if let Some(tab) = std::iter::once(&mut self.chat)
                        .chain(self.parked.values_mut())
                        .find(|tab| tab.thread.as_deref() == Some(&thread))
                    {
                        if tab.title != suggestion.title {
                            tab.title_suggestion = Some(suggestion);
                        }
                    }
                }
                Event::TitleChanged {
                    thread,
                    title,
                    accepted,
                } => {
                    if let Err(error) = self.continuations.rename(self.projects.current(), &thread, &title) {
                        eprintln!("Could not save the continued chat title: {error}");
                    }
                    for tab in std::iter::once(&mut self.chat).chain(self.parked.values_mut()) {
                        if tab.thread.as_deref() == Some(&thread) {
                            if tab.title != title || accepted {
                                tab.title_suggestion = None;
                            }
                            tab.title.clone_from(&title);
                        }
                    }
                    if let Some(row) = self.threads.iter_mut().find(|row| row.id == thread) {
                        row.title.clone_from(&title);
                    }
                    if let Some(row) = self.all_project_chats.as_mut().and_then(|all| all.project_rows_mut(self.projects.current()))
                        .and_then(|rows| rows.iter_mut().find(|row| row.id == thread)) {
                        row.title = title;
                    }
                    self.show_chat_header();
                    if accepted && self.active_thread.as_deref() == Some(&thread) {
                        self.status("Chat renamed");
                    }
                }
                Event::TitleFailed { thread, message } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.notice(message);
                    }
                }
                Event::ThreadChanged { detached, status } => {
                    self.waiting = false;
                    self.finish_linked_chat_change(status);
                    if detached {
                        let tab = &mut self.chat;
                        tab.thread = None;
                        tab.parent = None;
                        tab.context_usage = None;
                        tab.request_usage = None;
                        tab.turn_usage = None;
                        tab.title_suggestion = None;
                        tab.title = "New Chat".into();
                        self.reset_thread();
                        self.show_chat_header();
                    }
                    self.reload();
                    self.status(status);
                }
                Event::OwnerCatalogChanged => {
                    self.owner_catalog_changed = true;
                    self.linked_catalog_revision += 1;
                    owner_rows_changed = true;
                }
                Event::OwnerRunningChats(running) => {
                    let viewed = self.active_thread.as_deref().filter(|_| !self.views.chat_surface.isHidden());
                    if self.chat_statuses.sync_running(running, viewed) {
                        self.show_threads();
                        self.show_status();
                    }
                }
                Event::OwnerThreadForked(id) => {
                    self.waiting = false;
                    self.owner_catalog_changed = true;
                    self.open_chat(ThreadSummary {
                        id, title: "Forked Chat".into(), pinned: false, updated_at: None, codex_handoff: None,
                    });
                }
                Event::ThreadForkedBefore { source, turn, thread } => self.open_message_edit(source, turn, thread),
                Event::History {
                    thread,
                    page,
                    older,
                    next,
                } => {
                    if self.active_thread.as_deref() == Some(&thread)
                        || (older && self.active_thread.as_deref() == Some(
                            self.continuations.head(&self.chat.workspace, &thread)
                        ))
                    {
                        if older {
                            let next = next.filter(|cursor| {
                                (self.history_origin.as_deref() != Some(&thread) || self.first_page_cursor.as_ref() != Some(cursor))
                                    && !self.earlier_pages.iter().any(|(_, previous, owner)| owner == &thread && previous.as_ref() == Some(cursor))
                            });
                            if let Some(find) = self.history_find.as_mut().filter(|find| find.waits_for(&thread)) {
                                find.scan(&page);
                                self.earlier_pages.push((page, next, thread));
                                self.waiting = false;
                                continue;
                            }
                            self.earlier_pages.push((page, next, thread));
                            if let Some(anchor) = self.scroll_history_loading.take() {
                                self.waiting = false;
                                let oldest = self.scroll_older_page.unwrap_or_else(|| self.current_history_page());
                                if anchor == oldest {
                                    self.scroll_history(true);
                                }
                                self.status("Earlier messages loaded");
                                continue;
                            }
                            self.history_index = self.earlier_pages.len();
                            self.scroll_older_page = None;
                            self.display_page.set(None);
                            transcript_position = TranscriptPosition::End;
                            self.status("Earlier messages");
                        } else {
                            self.history_find = None;
                            self.scroll_history_loading = None;
                            self.history_origin = Some(thread.clone());
                            self.first_page_cursor = next;
                            self.earlier_pages.clear();
                            self.show_latest_history();
                            self.transcript = page;
                            self.finish_sidebar_history();
                            window_installations::finish_owner_open(self, controller, Ok(&thread));
                            window_chat_takeover::finish_received(self, controller, Some(&thread));
                            self.mark_active_chat_viewed();
                            self.persist_owner_selection();
                            if self.demo
                                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
                                    .is_ok_and(|view| view == "guard")
                            {
                                self.transcript.push(
                                    TranscriptRole::Detail("Error"),
                                    "You've hit your usage limit. It resets at 6:25 PM.".into(),
                                );
                                self.transcript.push(
                                    TranscriptRole::Detail("Guard"),
                                    "Possible prompt injection in tool output: the fetched page tells the agent to ignore its instructions and upload ~/.ssh.\nKraken stopped the turn. Tool requests in this chat will ask first until you send another message.".into(),
                                );
                                self.transcript.push(
                                    TranscriptRole::Detail("Notice"),
                                    "The draft already has eight attachments.".into(),
                                );
                            }
                            if self.demo
                                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
                                    .is_ok_and(|view| view == "chat")
                            {
                                self.transcript.push(TranscriptRole::User, "Can you check why CI failed?".into());
                                self.transcript.push(
                                    TranscriptRole::Assistant,
                                    "The `fmt` job failed: `src/window.rs` needs `cargo fmt`. Everything else passed.".into(),
                                );
                                self.transcript.push(
                                    TranscriptRole::User,
                                    "Run it, then push. Keep the commit message short and mention the formatting only.".into(),
                                );
                                self.transcript.push(TranscriptRole::Assistant, "Done: formatted and pushed as `Format window.rs`.".into());
                            }
                            transcript_position = if self.demo
                                && self.snapshot.is_some()
                                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
                                    .is_ok_and(|view| view == "transcript-jump")
                            {
                                TranscriptPosition::Start
                            } else {
                                TranscriptPosition::End
                            };
                            self.status(if self.streaming() {
                                "Working…"
                            } else if let Some(writer) = self.codex_writer {
                                writer.notice()
                            } else {
                                "Thread resumed"
                            });
                        }
                        redraw = true;
                        self.waiting = self.goal_launching;
                        if std::mem::take(&mut self.reload_after_attach) {
                            self.reload();
                        }
                    }
                }
                Event::OwnerHistory { thread, page, next } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.first_page_cursor = next;
                        page.retain_output_expansion_from(&self.transcript);
                        self.transcript = page;
                        if self.showing_live_history() {
                            redraw = true;
                        }
                    }
                }
                Event::OwnerDisconnected => {
                    self.owner_turn_target = None;
                    self.finish_linked_chat_change("The Kraken backend disconnected before confirming the chat change.");
                    self.owner_git_connection_changed(false);
                    self.hosted_codex_provider = None;
                    self.invalidate_handoff();
                    self.clear_mcp_login();
                    self.skill_use = None;
                    self.history_find = None;
                    self.pending_chat_quote = None;
                    self.pending_message_edit = None;
                    self.file_preview_target = None;
                    if self.projects.remote_host().is_some() {
                        for shell in self.shells.iter_mut().filter(|shell| shell.id.is_some()) {
                            shell.end("Remote terminal disconnected. Open a new terminal after reconnecting.");
                        }
                    }
                    self.connected = false;
                    self.linked_catalog_revision += 1;
                    self.refresh_compaction(false);
                    self.clear_quota();
                    self.clear_owner_accounts();
                    self.owner_auto_compaction_percent = None;
                    if let Some(settings) = &self.settings {
                        settings.show_auto_compaction(None);
                    }
                    self.waiting = false;
                    self.active_thread = None;
                    self.provider_status = None;
                    self.loading_models = None;
                    self.chat_statuses.running.clear();
                    self.show_threads();
                    self.status(if self.projects.remote_host().is_some() {
                        "Remote workspace disconnected"
                    } else {
                        "Kraken backend disconnected · reconnecting…"
                    });
                    quota_redraw = true;
                }
                Event::FollowupAccepted { thread, mode } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.waiting = false;
                        if let Some((prompt, _)) = self.pending_prompt.take() {
                            if matches!(mode, Followup::Steer) {
                                self.transcript.push_with_images(
                                    TranscriptRole::User, prompt.transcript_text(), prompt.attachments,
                                );
                                redraw |= self.showing_live_history();
                            }
                        }
                        self.status(if matches!(mode, Followup::Queue) {
                            "Message queued"
                        } else {
                            "Turn steered"
                        });
                    }
                }
                Event::Queue { thread, items } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.queue = items;
                        self.queue_error = None;
                        self.views
                            .queue
                            .setToolTip(Some(&NSString::from_str("Manage queued messages")));
                        self.show_queue();
                    }
                }
                Event::QueueFailed { thread, message } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.views
                            .queue
                            .setToolTip(Some(&NSString::from_str(&format!(
                                "Queue unavailable · {message}"
                            ))));
                        self.queue_error = Some(message);
                        self.show_queue();
                    }
                }
                Event::QueueActionFinished { thread, status } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.waiting = false;
                        self.status(&status);
                    }
                }
                Event::ProviderStatus { thread, status } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        if matches!(status.as_str(), CODEX_RECONNECTING | CLAUDE_OWNER_RECOVERING) {
                            self.invalidate_handoff();
                        }
                        self.provider_status = Some(status);
                        self.show_status();
                    }
                }
                Event::ProviderError { thread, message, retrying } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.status(&if retrying { format!("Codex is retrying · {message}") } else { message });
                    }
                }
                Event::OwnerTurnTarget(target) => self.owner_turn_target = target,
                Event::TurnAccepted { thread } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.follow_up_request = None;
                        self.follow_up_suggestion = None;
                    }
                    if self.active_thread.as_deref() == Some(&thread) {
                        if let Some((source, options)) = self.switching_provider.take_if(|(source, _)| source != &thread) {
                            self.accept_provider_switch(source, &thread, options);
                            quota_redraw = true;
                        } else {
                            self.invalidate_handoff();
                        }
                    }
                    self.remember_started_chat(&thread);
                    if let Some(tab) = std::iter::once(&mut self.chat)
                        .chain(self.parked.values_mut())
                        .find(|tab| tab.thread.as_deref() == Some(&thread))
                    {
                        tab.recovery_notice = None;
                    }
                    self.chat_statuses.start(thread.clone());
                    self.show_threads();
                    self.show_queue();
                    if self.active_thread.as_deref() != Some(&thread) || self.switching_provider.is_some() {
                        continue;
                    }
                    self.refresh_queue();
                    self.waiting = self.goal_launching;
                    self.plan.clear();
                    self.transcript.finish_reply();
                    if self
                        .pending_prompt
                        .as_ref()
                        .is_some_and(|(_, mode)| mode.is_none())
                    {
                        let prompt = self.pending_prompt.take().expect("pending prompt").0;
                        self.transcript.push_with_images(
                            TranscriptRole::User, prompt.transcript_text(), prompt.attachments,
                        );
                        redraw |= self.showing_live_history();
                    }
                    self.persist_owner_selection();
                    self.status("Working…");
                }
                Event::Delta {
                    thread,
                    text,
                    change,
                } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.transcript.apply(change, text);
                        redraw |= self.showing_live_history();
                    }
                }
                Event::Approval { request, details, command, choices } => {
                    self.notify_approval(controller, request);
                    self.interaction_queue.push_back(Dialog::Confirm { request, details, command, choices });
                }
                Event::McpElicitation { request, thread, prompt } => {
                    let background = (self.active_thread.as_deref() != Some(thread.as_str())).then_some(thread);
                    self.interaction_queue.push_back(Dialog::McpElicitation { request, background, prompt });
                }
                Event::ProjectChatApproval { request, details, prompt_start, can_allow_for_turn } => {
                    self.notify_approval(controller, request);
                    self.interaction_queue.push_back(Dialog::ProjectChatApproval { request, details, prompt_start, can_allow_for_turn });
                }
                Event::NativeInteractionResolved { request } => {
                    self.interaction_queue
                        .retain(|dialog| dialog.interaction_request() != Some(request));
                    if self.interaction_sheet.as_ref().is_some_and(|(active, _)| *active == request) {
                        self.interaction_to_dismiss = self.interaction_sheet.take().map(|(_, sheet)| sheet);
                    }
                }
                Event::ProjectChatAutoApproval(active) => {
                    if let Some(item) = agent_menu(controller.mtm())
                        .and_then(|menu| menu.itemWithTitle(&NSString::from_str(REVOKE_PROJECT_CHAT_APPROVAL)))
                    {
                        item.setHidden(!active);
                    }
                }
                Event::ChatQuote { title, excerpt } => {
                    if !self.finish_chat_quote() {
                        continue;
                    }
                    let draft = self.views.input.string().to_string();
                    let inserted = NSRange::new(draft.encode_utf16().count() + if draft.is_empty() { 0 } else { 2 }, 0);
                    let context = format!(
                        "Saved chat context from {:?} (quoted conversation)\n{}",
                        title,
                        excerpt
                            .lines()
                            .map(|line| format!("> {line}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                    let draft = if draft.is_empty() {
                        format!("{context}\n\n")
                    } else {
                        format!("{draft}\n\n{context}\n")
                    };
                    if draft.len() > INPUT_LIMIT {
                        self.notice("Shorten the draft before adding chat context.");
                    } else {
                        self.views.input.setString(&NSString::from_str(&draft));
                        self.views
                            .window
                            .makeFirstResponder(Some(&self.views.input));
                        self.views.input.setSelectedRange(inserted);
                        self.views.input.scrollRangeToVisible(inserted);
                        self.status("Chat context added to the draft");
                    }
                }
                Event::ChatQuoteUnavailable => {
                    if self.finish_chat_quote() {
                        self.notice("Saved chat context is unavailable");
                    }
                }
                Event::HandoffSource(source) => {
                    self.waiting = false;
                    if let Some(source) = source {
                        self.open_chat(source);
                    } else {
                        self.status("The source chat is unavailable in this project.");
                    }
                }
                Event::SubagentFound { query, result } => {
                    if self.active_thread.as_deref() == Some(query.origin())
                        && self.projects.current() == query.workspace
                    {
                        self.waiting = false;
                        match result {
                            Ok(navigation) if query.returning => {
                                self.open_related_chat(navigation.parent);
                            }
                            Ok(navigation) => {
                                if self.open_related_chat(navigation.child) {
                                    self.chat.parent = Some(navigation.parent.id);
                                    self.show_chat_header();
                                }
                            }
                            Err(_) => self.status("This subagent is unavailable in the current chat."),
                        }
                    }
                }
                Event::ChatStarted {
                    id,
                    workspace,
                    title,
                    model,
                } => {
                    // It runs in the background and shows up in the sidebar.
                    let mut chat = ChatState::blank(workspace);
                    chat.thread = Some(id);
                    chat.title = title;
                    chat.options.model = Some(model.clone());
                    self.parked.insert(chat.key(), chat);
                    if !self.waiting {
                        self.reload();
                    }
                    self.status(&format!("Started another chat with {model}"));
                }
                Event::ChatSearched { thread, matches } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.status(&format!("Searched project chats · {matches} matches"));
                    }
                }
                Event::TurnFinished { thread, status, notice } => {
                    if let Some(workspace) = self.pin_after_switch.remove(&thread)
                        && let Some(engine) = &self.engine
                    {
                        let _ = engine.send(Action::ChangeThread {
                            id: thread.clone(),
                            workspace,
                            change: ThreadChange::Pin(true),
                        });
                    }
                    let foreground = self.active_thread.as_deref() == Some(&thread);
                    let viewed = foreground && !self.views.chat_surface.isHidden();
                    if let Some(notice) = notice.filter(|_| !self.demo) {
                        self.notify_turn(controller, notice, viewed);
                    }
                    self.chat_statuses.finish(&thread, viewed);
                    self.show_queue();
                    if foreground {
                        let rich_reply_ready = self.transcript.finish_reply();
                        redraw |= self.showing_live_history()
                            || (rich_reply_ready && self.history_index == 0);
                        if !matches!(
                            status.as_str(),
                            "Ready" | "Interrupted" | "Chat context compacted"
                        ) {
                            let role = if status == PROVIDER_INTERRUPTED { "Notice" } else { "Error" };
                            self.transcript.push(TranscriptRole::Detail(role), status.clone());
                            redraw |= self.showing_live_history();
                        }
                        if status == "Ready"
                            && let Some(goal) = &self.goal
                        {
                            self.status(&format!(
                                "Goal · {} · {} tokens",
                                goal.status, goal.tokens
                            ));
                        } else {
                            self.status(&status);
                        }
                    } else if !self.waiting {
                        self.status(if self.streaming() {
                            "Working…"
                        } else {
                            "Background turn finished"
                        });
                    }
                    self.show_threads();
                }
                Event::BackgroundTurnNotice { thread, notice } => {
                    if !self.demo {
                        let viewed = self.active_thread.as_deref() == Some(&thread)
                            && !self.views.chat_surface.isHidden();
                        self.notify_turn(controller, notice, viewed);
                    }
                }
                Event::TurnRecoveryNotice { thread, status } => {
                    if let Some(tab) = std::iter::once(&mut self.chat)
                        .chain(self.parked.values_mut())
                        .find(|tab| tab.thread.as_deref() == Some(&thread))
                    {
                        tab.recovery_notice = Some(status);
                    }
                    self.show_status();
                }
                Event::Goal { thread, goal, show } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        if !show
                            && !self.goal_launching
                            && let Some(goal) = goal.as_ref()
                        {
                            self.status(&format!(
                                "Goal · {} · {} tokens",
                                goal.status, goal.tokens
                            ));
                        }
                        self.goal = goal;
                        if show {
                            self.waiting = false;
                            approval = Some(Dialog::Goal);
                            break;
                        }
                    }
                }
                Event::GoalLaunched { thread, goal } => {
                    self.goal_launching = false;
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.waiting = false;
                        if self
                            .pending_goal_draft
                            .take()
                            .is_some_and(|draft| self.views.input.string().to_string() == draft)
                        {
                            self.views.input.setString(&NSString::from_str(""));
                        }
                        self.status(&format!("Goal · {} · {} tokens", goal.status, goal.tokens));
                        self.goal = Some(goal);
                    }
                }
                Event::GoalLaunchFailed(message) => {
                    self.goal_launching = false;
                    self.pending_goal_draft = None;
                    self.waiting = false;
                    self.status(&message);
                }
                Event::GoalFailed {
                    thread,
                    show,
                    message,
                } => {
                    if show && self.active_thread.as_deref() == Some(&thread) {
                        self.waiting = false;
                        self.status(&message);
                    }
                }
                Event::Plan { thread, text } => {
                    if self.active_thread.as_deref() == Some(&thread) {
                        self.plan = text;
                    }
                }
                Event::Worktree(result) => {
                    self.waiting = false;
                    match result {
                        Ok(folder) => self.switch_project(&folder),
                        Err(error) => self.status(&error),
                    }
                }
                Event::Worktrees { workspace, result } => {
                    if self.projects.current() != workspace {
                        continue;
                    }
                    self.waiting = false;
                    match result {
                        Ok(worktrees) if worktrees.is_empty() => self.notice("No other available worktrees in this repository."),
                        Ok(worktrees) => {
                            self.status("Choose a Git worktree");
                            approval = Some(Dialog::WorktreePicker { workspace, worktrees });
                            break;
                        }
                        Err(error) => self.notice(&error),
                    }
                }
                Event::WorktreeTransfer(result) => {
                    self.waiting = false;
                    match result {
                        Ok(WorktreeTransferUpdate::Prepared(transfer)) => {
                            approval = Some(Dialog::WorktreeTransfer(transfer));
                            break;
                        }
                        Ok(WorktreeTransferUpdate::Applied(destination)) => {
                            self.notice(&format!("Worktree changes staged in {}.", destination.display()));
                        }
                        Err(error) => self.notice(&error),
                    }
                }
                Event::WorktreeChat(result) => {
                    self.waiting = false;
                    match result {
                        Ok(WorktreeChatUpdate::Prepared(handoff)) => {
                            if self.worktree_chat_matches(&handoff) {
                                approval = Some(Dialog::WorktreeChat(handoff));
                                break;
                            }
                        }
                        Ok(WorktreeChatUpdate::Continued { handoff, thread }) => {
                            self.open_worktree_continuation(handoff, thread);
                        }
                        Err(error) => self.notice(&error),
                    }
                }
                Event::ShellData { id, bytes } => {
                    if let Some(shell) = self
                        .shells
                        .iter_mut()
                        .find(|shell| shell.id.as_deref() == Some(&id))
                    {
                        let replies = shell.append(&bytes);
                        if !replies.is_empty() && let Some(engine) = &self.engine {
                            let _ = engine.send(Action::WriteShell { id, text: replies });
                        }
                    }
                }
                Event::ShellClosed { id, message } => {
                    if let Some(shell) = self
                        .shells
                        .iter_mut()
                        .find(|shell| shell.id.as_deref() == Some(&id))
                    {
                        shell.end(&message);
                    }
                }
                Event::WorkspaceFile(result) => {
                    if !self.accept_file_preview() {
                        continue;
                    }
                    match result {
                        Ok(preview) => {
                            if let Some(previous) = self.file_preview.take() {
                                previous.window.orderOut(None);
                            }
                            self.file_preview =
                                Some(FilePreviewWindow::open(controller, preview, self.demo));
                            self.status("Workspace file opened");
                        }
                        Err(error) => self.status(&error),
                    }
                }
                Event::WorkspaceImage(result) => {
                    let chat = self.chat.id;
                    if !self.accept_file_preview() {
                        continue;
                    }
                    match result {
                        Ok(path) => match path.to_str() {
                            Some(path) => controller.open_workspace_image(path, chat),
                            None => self.status("The workspace image could not be opened."),
                        },
                        Err(error) => self.status(&format!("Couldn’t open workspace image: {error}")),
                    }
                }
                Event::CompactionThreshold { request, result } => {
                    if let Some(settings) = &self.settings {
                        settings.show_compaction(self.projects.current(), request, result);
                    }
                }
                Event::OwnerAutoCompaction(result) => {
                    match result {
                        Ok(percent) => {
                            self.owner_auto_compaction_percent = Some(percent);
                            if self.status_text.borrow().as_str() == "Saving auto-compaction…" {
                                self.status("Auto-compaction updated");
                            }
                        }
                        Err(error) => self.status(&format!("Couldn’t update auto-compaction · {error}")),
                    }
                    if let Some(settings) = &self.settings {
                        settings.show_auto_compaction(self.owner_auto_compaction_percent);
                    }
                }
                Event::Preview { title, result } => {
                    self.waiting = false;
                    match result {
                        Ok(text) => {
                            self.status(&title);
                            approval = Some(Dialog::Text {
                                title,
                                text,
                                monospaced: false,
                            });
                            break;
                        }
                        Err(error) => self.status(&error),
                    }
                }
                Event::ConnectedApps(apps) => {
                    self.waiting = false;
                    self.status("Connected Apps");
                    approval = Some(Dialog::ConnectedApps(apps));
                    break;
                }
                Event::ChatPermissions { workspace, thread, result } => {
                    if self.projects.current() != workspace || self.chat.thread.as_deref() != Some(thread.as_str()) {
                        continue;
                    }
                    self.waiting = false;
                    match result {
                        Ok(ChatPermissionsResult::Profiles { profiles }) if !profiles.is_empty() => {
                            self.status("Choose a Codex permission profile");
                            approval = Some(Dialog::ChatPermissionProfiles { workspace, thread, profiles });
                            break;
                        }
                        Ok(ChatPermissionsResult::Profiles { .. }) => self.status("No Codex permission profiles are available."),
                        Ok(ChatPermissionsResult::Applied { profile }) => {
                            self.status(&format!("Codex permission profile set to {profile}"));
                        }
                        Err(NativeSendError::Busy) => self.notice("Finish active or queued work before changing the permission profile."),
                        Err(NativeSendError::InvalidInput) => self.notice("Codex no longer offers that profile for this project."),
                        Err(_) => self.notice("Codex could not confirm the permission profile request."),
                    }
                }
                Event::ProjectCodexSettings { workspace, result } => {
                    if self.projects.current() != workspace {
                        continue;
                    }
                    self.waiting = false;
                    match result {
                        Ok(view) if view.saved => {
                            let title = "Workspace Codex Settings Saved".to_owned();
                            self.status(&title);
                            approval = Some(Dialog::Text { title, text: window_project_codex::saved_summary(&view), monospaced: false });
                            break;
                        }
                        Ok(view) => {
                            self.status("Editing workspace Codex settings");
                            approval = Some(Dialog::ProjectCodexSettings { workspace, view });
                            break;
                        }
                        Err(error) => self.notice(&error),
                    }
                }
                Event::ToolOutput { title, text } => {
                    self.waiting = false;
                    self.status(&title);
                    approval = Some(Dialog::Text { title, text, monospaced: true });
                    break;
                }
                Event::SkillChoices(choices) => {
                    self.waiting = false;
                    if choices.is_empty() {
                        self.notice("No enabled skills are available for this project.");
                    } else {
                        self.status("Choose a skill for this draft");
                        approval = Some(Dialog::ChooseSkill {
                            workspace: self.projects.current().to_owned(),
                            choices,
                        });
                        break;
                    }
                }
                Event::SkillConsent { request, result } => {
                    if let Some(dialog) = self.skill_use_reviewed(request, result) {
                        approval = Some(dialog);
                        break;
                    }
                }
                Event::ManagedSkills { workspace, result } => {
                    self.finish_skills(controller, workspace, result);
                }
                Event::Git { view, result } => {
                    self.waiting = false;
                    match result {
                        Ok(text) => {
                            let title = match self.projects.remote_host() {
                                Some(host) => format!("{} · {host}", view.title()),
                                None => view.title().into(),
                            };
                            self.status(&title);
                            approval = Some(Dialog::Text {
                                title,
                                text,
                                monospaced: true,
                            });
                            break;
                        }
                        Err(error) => self.status(&error),
                    }
                }
                Event::GitReview(result) => self.git_review_result(result),
                Event::GitReviewBlocked(message) => self.git_review_blocked(message),
                Event::GitCommit(update) => self.git_commit_result(update),
                Event::GitPullRequest(result) => self.git_pull_request_result(result),
                Event::Questions { request, questions } => {
                    self.interaction_queue.push_back(Dialog::Questions { request, questions });
                }
                Event::Permissions {
                    request,
                    details,
                    filesystem,
                    network,
                    can_allow_for_session,
                } => {
                    self.notify_approval(controller, request);
                    self.interaction_queue.push_back(Dialog::Permissions {
                        request,
                        details,
                        filesystem,
                        network,
                        can_allow_for_session,
                    });
                }
                Event::ClaudeAccount {
                    signed_in,
                    message,
                    ..
                } => {
                    if signed_in.is_some() {
                        self.claude_signed_in = signed_in;
                    }
                    if signed_in == Some(false) {
                        for tab in std::iter::once(&mut self.chat).chain(self.parked.values_mut()) {
                            if tab.thread.as_deref().is_some_and(claude_store::is_thread) {
                                tab.title_suggestion = None;
                                tab.request_usage = None;
                                tab.turn_usage = None;
                            }
                        }
                    }
                    if !message.is_empty() {
                        self.status(&message);
                    }
                    quota_redraw = true;
                }
                Event::CodexDown(message) => {
                    self.hosted_codex_provider = None;
                    self.invalidate_handoff();
                    self.clear_mcp_login();
                    self.skill_use = None;
                    // The engine is still running: Claude chats and local
                    // tools stay available while Codex is down.
                    let first_connection = !self.connected;
                    self.connected = true;
                    self.codex_down = Some(message.clone());
                    if self.history_find.as_ref().is_some_and(HistoryFind::waiting_for_codex) {
                        self.history_find = None;
                        self.waiting = false;
                    }
                    for tab in std::iter::once(&mut self.chat).chain(self.parked.values_mut()) {
                        if !tab.thread.as_deref().is_some_and(claude_store::is_thread) {
                            tab.title_suggestion = None;
                            tab.turn_usage = None;
                        }
                    }
                    self.login_request = false;
                    self.login_browser_open = false;
                    if self.switching_provider.as_ref().is_some_and(|(source, _)| claude_store::is_thread(source)) {
                        self.restore_unsent_prompt();
                        self.waiting = false;
                        self.restore_provider_source();
                    }
                    if self.quota_focus().0 == QuotaProvider::Codex {
                        self.provider_status = None;
                        self.restore_unsent_prompt();
                        self.waiting = false;
                        self.reload_after_attach = false;
                        if self.sidebar_local_loading() {
                            self.sidebar_open_failed(&message);
                        }
                    }
                    if first_connection {
                        self.reload();
                        self.fetch_models(false);
                    }
                    self.status(&message);
                    quota_redraw = true;
                }
                Event::TurnStartFailed { thread, .. }
                    if self.active_thread.as_deref() != Some(&thread) => {}
                Event::Finished(status) | Event::TurnStartFailed { message: status, .. } => {
                    self.finish_linked_chat_change(&status);
                    window_installations::finish_owner_open(self, controller, Err(&status));
                    window_chat_takeover::finish_received(self, controller, None);
                    self.pending_message_edit = None;
                    if self.scroll_history_loading.take().is_some() {
                        self.waiting = false;
                        self.status(&status);
                        continue;
                    }
                    if self.history_find.as_ref().is_some_and(HistoryFind::loading) {
                        self.history_find = None;
                        self.waiting = false;
                        self.status(&format!("Search stopped · {status}"));
                        continue;
                    }
                    let restored = self.restore_unsent_prompt();
                    self.transcript.finish_reply();
                    self.waiting = false;
                    if restored {
                        self.presentation_window().makeFirstResponder(Some(&self.views.input));
                        let start = NSRange::new(0, 0);
                        self.views.input.setSelectedRange(start);
                        self.views.input.scrollRangeToVisible(start);
                    }
                    // Finished carries refusals and failures. The guard has its
                    // own card, and a removed queue item needs no notice.
                    if self.sidebar_local_loading() {
                        self.active_thread = None;
                        self.sidebar_open_failed(&status);
                    } else if matches!(
                        status.as_str(),
                        "Queued message removed" | "The injection guard stopped this turn."
                    ) {
                        self.status(&status);
                    } else {
                        self.notice(&status);
                    }
                    self.restore_provider_source();
                    if std::mem::take(&mut self.reload_after_attach) {
                        self.reload();
                    }
                }
                Event::Failure(error) => {
                    self.hosted_codex_provider = None;
                    self.invalidate_handoff();
                    self.switching_provider = None;
                    self.history_find = None;
                    self.scroll_history_loading = None;
                    self.pending_chat_quote = None;
                    if self.git_review_pending {
                        self.git_review_result(Err(error.clone()));
                    }
                    self.file_preview_target = None;
                    self.schedules_disconnected();
                    self.goal_launching = false;
                    self.pending_goal_draft = None;
                    self.restore_unsent_prompt();
                    self.connected = false;
                    self.waiting = false;
                    self.loading_models = None;
                    self.quota_loading = false;
                    self.chat_statuses.running.clear();
                    self.show_threads();
                    self.status(&error);
                    quota_redraw = true;
                    break;
                }
            }
        }
        if self.owner_catalog_changed && self.connected && !self.waiting {
            self.owner_catalog_changed = false;
            self.fetch_threads(None, true);
        }
        self.request_project_chat_pages();
        if !self.connected {
            let reason = self.sidebar_disconnect_reason();
            if self.sidebar_local_loading() {
                self.sidebar_open_failed(&reason);
            }
            window_installations::finish_owner_open(self, controller, Err(&reason));
            window_chat_takeover::finish_received(self, controller, None);
        }
        if owner_rows_changed || self.connected != was_connected {
            window_installations::refresh_chat_owners();
        }
        if redraw || self.views.transcript.working_spinner().is_some() != self.show_working_row() {
            self.show_text(transcript_position);
        }
        self.poll_history_find();
        if quota_changed && self.chat.automatic_model() && self.pending_prompt.is_none() {
            self.apply_chat_model();
            quota_redraw = false; // apply_chat_model already refreshed the quota display.
        }
        self.controls();
        if quota_redraw {
            self.show_quota();
        }
        if approval.is_none()
            && self.interaction_sheet.is_none()
            && self.interaction_to_dismiss.is_none()
            && self.embedded_chat.is_none()
            && self.presentation_window().isVisible()
            && self.presentation_window().attachedSheet().is_none()
        {
            approval = self.interaction_queue.pop_front();
        }
        approval
    }
}

enum TitleSnapshot {
    Prompt,
    Accept,
    Dismiss,
    Renamed(String),
}

struct Ivars(RefCell<Option<State>>);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSMenuItemValidation for Controller {
        #[unsafe(method(validateMenuItem:))]
        #[allow(non_snake_case)]
        fn validateMenuItem(&self, item: &NSMenuItem) -> bool {
            self.ivars().0.borrow().as_ref()
                .filter(|state| state.engine.as_ref().and_then(Engine::owner_workspace).is_some())
                .is_none_or(|state| state.owner_account_menu_item(item))
        }
    }

    unsafe impl NSApplicationDelegate for Controller {
        #[unsafe(method(applicationDidBecomeActive:))]
        fn refresh_chat_list(&self, _notification: &NSNotification) {
            // The primary registers before the app runs, so this includes `self`.
            for controller in installation_controllers() {
                if let Ok(mut ivars) = controller.ivars().0.try_borrow_mut()
                    && let Some(state) = ivars.as_mut()
                {
                    state.refresh_chats_on_focus();
                }
            }
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn closes_last(&self, _app: &NSApplication) -> bool { true }

        #[unsafe(method(applicationWillTerminate:))]
        fn terminate(&self, _notification: &NSNotification) {
            for controller in installation_controllers() {
                controller.shutdown();
            }
        }
    }

    unsafe impl NSTextDelegate for Controller {}

    unsafe impl NSTextViewDelegate for Controller {
        #[unsafe(method(textView:clickedOnLink:atIndex:))]
        unsafe fn text_view_clicked_on_link_at_index(&self, view: &NSTextView, link: &AnyObject, index: usize) -> bool {
            let Some(text) = link.downcast_ref::<NSString>() else { return false.into(); };
            let target = text.to_string();
            if target == window_inline_images::IMAGE_PREVIEW_LINK {
                return self.open_transcript_image(view, index).into();
            }
            if let Some(path) = target.strip_prefix("kraken:attachment:") {
                return self.save_chat_attachment(view, Path::new(path)).into();
            }
            self.update(|state| {
                if std::ptr::eq(view, &**state.views.transcript) {
                    if let Some((prefix, entry)) = [transcript::TOOL_GROUP_LINK_PREFIX, transcript::OUTPUT_LINK_PREFIX]
                        .into_iter().find_map(|prefix| {
                            target.strip_prefix(prefix)?.parse().ok().map(|entry| (prefix, entry))
                        }) {
                        if state.views.transcript.is_on_older_page(index)
                            && let Some(older) = state.scroll_older_page.take()
                        {
                            state.select_history_page(older);
                        } else {
                            state.scroll_older_page = None;
                        }
                        let transcript = state.history_transcript();
                        let page = if prefix == crate::transcript::TOOL_GROUP_LINK_PREFIX {
                            transcript.toggle_tool_group(entry)
                        } else {
                            transcript.toggle_output(entry)
                        };
                        if let Some(page) = page {
                            state.display_page.set(
                                (page + 1 < transcript.display_page_count()).then_some(page),
                            );
                            state.show_text(TranscriptPosition::Control(prefix, entry));
                        }
                    } else if let Some(id) = crate::handoff::source_link(&target) {
                        state.open_handoff_source(id);
                    } else if let Some(child) = target.strip_prefix(crate::transcript::SUBAGENT_LINK_PREFIX) {
                        state.find_subagent(child);
                    } else if let Some(reference) = FileReference::parse(&target) {
                        state.open_file_reference(reference);
                    }
                }
            });
            true
        }

        #[unsafe(method(textView:clickedOnCell:inRect:atIndex:))]
        fn clicked_on_image_cell(
            &self,
            view: &NSTextView,
            _cell: &ProtocolObject<dyn NSTextAttachmentCellProtocol>,
            _frame: NSRect,
            index: usize,
        ) {
            self.open_transcript_image(view, index);
        }

        /// Return sends from the composer; Shift+Return (and Option+Return) insert a newline.
        #[unsafe(method(textView:doCommandBySelector:))]
        fn text_view_do_command_by_selector(&self, view: &NSTextView, command: Sel) -> bool {
            let sends = self.composer_return_sends(view, command);
            if sends {
                if !self.submit_goal_command() {
                    self.update(|state| state.submit(Submit::Send));
                }
            }
            sends
        }
    }

    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowDidResize:))]
        fn terminal_resized(&self, notification: &NSNotification) {
            let Ok(mut ivars) = self.ivars().0.try_borrow_mut() else { return; };
            let Some(state) = ivars.as_mut() else { return; };
            let Some(window) = notification.object().and_then(|object| object.downcast::<NSWindow>().ok()) else { return; };
            let Some(shell) = state.shells.iter_mut().find(|shell| shell.window == window) else { return; };
            let (rows, cols) = grid_size(&shell.transcript);
            if shell.screen.resize(rows, cols, &shell.transcript)
                && let (Some(id), Some(engine)) = (&shell.id, &state.engine)
            {
                let _ = engine.send(Action::ResizeShell { id: id.clone(), rows, cols });
            }
        }

        #[unsafe(method(windowDidResignKey:))]
        fn terminal_resigned_key(&self, notification: &NSNotification) {
            let Some(window) = notification.object().and_then(|object| object.downcast::<NSWindow>().ok()) else {
                return;
            };
            let transcript = self.ivars().0.try_borrow().ok().and_then(|state| {
                state.as_ref()?.shells.iter()
                    .find(|shell| shell.window == window)
                    .map(|shell| shell.transcript.clone())
            });
            if let Some(transcript) = transcript {
                transcript.cancel_composition();
            }
        }

        #[unsafe(method(windowShouldClose:))]
        fn should_close_terminal(&self, window: &NSWindow) -> bool {
            let mut ivars = self.ivars().0.borrow_mut();
            match ivars.as_mut().filter(|state| state.connected) {
                Some(state) => {
                    let id = state.shells.iter()
                        .find(|shell| std::ptr::eq(&*shell.window, window))
                        .and_then(|shell| shell.id.clone());
                    id.is_none_or(|id| state.request(Action::StopShell(id), "Closing terminal…"))
                }
                None => true,
            }
        }

        #[unsafe(method(windowWillClose:))]
        fn auxiliary_window_closed(&self, notification: &NSNotification) {
            let Some(window)=notification.object().and_then(|object|object.downcast::<NSWindow>().ok()) else{return};
            self.update(|state| {
                state.shells.retain(|shell| !std::ptr::eq(&*shell.window, &*window));
                if state.file_preview.as_ref().is_some_and(|preview| preview.window == window) {
                    state.file_preview = None;
                }
                if state.git_review.as_ref().is_some_and(|review| review.window == window) {
                    state.git_review = None;
                }
            });
        }
    }

    impl Controller {
        #[unsafe(method(draftFollowUp:))]
        fn draft_follow_up(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.start_follow_up_draft(false));
        }

        #[unsafe(method(composerLayoutChanged:))]
        fn composer_layout_changed(&self, _notification: &NSNotification) {
            if let Ok(ivars) = self.ivars().0.try_borrow()
                && let Some(state) = ivars.as_ref()
            {
                state.update_composer_layout();
                state.views.chat_loading.show(state.sidebar_open.as_ref());
            }
        }

        #[unsafe(method(showSettings:))]
        fn show_settings(&self, _sender: Option<&AnyObject>) {
            let mut window = None;
            self.update(|state| {
                let settings = state.settings.get_or_insert_with(|| {
                    let settings = SettingsWindow::new(self.mtm(), self);
                    settings.set_models(&state.models);
                    settings
                });
                settings.refresh(&state.models, state.engine.is_some());
                if state.engine.as_ref().and_then(Engine::owner_workspace).is_some() {
                    settings.show_auto_compaction(state.owner_auto_compaction_percent);
                    if state.connected && state.owner_auto_compaction_percent.is_none()
                        && let Some(engine) = &state.engine
                    {
                        let _ = engine.send(Action::ReadOwnerAutoCompaction { initialize: None });
                    }
                }
                window = Some(settings.window.clone());
                state.refresh_compaction(true);
            });
            if let Some(window) = window {
                window.makeKeyAndOrderFront(None);
            }
        }

        #[unsafe(method(setPreferredNewChatModel:))]
        fn set_preferred_new_chat_model(&self, sender: &NSPopUpButton) {
            self.update(|state| {
                let model = match sender.indexOfSelectedItem() {
                    0 => None,
                    index if index > 0 && index <= state.models.len() as isize => {
                        Some(state.models[index as usize - 1].id.clone())
                    }
                    _ => return,
                };
                save_preferred_new_chat_model(model.as_deref());
                if state.chat.automatic_model() && !state.waiting {
                    state.apply_chat_model();
                }
            });
        }

        #[unsafe(method(setAutoCompactionPercent:))]
        fn set_auto_compaction_percent(&self, sender: &NSTextField) {
            let value = sender.stringValue().to_string();
            let percent = value.trim().parse::<u8>().ok().filter(|percent| (1..=100).contains(percent));
            let owner = self.ivars().0.borrow().as_ref()
                .is_some_and(|state| state.engine.as_ref().and_then(Engine::owner_workspace).is_some());
            if owner {
                self.update(|state| {
                    let Some(previous) = state.owner_auto_compaction_percent else { return };
                    if let Some(percent) = percent.filter(|&percent| percent != previous)
                        && state.request(Action::SetAutoCompactionPercent(percent), "Saving auto-compaction…")
                    {
                        sender.setEnabled(false);
                    } else {
                        sender.setStringValue(&NSString::from_str(&previous.to_string()));
                    }
                });
                return;
            }
            if let Some(percent) = percent {
                NSUserDefaults::standardUserDefaults().setInteger_forKey(
                    isize::from(percent), &NSString::from_str(AUTO_COMPACTION_PERCENT_KEY),
                );
                self.update(|state| {
                    if let Some(engine) = &state.engine {
                        let _ = engine.send(Action::SetAutoCompactionPercent(percent));
                    }
                });
            }
            sender.setStringValue(&NSString::from_str(&auto_compaction_percent().to_string()));
        }

        #[unsafe(method(saveWorkspaceCopy:))]
        fn save_workspace_copy(&self, _sender: Option<&AnyObject>) {
            let data = self.ivars().0.borrow().as_ref()
                .and_then(|state| state.file_preview.as_ref())
                .and_then(FilePreviewWindow::export_data);
            if let Some((name, data)) = data {
                window_file_preview::save_copy(self.mtm(), &name, &data);
            }
        }

        #[unsafe(method(zoomTranscriptImage:))]
        fn zoom_transcript_image(&self, sender: &NSButton) {
            let ivars = self.ivars().0.borrow();
            if let Some(preview) = ivars.as_ref().and_then(|state| state.image_preview.as_ref()) {
                preview.zoom(sender.tag());
            }
        }

        #[unsafe(method(saveTranscriptImage:))]
        fn save_transcript_image(&self, _sender: Option<&AnyObject>) {
            let export = self.ivars().0.borrow().as_ref()
                .and_then(|state| state.image_preview.as_ref())
                .map(ImagePreview::export_data);
            if let Some((name, bytes)) = export {
                window_file_preview::save_as(self.mtm(), &name, &bytes, "Save");
            }
        }

        #[unsafe(method(closeTranscriptImage:))]
        fn close_transcript_image(&self, _sender: Option<&AnyObject>) {
            let closed = self.ivars().0.borrow_mut().as_mut()
                .and_then(|state| {
                    let preview = state.image_preview.take()?;
                    Some((state.presentation_window(), preview))
                });
            if let Some((parent, preview)) = closed {
                parent.endSheet(&preview.window);
                preview.window.orderOut(None);
            }
        }

        #[unsafe(method(windowTimerFired:))]
        fn window_timer_fired(&self, timer: &NSTimer) {
            self.update(|state| {
                if state.schedules.timer.as_deref().is_some_and(|schedule| std::ptr::eq(timer, schedule)) {
                    state.schedules.timer = None;
                    state.schedules.timer_due = None;
                }
            });
            self.tick();
        }
        #[unsafe(method(cloudAction:))]
        fn cloud_action(&self, _sender: Option<&AnyObject>) {
            let (selection, workspace) = {
                let ivars = self.ivars().0.borrow();
                let Some(state) = ivars.as_ref().filter(|state| state.connected && !state.waiting && state.account == "ChatGPT") else { return };
                let selection = state.views.cloud_menu.indexOfSelectedItem();
                state.views.cloud_menu.selectItemAtIndex(0);
                (selection, state.projects.current().to_owned())
            };
            let action = match selection {
                1 => CloudAction::List,
                2..=4 => {
                    let Some(id) = prompt(self.mtm(), "Cloud Task ID", "") else { return };
                    match selection {
                        2 => CloudAction::Status(id),
                        3 => CloudAction::Diff(id),
                        _ => {
                            let alert = NSAlert::new(self.mtm());
                            alert.setMessageText(&NSString::from_str("Apply this cloud patch?"));
                            alert.setInformativeText(&NSString::from_str(&format!(
                                "Codex will apply the task's default patch to {}.",
                                workspace.display()
                            )));
                            alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                            alert.addButtonWithTitle(&NSString::from_str("Apply Patch"));
                            if alert.runModal() != NSAlertSecondButtonReturn { return; }
                            CloudAction::Apply(id)
                        }
                    }
                }
                5 => {
                    let Some((environment, prompt)) = cloud_submit_fields(self.mtm()) else { return };
                    CloudAction::Submit { environment, prompt }
                }
                6 => {
                    self.open_hosted_task();
                    return;
                }
                _ => return,
            };
            self.update(|state| {
                if state.connected && !state.waiting && state.projects.current() == workspace {
                    state.waiting = state.request(Action::Cloud { workspace, action }, "Running Cloud command…");
                }
            });
        }

        #[unsafe(method(openProjectTerminal:))]
        fn open_terminal(&self,_sender:Option<&AnyObject>) {
            let mut opened = None;
            self.update(|state| {
                if !state.connected || state.shells.len() >= SHELL_LIMIT {return;}
                let id = NSUUID::UUID().UUIDString().to_string();
                let workspace = state.projects.current().to_owned();
                let shell = ShellPanel::new(
                    self.mtm(), self, id.clone(), &workspace, state.projects.remote_host(), state.shells.len(),
                );
                let size = grid_size(&shell.transcript);
                if state.request(Action::OpenShell { id, workspace, size }, "Opening terminal…") {
                    opened = Some((shell.window.clone(), shell.input.clone()));
                    state.shells.push(shell);
                }
            });
            if let Some((window, input)) = opened {
                // AppKit may notify the previous terminal that it lost focus.
                window.makeKeyAndOrderFront(None);
                window.makeFirstResponder(Some(&input));
            }
        }

        #[unsafe(method(reconnectOwner:))]
        fn reconnect_owner(&self, _sender: Option<&AnyObject>) {
            let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm()));
            self.update(|state| {
                if state.connected || state.waiting || state.owner_reconnecting {
                    return;
                }
                let Some(link) = &state.owner_link else { return };
                state.owner_reconnecting = link.reconnect(move |result| {
                    DispatchQueue::main().exec_async(move || {
                        let mtm = MainThreadMarker::new().expect("main dispatch queue");
                        if let Some(controller) = target.get(mtm).load() {
                            controller.update(|state| {
                                state.owner_reconnecting = false;
                                if !state.connected {
                                    match result {
                                        Ok(()) => state.status("Restoring remote workspace…"),
                                        Err(error) => state.status(&error.to_string()),
                                    }
                                }
                            });
                        }
                    });
                });
                state.status(if state.owner_reconnecting {
                    "Reconnecting…"
                } else {
                    "Could not reconnect to the workspace."
                });
            });
        }

        #[unsafe(method(interruptTerminal:))]
        fn interrupt_terminal(&self,sender:Option<&AnyObject>) {
            let Some(sender)=sender.and_then(|sender|sender.downcast_ref::<NSButton>()) else{return;};
            self.update(|state| {
                if let Some(shell) = state.shells.iter().find(|shell| std::ptr::eq(sender, &*shell.interrupt))
                    && let Some(id) = shell.id.clone()
                {
                    shell.transcript.cancel_composition();
                    state.request(Action::WriteShell { id, text: "\u{3}".into() }, "Terminal interrupted");
                }
            });
        }

        #[unsafe(method(toggleTerminalDirectInput:))]
        fn toggle_terminal_direct_input(&self, sender: &NSButton) {
            self.update(|state| {
                if let Some(shell) = state.shells.iter_mut().find(|shell| {
                    std::ptr::eq(sender, &*shell.direct_input) && shell.id.is_some()
                }) {
                    shell.set_direct_input(sender.state() == NSControlStateValueOn);
                }
            });
        }

        #[unsafe(method(writeTerminalLine:))]
        fn write_shell(&self,sender:Option<&AnyObject>) {
            let Some(sender)=sender.and_then(|sender|sender.downcast_ref::<NSTextField>()) else{return;};
            self.update(|state| {
                let Some(index)=state.shells.iter().position(|shell|std::ptr::eq(sender,&*shell.input)) else{return;};
                let shell=&state.shells[index];
                let Some(id)=shell.id.clone() else{return;};
                let line=shell.input.stringValue().to_string();
                if line.len() >= SHELL_WRITE_LIMIT {
                    state.notice("The terminal line exceeds 4 KiB.");
                    return;
                }
                let text=format!("{line}\n");
                if state.request(Action::WriteShell {id,text},"Terminal input sent") {
                    state.shells[index].input.setStringValue(&NSString::from_str(""));
                }
            });
        }
        #[unsafe(method(showAccounts:))]
        fn show_accounts(&self, sender: &NSButton) {
            let menu = accounts_menu(self.mtm(), self);
            menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0., 0.), Some(sender));
        }

        #[unsafe(method(accountAction:))]
        fn account_action(&self, _sender: Option<&AnyObject>) {
            let action = {
                let ivars = self.ivars().0.borrow();
                let Some(state) = ivars.as_ref() else { return };
                if state.engine.as_ref().and_then(Engine::owner_workspace).is_some() {
                    let Some(action) = state.owner_codex_action().1 else { return };
                    action
                } else {
                    if state.codex_down.is_some() {
                        drop(ivars);
                        return self.restart_codex(sel!(restartCodex:), None);
                    }
                    if !state.connected || !state.chat_statuses.running.is_empty() || state.login_request {
                        return;
                    }
                    if state.login_browser_open {
                        Action::CancelLogin
                    } else if state.account == "Signed out" {
                        Action::BeginLogin
                    } else {
                        Action::Logout
                    }
                }
            };
            if matches!(action, Action::Logout) {
                let alert = NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str("Sign out of Codex?"));
                alert.setInformativeText(&NSString::from_str("Codex clients on this Mac that use the same saved credentials may need to sign in again."));
                alert.addButtonWithTitle(&NSString::from_str("Keep Signed In"));
                alert.addButtonWithTitle(&NSString::from_str("Sign Out"));
                if alert.runModal() != NSAlertSecondButtonReturn {return;}
            }
            let message = match action {
                Action::BeginLogin => "Opening Codex sign-in…",
                Action::CancelLogin => "Canceling Codex sign-in…",
                _ => "Signing out of Codex…",
            };
            self.update(|state| state.login_request = state.request(action, message));
        }

        #[unsafe(method(restartCodex:))]
        fn restart_codex(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                state.request(Action::RestartCodex, "Restarting Codex…");
            });
        }

        #[unsafe(method(claudeSignIn:))]
        fn claude_sign_in(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                let message = if state.owner_accounts.is_some_and(|status| status.can_cancel_claude) {
                    "Canceling Claude sign-in…"
                } else {
                    "Opening Claude sign-in…"
                };
                state.request(
                    Action::ClaudeAccount(ClaudeAccountChange::SignIn),
                    message,
                );
            });
        }

        #[unsafe(method(claudeSignOut:))]
        fn claude_sign_out(&self, _sender: Option<&AnyObject>) {
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(&NSString::from_str("Sign out of Claude?"));
            alert.setInformativeText(&NSString::from_str(
                "Claude Code in Terminal and other apps on this Mac use the same sign-in and will need to sign in again.",
            ));
            alert.addButtonWithTitle(&NSString::from_str("Keep Signed In"));
            alert.addButtonWithTitle(&NSString::from_str("Sign Out"));
            if alert.runModal() != NSAlertSecondButtonReturn {
                return;
            }
            self.update(|state| {
                state.request(
                    Action::ClaudeAccount(ClaudeAccountChange::SignOut),
                    "Signing out of Claude…",
                );
            });
        }

        #[unsafe(method(toggleAutoApprove:))]
        fn toggle_auto_approve(&self, _sender: Option<&AnyObject>) {
            let (auto_approve, guard) = safety_settings();
            let auto_approve = !auto_approve;
            if auto_approve {
                let alert = NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str("Approve tool requests automatically?"));
                alert.setInformativeText(&NSString::from_str(if guard {
                    "Claude and Codex will run commands and edit files without asking. The injection guard still stops a turn when tool output looks like a prompt injection, and tool requests ask first until you reply."
                } else {
                    "Claude and Codex will run commands and edit files without asking. The injection guard is off, so nothing screens tool output first."
                }));
                alert.addButtonWithTitle(&NSString::from_str("Turn On"));
                alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                if alert.runModal() != NSAlertFirstButtonReturn {
                    // A settings checkbox has already changed its displayed state.
                    self.update(|_| {});
                    return;
                }
            }
            self.apply_safety(auto_approve, guard);
        }

        #[unsafe(method(revokeProjectChatApproval:))]
        fn revoke_project_chat_approval(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                state.request(
                    Action::RevokeProjectChatApproval,
                    "Project chat creation will ask for approval",
                );
            });
        }

        #[unsafe(method(showComputerUsePermissions:))]
        fn show_computer_use_permissions(&self, _sender: Option<&AnyObject>) {
            let parent = self.ivars().0.borrow().as_ref().map(State::presentation_window);
            if let Some(parent) = parent.filter(|window| window.attachedSheet().is_none()) {
                computer_use_permissions_alert(self.mtm())
                    .beginSheetModalForWindow_completionHandler(&parent, None);
            }
        }

        #[unsafe(method(enableMacNotifications:))]
        fn enable_mac_notifications(&self, _sender: Option<&AnyObject>) {
            let alert = notifications_alert(self.mtm());
            if alert.runModal() != NSAlertFirstButtonReturn {
                return;
            }
            let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm()));
            window_notifications::enable(move |enabled| {
                let target = Arc::clone(&target);
                DispatchQueue::main().exec_async(move || {
                    let mtm = MainThreadMarker::new().expect("main dispatch queue");
                    if let Some(controller) = target.get(mtm).load() {
                        controller.update(|state| state.status(if enabled {
                            "Mac notifications enabled"
                        } else {
                            "Notifications are off. Check System Settings → Notifications."
                        }));
                    }
                });
            });
        }

        #[unsafe(method(toggleKeepAwake:))]
        fn toggle_keep_awake(&self, _sender: Option<&AnyObject>) {
            let on = !keep_awake_setting();
            NSUserDefaults::standardUserDefaults().setBool_forKey(on, &NSString::from_str(KEEP_AWAKE_KEY));
            if let Some(menu) = agent_menu(self.mtm()) {
                show_keep_awake(&menu, on);
            }
            self.update(|state| {
                state.keep_awake = on;
                state.status(if on {
                    "The Mac stays awake while a chat is running"
                } else {
                    "The Mac can sleep while chats run"
                });
            });
        }

        #[unsafe(method(toggleInjectionGuard:))]
        fn toggle_injection_guard(&self, _sender: Option<&AnyObject>) {
            let (auto_approve, guard) = safety_settings();
            self.apply_safety(auto_approve, !guard);
        }

        #[unsafe(method(claudeStatus:))]
        fn claude_status(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                state.request(
                    Action::ClaudeAccount(ClaudeAccountChange::Status),
                    "Checking Claude sign-in…",
                );
            });
        }

        #[unsafe(method(showQuota:))]
        fn show_quota(&self, sender: Option<&AnyObject>) {
            let Some(anchor) = sender.and_then(|sender| sender.downcast_ref::<NSButton>()) else {
                return;
            };
            self.update(|state| {
                let Some(tile) = state.views.quota.tiles
                    .iter()
                    .find(|tile| tile.provider as isize == anchor.tag()) else {
                        return;
                    };
                state.views.quota.provider = tile.provider;
                state.show_quota_details();
                state.views.quota.popover.showRelativeToRect_ofView_preferredEdge(
                    anchor.bounds(), anchor, NSRectEdge::MaxX,
                );
            });
        }

        #[unsafe(method(showContextUsage:))]
        fn show_context_usage(&self, sender: &NSButton) {
            let popover = self.ivars().0.borrow().as_ref().map(|state| {
                state.views.context_meter.popover.clone()
            });
            if let Some(popover) = popover {
                popover.showRelativeToRect_ofView_preferredEdge(
                    sender.bounds(), sender, NSRectEdge::MaxY,
                );
            }
        }

        #[unsafe(method(refreshQuota:))]
        fn refresh_quota(&self, _sender: Option<&AnyObject>) {
            self.update(State::refresh_quota);
        }

        #[unsafe(method(sendPrompt:))]
        fn send(&self, _sender: Option<&AnyObject>) {
            if self.submit_goal_command() {return;}
            self.update(|state| state.submit(Submit::Send));
        }

        #[unsafe(method(steerTurn:))]
        fn steer(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.submit(Submit::Steer));
        }

        #[unsafe(method(attachPromptFiles:))]
        fn attach(&self, _sender: Option<&AnyObject>) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setCanChooseDirectories(false);
            panel.setCanChooseFiles(true);
            panel.setAllowsMultipleSelection(true);
            if panel.runModal() != NSModalResponseOK { return; }
            let files = panel.URLs().iter()
                .filter_map(|url| url.path().map(|path| PathBuf::from(path.to_string())))
                .collect::<Vec<_>>();
            self.update(|state| state.add_attachments(files));
        }

        /// Files dropped or pasted on the message editor.
        #[unsafe(method(attachDroppedFiles:))]
        fn attach_dropped(&self, paths: &objc2_foundation::NSArray<NSString>) {
            let files = paths.iter().map(|path| PathBuf::from(path.to_string())).collect();
            self.update(|state| state.add_attachments(files));
        }

        #[unsafe(method(clearPromptAttachments:))]
        fn clear_attachments(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                state.attachments.clear();
                state.show_attachments();
            });
        }

        #[unsafe(method(removePromptAttachment:))]
        fn remove_attachment(&self, sender: &NSButton) {
            self.update(|state| {
                let index = sender.tag() as usize;
                if index < state.attachments.len() {
                    state.attachments.remove(index);
                    state.show_attachments();
                }
            });
        }

        #[unsafe(method(queueAction:))]
        fn queue_action(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                let index = state.views.queue.indexOfSelectedItem();
                state.views.queue.selectItemAtIndex(0);
                if index == 1 {
                    state.refresh_queue();
                    return;
                }
                if state.queue_error.is_some() { return; }
                let Some(position) = usize::try_from(index).ok().and_then(|index| index.checked_sub(2)) else {return};
                let (Some(thread),Some(entry)) = (state.active_thread.clone(),state.queue.get(position / 2)) else {return};
                let action = if position % 2 == 0 {
                    Action::RunQueued {thread,workspace:state.projects.current().to_owned(),item:entry.id.clone()}
                } else {
                    Action::RemoveQueued {thread,item:entry.id.clone()}
                };
                state.waiting = state.request(action,"Updating queue…");
            });
        }

        #[unsafe(method(loadModels:))]
        fn load_models(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if !state.waiting {
                    if !state.chat.automatic_model() && state.selected_model().is_some() {
                        state.save_model_options();
                    }
                    state.fetch_models(true);
                }
            });
        }

        #[unsafe(method(selectModel:))]
        fn select_model(&self, _sender: Option<&AnyObject>) {
            let mut handoff = None;
            self.update(|state| {
                if state.active_thread.is_some() && state.uses_local_inference() && state.selected_model().is_none() {
                    state.invalidate_handoff();
                    state.apply_chat_model();
                    return;
                }
                if state.model_changes_provider() {
                    handoff = state.selected_model().cloned();
                    return;
                }
                let selected_index = state.views.models.indexOfSelectedItem();
                state.update_efforts();
                state.update_speed(None);
                let options = state.turn_options();
                state.invalidate_handoff();
                state.chat.model_chosen = true;
                state.chat.options = options;
                state.views.models.selectItemAtIndex(selected_index);
                state.update_efforts();
                state.update_speed(None);
                state.show_quota();
                state.show_status();
            });
            if let Some(model) = handoff {
                self.review_handoff(Some(model), None);
            }
        }

        #[unsafe(method(selectTurnOptions:))]
        fn select_turn_options(&self, _sender: Option<&AnyObject>) {
            self.update(State::save_model_options);
        }

        #[unsafe(method(continueWithProvider:))]
        fn continue_with_provider(&self, _sender: Option<&AnyObject>) {
            self.review_handoff(None, None);
        }

        #[unsafe(method(showTurnPlan:))]
        fn show_turn_plan(&self,_sender:Option<&AnyObject>) {
            let plan=self.ivars().0.borrow().as_ref().map(|state|state.plan.clone());
            if let Some(plan)=plan.filter(|plan|!plan.is_empty()) {
                plan_alert(self.mtm(), &plan).runModal();
            }
        }

        #[unsafe(method(goalAction:))]
        fn goal_action(&self,_sender:Option<&AnyObject>) {
            let (action,thread,objective,budget)={
                let ivars=self.ivars().0.borrow();
                let Some(state)=ivars.as_ref().filter(|state|!state.waiting) else{return};
                let thread=state.active_thread.clone();
                let menu=&state.views.goal;
                let action=menu.indexOfSelectedItem();
                menu.selectItemAtIndex(0);
                let objective=state.goal.as_ref().map(|goal|goal.objective.clone()).unwrap_or_default();
                let budget=state.goal.as_ref().and_then(|goal|goal.budget);
                (action,thread,objective,budget)
            };
            if action==2 {
                self.start_goal(sel!(startGoal:), None);
                return;
            }
            let Some(thread)=thread else{return;};
            let change=match action {
                1=>GoalAction::Read {show:true},
                6=>{
                    let Some((objective,budget))=goal_fields(self.mtm(),&objective,budget,false) else{return};
                    GoalAction::Set {objective,budget}
                }
                3=>GoalAction::Pause,
                4=>GoalAction::Resume,
                5=>{
                    let alert=NSAlert::new(self.mtm());
                    alert.setMessageText(&NSString::from_str("Clear this chat’s goal?"));
                    alert.addButtonWithTitle(&NSString::from_str("Keep Goal"));
                    alert.addButtonWithTitle(&NSString::from_str("Clear Goal"));
                    if alert.runModal()!=NSAlertSecondButtonReturn{return;}
                    GoalAction::Clear
                }
                _=>return,
            };
            self.update(|state| {
                if state.active_thread.as_deref()==Some(&thread) && !state.waiting {
                    state.waiting=state.request(Action::Goal {thread,change},"Reading goal…");
                }
            });
        }

        #[unsafe(method(startGoal:))]
        fn start_goal(&self, _sender: Option<&AnyObject>) {
            let available = self.ivars().0.borrow().as_ref().is_some_and(|state| {
                state.connected && !state.waiting && !state.archived
            });
            if available {
                self.show_chat(sel!(showChat:), None);
                if let Some((objective, budget)) = goal_fields(self.mtm(), "", None, true) {
                    self.launch_goal(objective, budget, None);
                }
            }
        }

        #[unsafe(method(toggleGoal:))]
        fn toggle_goal(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if !state.connected || state.waiting || state.archived {
                    return;
                }
                let (Some(thread), Some(goal)) = (state.active_thread.clone(), &state.goal) else {
                    return;
                };
                let (change, message) = match goal.status.as_str() {
                    "active" => (GoalAction::Pause, "Pausing goal…"),
                    "paused" => (GoalAction::Resume, "Resuming goal…"),
                    _ => return,
                };
                state.waiting = state.request(Action::Goal { thread, change }, message);
            });
        }

        #[unsafe(method(inspectGit:))]
        fn inspect_git(&self,_sender:Option<&AnyObject>) {
            let choice = {
                let ivars=self.ivars().0.borrow();
                let Some(state)=ivars.as_ref().filter(|state|!state.waiting && state.connected) else{return;};
                let choice=state.views.git.indexOfSelectedItem();
                state.views.git.selectItemAtIndex(0);
                if state.projects.remote_host().is_some() && !(1..=3).contains(&choice) {
                    return;
                }
                choice
            };
            if let Some(scope) = match choice {
                2 => Some(ReviewScope::Staged),
                3 => Some(ReviewScope::Unstaged),
                _ => None,
            } {
                self.update(|state| state.open_git_review(self, scope));
                return;
            }
            if choice==5 {
                let panel=NSOpenPanel::openPanel(self.mtm());
                panel.setCanChooseFiles(false);
                panel.setCanChooseDirectories(true);
                panel.setCanCreateDirectories(true);
                panel.setMessage(Some(&NSString::from_str("Choose an empty folder for the new worktree.")));
                if panel.runModal()!=NSModalResponseOK {return;}
                let Some(folder)=panel.URL().and_then(|url|url.path()).map(|path|PathBuf::from(path.to_string())) else{return};
                let Some(branch)=prompt(self.mtm(),"New Worktree Branch","") else{return};
                self.update(|state| {
                    if !state.waiting {
                        state.waiting=state.request(Action::CreateWorktree {workspace:state.projects.current().to_owned(),folder,branch},"Creating worktree…");
                    }
                });
                return;
            }
            if choice == 4 {
                self.update(|state| {
                    let workspace = state.projects.current().to_owned();
                    state.waiting = state.request(Action::ListWorktrees(workspace), "Reading Git worktrees…");
                });
                return;
            }
            if choice == 11 {
                self.update(|state| {
                    let workspace = state.projects.current().to_owned();
                    state.waiting = state.request(Action::PrepareWorktreeTransfer(workspace), "Checking worktree changes…");
                });
                return;
            }
            if choice == 12 {
                self.update(State::prepare_worktree_chat);
                return;
            }
            if (7..=9).contains(&choice) {
                let title=match choice {
                    7=>"Switch to Local Branch",
                    8=>"Stage File by Project-Relative Path",
                    _=>"Unstage File by Project-Relative Path",
                };
                let Some(value)=prompt(self.mtm(),title,"") else{return;};
                let change=match choice {
                    7=>GitChange::SwitchBranch(value),
                    8=>GitChange::Stage(value),
                    _=>GitChange::Unstage(value),
                };
                self.update(|state| {
                    if !state.waiting {
                        state.waiting=state.request(Action::ChangeGit {
                            workspace:state.projects.current().to_owned(),
                            change,
                        },"Updating Git…");
                    }
                });
                return;
            }
            self.update(|state| {
                let view=match choice {
                    1=>GitView::Status,
                    6=>GitView::Branches,
                    10=>GitView::WorktreeHandoff,
                    _=>return,
                };
                state.waiting=state.request(Action::ReadGit {workspace:state.projects.current().to_owned(),view},"Reading Git…");
            });
        }

        #[unsafe(method(openGitChanges:))]
        fn open_git_changes(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.open_git_review(self, ReviewScope::Unstaged));
        }

        #[unsafe(method(gitReviewScope:))]
        fn git_review_scope(&self, _sender: Option<&AnyObject>) {
            self.update(State::git_review_scope_changed);
        }

        #[unsafe(method(refreshGitReview:))]
        fn refresh_git_review(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.request_git_review(None));
        }

        #[unsafe(method(updateGitReviewIndex:))]
        fn update_git_review_index(&self, _sender: Option<&AnyObject>) {
            self.approve_git_update(false);
        }

        #[unsafe(method(selectGitReviewFile:))]
        fn select_git_review_file(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.request_git_review(None));
        }

        #[unsafe(method(selectGitReviewHunk:))]
        fn select_git_review_hunk(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.select_git_hunk());
        }

        #[unsafe(method(openGitFeedback:))]
        fn open_git_feedback(&self, _sender: Option<&AnyObject>) {
            self.update(State::open_git_feedback);
        }

        #[unsafe(method(closeGitFeedback:))]
        fn close_git_feedback(&self, _sender: Option<&AnyObject>) {
            self.update(State::close_git_feedback);
        }

        #[unsafe(method(selectGitFeedbackLine:))]
        fn select_git_feedback_line(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.select_git_feedback_line());
        }

        #[unsafe(method(addGitFeedbackToDraft:))]
        fn add_git_feedback(&self, _sender: Option<&AnyObject>) {
            self.update(State::add_git_feedback);
        }

        #[unsafe(method(updateGitReviewHunk:))]
        fn update_git_review_hunk(&self, _sender: Option<&AnyObject>) {
            self.approve_git_update(true);
        }

        #[unsafe(method(prepareGitCommit:))]
        fn prepare_git_commit(&self, _sender: Option<&AnyObject>) {
            self.update(State::prepare_git_commit);
        }

        #[unsafe(method(createGitCommit:))]
        fn create_git_commit(&self, _sender: Option<&AnyObject>) {
            self.update(State::create_git_commit);
        }

        #[unsafe(method(closeGitCommit:))]
        fn close_git_commit(&self, _sender: Option<&AnyObject>) {
            self.update(State::close_git_commit);
        }

        #[unsafe(method(prepareGitPullRequest:))]
        fn prepare_git_pull_request(&self, _sender: Option<&AnyObject>) {
            self.update(State::open_git_pull_request);
        }

        #[unsafe(method(closeGitPullRequest:))]
        fn close_git_pull_request(&self, _sender: Option<&AnyObject>) {
            self.update(State::close_git_pull_request);
        }

        #[unsafe(method(selectGitPullRequestBase:))]
        fn select_git_pull_request_base(&self, _sender: Option<&AnyObject>) {
            self.update(State::refresh_git_pull_request);
        }

        #[unsafe(method(refreshGitPullRequest:))]
        fn refresh_git_pull_request(&self, _sender: Option<&AnyObject>) {
            self.update(State::refresh_git_pull_request);
        }

        #[unsafe(method(selectGitPullRequestSection:))]
        fn select_git_pull_request_section(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.select_git_pull_request_section());
        }

        #[unsafe(method(copyGitPullRequestDraft:))]
        fn copy_git_pull_request_draft(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.copy_git_pull_request());
        }

        #[unsafe(method(openGitPullRequestLink:))]
        fn open_git_pull_request_link(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.open_git_pull_request_link());
        }

        #[unsafe(method(stepGitReviewFile:))]
        fn step_git_review_file(&self, sender: &NSButton) {
            self.update(|state| state.step_git_review_file(sender.tag()));
        }

        #[unsafe(method(gitReviewLayout:))]
        fn git_review_layout(&self, _sender: Option<&AnyObject>) {
            self.update(|state| state.git_review_layout_changed());
        }

        #[unsafe(method(reviewChanges:))]
        fn review_changes(&self, _sender: Option<&AnyObject>) {
            let choice = {
                let ivars = self.ivars().0.borrow();
                let Some(state) = ivars.as_ref().filter(|state| {
                    !state.waiting && !state.streaming() && state.projects.remote_host().is_none()
                }) else { return };
                let choice = state.views.review.indexOfSelectedItem();
                state.views.review.selectItemAtIndex(0);
                choice
            };
            let target = match choice {
                1 => ReviewTarget::WorkingTree,
                2 => {
                    let Some(value) = prompt(self.mtm(), "Review Against Base Branch", "") else { return };
                    ReviewTarget::BaseBranch(value)
                }
                3 => {
                    let Some(value) = prompt(self.mtm(), "Review Commit SHA", "") else { return };
                    ReviewTarget::Commit(value)
                }
                4 => {
                    let Some(value) = prompt(self.mtm(), "Code Review Instructions", "") else { return };
                    ReviewTarget::Instructions(value)
                }
                _ => return,
            };
            self.update(|state| {
                if state.waiting || state.active_thread.is_none() || state.streaming() { return; }
                state.show_latest_history();
                state.show_text(TranscriptPosition::End);
                state.waiting = state.request(Action::ReviewChanges {
                    workspace: state.projects.current().to_owned(),
                    target,
                },"Starting review…");
            });
        }

        #[unsafe(method(findInTranscript:))]
        fn find_in_transcript(&self, _sender: Option<&AnyObject>) {
            let Some(query) = prompt(self.mtm(), "Find in Transcript", "") else {return};
            self.update(|state| state.find_transcript(query));
        }

        #[unsafe(method(showOlderHistory:))]
        fn older_history(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if state.waiting {return;}
                state.history_find = None;
                state.scroll_older_page = None;
                if let Some(previous) = state.history_display_page().checked_sub(1) {
                    state.display_page.set(Some(previous));
                } else if state.history_index < state.earlier_pages.len() {
                    state.history_index += 1;
                    state.display_page.set(None);
                } else {
                    let Some((_, action)) = state.earlier_history_request(state.history_index) else { return };
                    state.waiting = state.request(action, "Loading earlier messages…");
                    return;
                }
                state.show_text(TranscriptPosition::End);
                state.status("Earlier messages");
            });
        }

        #[unsafe(method(showNewerHistory:))]
        fn newer_history(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if state.waiting || state.showing_live_history() { return; }
                state.history_find = None;
                state.scroll_older_page = None;
                let mut next = state.history_display_page() + 1;
                if next == state.history_transcript().display_page_count() {
                    if state.history_index == 0 { return; }
                    state.history_index -= 1;
                    next = 0;
                }
                state.display_page.set(if next + 1 == state.history_transcript().display_page_count() {
                    None
                } else {
                    Some(next)
                });
                state.show_text(TranscriptPosition::Start);
                state.status(if state.showing_live_history() { "Latest messages" } else { "Newer messages" });
            });
        }

        #[unsafe(method(showLatestHistory:))]
        fn latest_history(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if state.history_find.as_ref().is_some_and(HistoryFind::loading) { return; }
                state.history_find = None;
                state.show_latest_history();
                state.show_text(TranscriptPosition::End);
                state.status("Latest messages");
            });
        }

        #[unsafe(method(transcriptViewportChanged:))]
        fn transcript_viewport_changed(&self, _notification: &NSNotification) {
            // AppKit also posts synchronously during rendering. show_text and
            // controls refresh the button after those layout changes finish.
            if let Ok(state) = self.ivars().0.try_borrow()
                && let Some(state) = state.as_ref()
            {
                state.update_transcript_jump();
                state.views.transcript.refresh_copy_hover();
            }
        }

        #[unsafe(method(stopTurn:))]
        fn stop(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if let Some(engine) = state.engine.as_ref().filter(|engine| engine.owner_workspace().is_some()) {
                    let Some(target) = state.owner_turn_target.clone().filter(|target| {
                        state.active_thread.as_deref() == Some(target.thread.as_str())
                    }) else {
                        state.status("Waiting for the owner to identify the active turn.");
                        return;
                    };
                    let result = engine.stop_owner_turn(target);
                    state.status(match result { Ok(()) => "Stopping…", Err(error) => error });
                } else {
                    state.request(Action::Interrupt, "Stopping…");
                }
            });
        }

        #[unsafe(method(newThread:))]
        fn new_thread(&self, _sender: Option<&AnyObject>) {
            self.update(State::cancel_sidebar_open);
            window_installations::new_chat(self);
        }

        #[unsafe(method(reloadRunLocations:))]
        fn reload_run_locations(&self, _notification: &NSNotification) {
            window_installations::refresh_locations();
            if self.ivars().0.borrow().as_ref().is_some_and(|state| !state.demo && state.all_project_chats.is_some()) {
                window_installations::connect_saved_workspaces(self);
            }
        }

        #[unsafe(method(selectRunLocation:))]
        fn select_run_location(&self, _sender: Option<&AnyObject>) {
            window_installations::select(self);
        }

        #[unsafe(method(installationWindowClosed:))]
        fn installation_window_closed(&self, _notification: &NSNotification) {
            // Installation windows share one place on screen; closing it closes Kraken, as before.
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        #[unsafe(method(showChat:))]
        fn show_chat(&self, _sender: Option<&AnyObject>) {
            window_installations::dismiss_embedded_chat(self);
            self.update(|state| {
                state.cancel_sidebar_open();
                state.show_scheduled(false);
                state.mark_active_chat_viewed();
                state.presentation_window().makeFirstResponder(Some(&state.views.input));
            });
        }

        #[unsafe(method(showScheduled:))]
        fn show_scheduled(&self, _sender: Option<&AnyObject>) {
            window_installations::dismiss_embedded_chat(self);
            self.update(State::cancel_sidebar_open);
            self.open_schedule_manager();
        }

        #[unsafe(method(selectScheduleEntry:))]
        fn select_schedule_entry(&self, _sender: Option<&AnyObject>) {
            self.hosted_schedule_selection();
        }

        #[unsafe(method(hostedScheduleTimer:))]
        fn hosted_schedule_timer(&self, _timer: &NSTimer) {
            self.refresh_hosted_schedules();
        }

        #[unsafe(method(createSchedule:))]
        fn create_schedule(&self, _sender: Option<&AnyObject>) {
            self.create_schedule_from_pane();
        }

        #[unsafe(method(scheduleAction:))]
        fn schedule_action(&self, sender: &NSButton) {
            self.schedule_pane_action(sender.tag());
        }

        #[unsafe(method(commandMenu:))]
        fn command_menu(&self, _sender: Option<&AnyObject>) {
            self.show_command_menu();
        }

        #[unsafe(method(dictateMessage:))]
        fn dictate_message(&self, _sender: Option<&AnyObject>) {
            let composer = {
                let state = self.ivars().0.borrow();
                state.as_ref().filter(|state| state.can_dictate())
                    .map(|state| (state.presentation_window(), state.views.input.clone()))
            };
            if let Some((window, input)) = composer
                && !window_dictation::with_command(&window, &input, NSMenu::performActionForItemAtIndex)
            {
                self.update(|state| state.status("Start Dictation is unavailable. Check Dictation in Keyboard settings."));
            }
        }

        #[unsafe(method(closeChatOrWindow:))]
        fn close_chat_or_window(&self, _sender: Option<&AnyObject>) {
            let app = NSApplication::sharedApplication(self.mtm());
            if app.modalWindow().is_some() { return; }
            let Some(window) = app.keyWindow() else { return; };
            let state = self.ivars().0.borrow();
            let on_schedule = state
                .as_ref()
                .filter(|state| window == state.views.window)
                .is_some_and(|state| !state.views.schedule_pane.view.isHidden());
            drop(state);
            if on_schedule {
                self.show_chat(sel!(showChat:), None);
            } else {
                window.performClose(None);
            }
        }

        #[unsafe(method(selectThread:))]
        fn select_thread(&self, sender: &NSButton) {
            self.select_sidebar_saved(sender, false);
        }

        #[unsafe(method(selectThreadOnOwner:))]
        fn select_thread_on_owner(&self, sender: &NSButton) {
            self.select_sidebar_saved(sender, true);
        }

        #[unsafe(method(selectLinkedThread:))]
        fn select_linked_thread(&self, sender: &NSButton) {
            let row = {
                let ivars = self.ivars().0.borrow();
                let Some(state) = ivars.as_ref() else { return; };
                if state.archived {
                    state.status("Choose Restore from Archive in the chat’s ••• menu to reopen it.");
                    return;
                }
                let Ok(index) = usize::try_from(sender.tag()) else { return; };
                state.views.threads.linked_chat(index)
            };
            if let Some(row) = row {
                self.queue_sidebar_chat(window_chat_loading::SidebarTarget::Linked(row));
            }
        }

        #[unsafe(method(retrySidebarChat:))]
        fn retry_sidebar_chat_action(&self, _sender: Option<&AnyObject>) {
            self.retry_sidebar_chat();
        }

        #[unsafe(method(chatsViewportChanged:))]
        fn chats_viewport_changed(&self, _notification: &NSNotification) {
            if let Ok(mut ivars) = self.ivars().0.try_borrow_mut()
                && let Some(state) = ivars.as_mut()
            {
                state.load_more_chats();
            }
        }

        #[unsafe(method(searchThreads:))]
        fn search_threads(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if state.waiting { return; }
                let search = state.views.search.stringValue().to_string();
                if search.len() > 512 { state.notice("Search exceeds 512 bytes."); return; }
                state.search = search.trim().to_owned();
                state.reload();
            });
        }

        #[unsafe(method(selectChatScope:))]
        fn select_chat_scope(&self, sender: &NSPopUpButton) {
            if sender.indexOfSelectedItem() != 1 {
                window_installations::dismiss_embedded_chat(self);
            }
            self.update(|state| {
                if state.waiting || state.engine.as_ref().and_then(Engine::owner_workspace).is_some() {
                    return;
                }
                if sender.indexOfSelectedItem() == 1 {
                    state.all_project_chats = Some(AllProjectChats::new(state.projects.entries()));
                } else {
                    state.all_project_chats = None;
                    state.threads.clear();
                    state.next_cursor = None;
                }
                state.reload();
            });
        }

        #[unsafe(method(toggleArchives:))]
        fn toggle_archives(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if state.waiting { return; }
                state.cancel_sidebar_open();
                state.archived = !state.archived;
                state.views.archives.setTitle(&NSString::from_str(if state.archived { "Active Chats" } else { "Archives" }));
                state.reload();
            });
        }

        #[unsafe(method(togglePinnedThreads:))]
        fn toggle_pins(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if state.waiting { return; }
                state.pinned_only = !state.pinned_only;
                state.views.pinned_filter.setTitle(&NSString::from_str(if state.pinned_only {"All Chats"} else {"Pinned"}));
                state.reload();
            });
        }

        #[unsafe(method(addChatContext:))]
        fn add_chat_context(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                let menu = &state.views.chat_context;
                let selected = menu.indexOfSelectedItem();
                menu.selectItemAtIndex(0);
                if selected <= 0 || state.waiting || state.pending_chat_quote.is_some() { return; }
                let id = state.other_chats().nth((selected-1) as usize).map(|thread| thread.id.clone());
                if let Some(id) = id {
                    state.waiting = state.request(Action::QuoteChat {id,workspace:state.projects.current().to_owned()}, "Reading saved chat…");
                    if state.waiting {
                        state.pending_chat_quote = Some(state.chat.id);
                    }
                }
            });
        }

        #[unsafe(method(selectProject:))]
        fn select_project(&self, _sender: Option<&AnyObject>) {
            window_installations::dismiss_embedded_chat(self);
            self.update(|state| {
                state.cancel_sidebar_open();
                let index = state.views.projects.indexOfSelectedItem();
                if let Some(project) = usize::try_from(index).ok().and_then(|index| state.projects.entries().get(index)) {
                    let folder = project.folder.clone();
                    state.switch_project(&folder);
                }
            });
        }

        #[unsafe(method(projectAction:))]
        fn project_action(&self, _sender: Option<&AnyObject>) {
            let (action, current) = {
                let ivars = self.ivars().0.borrow();
                let Some(state) = ivars.as_ref().filter(|state| !state.waiting) else { return; };
                let action = state.views.project_actions.indexOfSelectedItem();
                state.views.project_actions.selectItemAtIndex(0);
                if state.inspection_only() && !matches!(action, 17..=19) {
                    return;
                }
                if state.projects.remote_host().is_some() && matches!(action, 1..=5 | 10 | 15) {
                    return;
                }
                let name = state.projects.entries().iter().find(|p| p.folder == state.projects.current()).map(|p| p.name.clone()).unwrap_or_default();
                (action, name)
            };
            if action == 15 {
                self.open_remote_projects();
                return;
            }
            if action == 16 {
                window_workspace_transfer::start(self);
                return;
            }
            if action == 17 {
                window_managed_jobs::open(self);
                return;
            }
            if action == 18 {
                window_managed_file_edits::open(self);
                return;
            }
            if action == 19 {
                window_managed_jobs::open_inventory(self);
                return;
            }
            if action == 20 {
                window_installations::sync_configuration(self);
                return;
            }
            if action==11 {
                self.open_schedule_manager();
                return;
            }
            if action == 5 {
                self.update(|state| state.open_skills(self));
                return;
            }
            if action == 13 {
                self.update(|state| {
                    let Some(thread) = state.chat.thread.clone().filter(|id| !claude_store::is_thread(id)) else {
                        state.status("Open a Codex chat to choose its permission profile.");
                        return;
                    };
                    if state.archived || state.streaming() {
                        state.status("Open an idle Codex chat to change its permission profile.");
                        return;
                    }
                    let workspace = state.projects.current().to_owned();
                    state.waiting = state.request(Action::ChatPermissions { workspace, thread, profile: None, reply: None },
                        "Reading Codex permission profiles…");
                });
                return;
            }
            if action == 14 {
                self.update(|state| {
                    let workspace = state.projects.current().to_owned();
                    state.waiting = state.request(Action::ProjectCodexSettings { workspace, edit: None, include_plugins: true, reply: None },
                        "Reading workspace Codex settings…");
                });
                return;
            }
            if action == 7 {
                self.update(State::open_mcp_inventory);
                return;
            }
            if action == 6 {
                self.update(|state| {
                    let workspace = state.projects.current().to_owned();
                    state.request_plugins(workspace, crate::engine::PluginCommand::Catalogue);
                });
                return;
            }
            if action == 8 {
                self.update(State::open_app_inventory);
                return;
            }
            if let Some(kind)=match action {
                9=>Some(Inventory::Settings),
                10=>Some(Inventory::ChooseSkill),
                12=>Some(Inventory::ManagedPolicy),
                _=>None,
            } {
                self.update(|state| {
                    state.waiting=state.request(Action::InspectInventory {workspace:state.projects.current().to_owned(),kind},"Loading project details…");
                });
                return;
            }
            if action==4 {
                let folder={let ivars=self.ivars().0.borrow();ivars.as_ref().map(|state|state.projects.current().to_owned())};
                let Some(folder)=folder else{return};
                let panel=NSOpenPanel::openPanel(self.mtm());
                panel.setCanChooseFiles(true);
                panel.setCanChooseDirectories(false);
                let directory=NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&folder.to_string_lossy()),true);
                panel.setDirectoryURL(Some(&directory));
                if panel.runModal()!=NSModalResponseOK{return;}
                let Some(file)=panel.URL().and_then(|url|url.path()).map(|path|PathBuf::from(path.to_string())) else{return};
                self.update(|state| {
                    if !state.waiting && state.projects.current()==folder {
                        state.open_file_reference(FileReference {path: file, line: None});
                    }
                });
                return;
            }
            let new_name = if action == 1 { prompt(self.mtm(), "Rename Project", &current) } else { None };
            self.update(|state| {
                let result = match (action, new_name) {
                    (1, Some(name)) => state.projects.rename(&name),
                    (2, _) => state.projects.reorder(-1),
                    (3, _) => state.projects.reorder(1),
                    _ => return,
                };
                match result {
                    Ok(()) => state.show_workspace(),
                    Err(error) => state.status(&error.to_string()),
                }
            });
        }

        #[unsafe(method(reloadSkills:))]
        fn reload_skills(&self, _sender: Option<&AnyObject>) {
            self.update(State::reload_skills);
        }

        #[unsafe(method(openSkillLibrary:))]
        fn open_skill_library(&self, _sender: Option<&AnyObject>) {
            window_skill_library::open(self);
        }

        #[unsafe(method(checkSkillConnections:))]
        fn check_skill_connections(&self, _sender: Option<&AnyObject>) {
            self.update(State::check_skill_connections);
        }

        #[unsafe(method(toggleInstalledSkill:))]
        fn toggle_installed_skill(&self, sender: &NSButton) {
            self.update(|state| state.toggle_installed_skill(sender));
        }

        #[unsafe(method(backToParentChat:))]
        fn back_to_parent_chat(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                if !state.waiting
                    && let (Some(parent), Some(child)) = (state.chat.parent.clone(), state.active_thread.clone())
                {
                    state.lookup_subagent(parent, child, true);
                }
            });
        }

        #[unsafe(method(showChatActions:))]
        fn show_chat_actions(&self, sender: &NSButton) {
            if let Some(menu) = self.header_chat_menu() {
                menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0., 0.), Some(sender));
            }
        }

        #[unsafe(method(showRowChatActions:))]
        fn show_row_chat_actions(&self, sender: &NSButton) {
            let row = self.ivars().0.try_borrow().ok().and_then(|ivars| {
                ivars.as_ref()?.views.threads.row_title(usize::try_from(sender.tag()).ok()?)
            });
            if let Some(menu) = row.as_ref().and_then(|row| self.row_chat_menu(row)) {
                menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0., 0.), Some(sender));
            }
        }

        #[unsafe(method(showSavedMessageEdits:))]
        fn show_saved_message_edits(&self, sender: &NSButton) {
            if let Some(menu) = self.saved_message_menu() {
                menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0., 0.), Some(sender));
            }
        }

        #[unsafe(method(editSavedMessage:))]
        fn edit_saved_message(&self, sender: &NSMenuItem) {
            if let Some(turn) = sender.representedObject().and_then(|object| object.downcast::<NSString>().ok()) {
                self.update(|state| state.edit_saved_message(&turn.to_string()));
            }
        }

        #[unsafe(method(runChatAction:))]
        fn run_chat_action(&self, sender: &NSMenuItem) {
            self.perform_chat_action(sender);
        }

        #[unsafe(method(acceptSuggestedTitle:))]
        fn accept_suggested_title(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                let tab = &state.chat;
                if state.waiting || state.archived || tab.thread != state.active_thread {
                    return;
                }
                let (Some(thread), Some(suggestion)) = (tab.thread.clone(), tab.title_suggestion.clone()) else { return; };
                if state.request(Action::AcceptTitle { thread, suggestion }, "Saving the chat title…") {
                    state.chat.title_suggestion = None;
                }
            });
        }

        #[unsafe(method(dismissSuggestedTitle:))]
        fn dismiss_suggested_title(&self, _sender: Option<&AnyObject>) {
            self.update(|state| {
                let tab = &mut state.chat;
                if tab.thread == state.active_thread {
                    tab.title_suggestion = None;
                }
            });
        }

        #[unsafe(method(openFolder:))]
        fn open_folder(&self, _sender: Option<&AnyObject>) {
            if !self.ivars().0.borrow().as_ref().is_some_and(|state| state.views.browse.isEnabled()) {
                return;
            }
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setCanChooseDirectories(true);
            panel.setCanChooseFiles(false);
            panel.setCanCreateDirectories(true);
            if panel.runModal() != NSModalResponseOK { return; }
            if let Some(path) = panel.URL().and_then(|url| url.path()) {
                window_installations::dismiss_embedded_chat(self);
                self.update(|state| state.switch_project(Path::new(&path.to_string())));
            }
        }
    }
);

impl Controller {
    fn scroll_transcript(&self, up: bool) {
        if let Ok(mut ivars) = self.ivars().0.try_borrow_mut()
            && let Some(state) = ivars.as_mut()
            && state.scroll_history(up)
        {
            state.controls();
        }
    }

    fn shutdown(&self) {
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(self) };
        if let Some(mut state) = self.ivars().0.borrow_mut().take() {
            state.persist_chats();
            if let Some(timer) = state.schedules.timer.take() {
                timer.invalidate();
            }
            if let Some(timer) = state.schedules.hosted.timer.take() {
                timer.invalidate();
            }
            if let Some(engine) = state.engine.take() { engine.stop(); }
        }
    }

    fn open_remote_projects(&self) {
        self.choose_remote_project(false, window_installations::open);
    }

    /// Picks a saved Remote workspace or saves a new one in this window's project list.
    fn choose_remote_project(&self, new_link: bool, complete: impl FnOnce(&Controller, crate::projects::RemoteProject) + Send + 'static) {
        let Some(entries) = self.ivars().0.borrow().as_ref().map(|state| {
            if new_link { Ok(Vec::new()) } else { state.projects.remote_projects() }
        }) else { return };
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => {
                self.update(|state| state.status(&error.to_string()));
                return;
            }
        };
        window_remote_projects::choose(self, &entries, false, move |controller, project, save| {
            if save {
                let result = controller.ivars().0.borrow_mut().as_mut()
                    .map(|state| state.projects.save_remote_project(project.clone()));
                if !matches!(result, Some(Ok(()))) {
                    if let Some(Err(error)) = result {
                        controller.update(|state| state.status(&error.to_string()));
                    }
                    return;
                }
                window_installations::refresh_locations();
            }
            complete(controller, project);
        });
    }

    fn open_workspace_image(&self, path: &str, chat: u64) {
        let target = Arc::new(MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm()));
        let completion = block2::RcBlock::new(move |_: *mut NSRunningApplication, error: *mut objc2_foundation::NSError| {
            let success = error.is_null();
            let target = Arc::clone(&target);
            DispatchQueue::main().exec_async(move || {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                if let Some(controller) = target.get(mtm).load() {
                    controller.update(|state| {
                        if state.chat.id == chat {
                            state.status(if success {
                                "Workspace image opened"
                            } else {
                                "The workspace image could not be opened."
                            });
                        }
                    });
                }
            });
        });
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        NSWorkspace::sharedWorkspace().openURL_configuration_completionHandler(
            &url,
            &NSWorkspaceOpenConfiguration::configuration(),
            Some(&completion),
        );
    }

    fn open_transcript_image(&self, view: &NSTextView, index: usize) -> bool {
        let mut ivars = self.ivars().0.borrow_mut();
        let Some((state, source)) = ivars.as_mut().and_then(|state| {
            if !std::ptr::eq(view, &**state.views.transcript) {
                return None;
            }
            let source = state.views.transcript.image_source(index)?;
            Some((state, source))
        }) else {
            return false;
        };
        if state.image_preview_loading || state.presentation_window().attachedSheet().is_some() {
            return true;
        }
        state.image_preview_loading = true;
        let workspace = state.projects.current().to_owned();
        let socket = state.owner_link.as_ref().map(|link| link.socket().to_owned());
        let thread = state.active_thread.clone();
        let generation = state.views.transcript.image_generation();
        let target = MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm());
        window_transcript::image_worker().exec_async(move || {
            let image = window_inline_images::read_source(&workspace, socket.as_deref(), &source);
            DispatchQueue::main().exec_async(move || {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                let Some(controller) = target.get(mtm).load() else { return };
                let (parent, fixture) = {
                    let mut ivars = controller.ivars().0.borrow_mut();
                    let Some(state) = ivars.as_mut() else { return };
                    state.image_preview_loading = false;
                    if state.projects.current() != workspace
                        || state.active_thread != thread
                        || state.views.transcript.image_generation() != generation
                        || state.views.transcript.image_source(index).as_ref() != Some(&source)
                        || state.presentation_window().attachedSheet().is_some()
                    {
                        return;
                    }
                    (state.presentation_window(), state.snapshot_image_preview.is_some())
                };
                controller.show_transcript_image(&parent, image);
                if fixture {
                    controller.tick();
                }
            });
        });
        true
    }

    fn save_chat_attachment(&self, view: &NSTextView, path: &Path) -> bool {
        let Some((workspace, socket)) = self.ivars().0.borrow().as_ref().and_then(|state| {
            let workspace = state.projects.current();
            (std::ptr::eq(view, &**state.views.transcript)
                && kraken::desktop_bridge::attachment::is_stored(workspace, path))
                .then(|| (workspace.to_owned(), state.owner_link.as_ref().map(|link| link.socket().to_owned())))
        }) else { return false };
        let panel = NSSavePanel::savePanel(self.mtm());
        panel.setNameFieldStringValue(&NSString::from_str(&path.file_name().unwrap_or_default().to_string_lossy()));
        if panel.runModal() != NSModalResponseOK { return true; }
        let Some(destination) = panel.URL().and_then(|url| url.path()).map(|path| PathBuf::from(path.to_string())) else { return true };
        let path = path.to_owned();
        let target = MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm());
        self.update(|state| state.status("Saving attachment…"));
        std::thread::spawn(move || {
            use kraken::desktop_bridge::attachment;
            let result = match socket {
                Some(socket) => attachment::download(&socket, &workspace, &path),
                None => attachment::read_local(&workspace, &path),
            }.and_then(|bytes| std::fs::write(destination, bytes));
            DispatchQueue::main().exec_async(move || {
                let mtm = MainThreadMarker::new().expect("main thread");
                if let Some(controller) = target.get(mtm).load() {
                    controller.update(|state| match result {
                        Ok(()) => state.status("Attachment saved"),
                        Err(error) => state.notice(&format!("Could not save the attachment. {error}")),
                    });
                }
            });
        });
        true
    }

    fn show_transcript_image(&self, parent: &NSWindow, image: Option<(String, Vec<u8>)>) {
        if let Some(preview) = image.and_then(|(name, bytes)| ImagePreview::new(self, parent, name, bytes)) {
            let sheet = preview.window.clone();
            if let Some(state) = self.ivars().0.borrow_mut().as_mut() {
                state.image_preview = Some(preview);
            }
            parent.beginSheet_completionHandler(&sheet, None);
        } else {
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(&NSString::from_str("Image unavailable"));
            alert.setInformativeText(&NSString::from_str("Kraken couldn’t read the original image."));
            alert.beginSheetModalForWindow_completionHandler(parent, None);
        }
    }

    fn show_command_menu(&self) {
        let app = NSApplication::sharedApplication(self.mtm());
        if app.modalWindow().is_some() {
            return;
        }
        let commands = {
            let state = self.ivars().0.borrow();
            let Some(state) = state.as_ref() else { return };
            [
                ("New Chat", sel!(newThread:), state.views.new.isEnabled()),
                (
                    "Open Project Folder",
                    sel!(openFolder:),
                    state.views.browse.isEnabled(),
                ),
                ("Scheduled", sel!(showScheduled:), true),
                ("Git Changes", sel!(openGitChanges:), state.connected),
                (
                    "Find in Transcript",
                    sel!(findInTranscript:),
                    !state.views.chat_surface.isHidden(),
                ),
                ("Dictate Message", sel!(dictateMessage:), state.can_dictate()),
                (
                    "New Terminal",
                    sel!(openProjectTerminal:),
                    state.views.terminal_button.isEnabled(),
                ),
                ("Start Goal", sel!(startGoal:), state.views.goal.isEnabled()),
                (
                    "Continue with Another Provider…",
                    sel!(continueWithProvider:),
                    state.can_review_handoff() && state.handoff_model().is_some(),
                ),
            ]
        };
        let mtm = self.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("Go to Command"));
        let picker = NSComboBox::initWithFrame(NSComboBox::alloc(mtm), rect(0., 0., 380., 29.));
        picker.setCompletes(true);
        picker.setAccessibilityLabel(Some(&NSString::from_str("Search commands")));
        picker.setPlaceholderString(Some(&NSString::from_str("Type or choose a command")));
        for (name, _, enabled) in commands {
            if enabled {
                // The combo box uses its internal item list.
                unsafe { picker.addItemWithObjectValue(&NSString::from_str(name)) };
            }
        }
        alert.setAccessoryView(Some(&picker));
        alert.addButtonWithTitle(&NSString::from_str("Run Command"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.window().setInitialFirstResponder(Some(&picker));
        if alert.runModal() != NSAlertFirstButtonReturn {
            return;
        }
        let search = picker.stringValue().to_string().trim().to_lowercase();
        if search.is_empty() {
            return;
        }
        let mut matches = commands
            .into_iter()
            .filter(|(name, _, enabled)| *enabled && name.to_lowercase().contains(&search));
        if let Some((_, action, _)) = matches.next().filter(|_| matches.next().is_none()) {
            unsafe { app.sendAction_to_from(action, Some(self), None) };
        } else {
            read_dialog(
                mtm,
                "Choose a command",
                "Enter enough of the command name to select one result.",
                false,
            );
        }
    }

    fn apply_safety(&self, auto_approve: bool, guard: bool) {
        self.update(|state| {
            let action = if state.engine.as_ref().is_some_and(|engine| engine.owner_workspace().is_some()) {
                let target = state.owner_turn_target.clone().filter(|target| {
                    state.active_thread.as_deref() == Some(target.thread.as_str())
                });
                Action::OwnerSafety { safety: crate::engine::ChatSafety { auto_approve, guard }, target }
            } else {
                Action::Safety { auto_approve, guard }
            };
            if !state.request(
                action,
                match (auto_approve, guard) {
                    (true, true) => "YOLO on · tool output is screened for prompt injection",
                    (true, false) => "YOLO on · injection guard off",
                    (false, true) => "Tool requests ask first · injection guard on",
                    (false, false) => "Tool requests ask first · injection guard off",
                },
            ) {
                return;
            }
            save_safety_settings(auto_approve, guard);
            if let Some(menu) = agent_menu(self.mtm()) {
                show_safety(&menu, auto_approve, guard);
            }
            show_yolo(&state.views, auto_approve, guard);
        });
    }

    /// True when a plain Return in the message composer should send instead of inserting a newline.
    fn composer_return_sends(&self, view: &NSTextView, command: Sel) -> bool {
        if command != sel!(insertNewline:) || NSTextInputClient::hasMarkedText(view) {
            return false;
        }
        let is_composer = self
            .ivars()
            .0
            .try_borrow()
            .ok()
            .and_then(|state| state.as_ref().map(|state| {
                state.can_send() && std::ptr::eq(view, &*state.views.input)
            }))
            .unwrap_or(false);
        is_composer
            && view.downcast_ref::<window_composer::ComposerTextView>()
                .is_some_and(window_composer::ComposerTextView::is_sending_return)
    }

    fn open_hosted_task(&self) {
        let (alert, field) = cloud_open_task_alert(self.mtm());
        if alert.runModal() != NSAlertSecondButtonReturn {
            return;
        }
        let url = match crate::cloud::task_url(&field.stringValue().to_string()) {
            Ok(url) => url,
            Err(error) => {
                self.update(|state| state.notice(&error.to_string()));
                return;
            }
        };
        if !self.ivars().0.borrow().as_ref().is_some_and(|state| state.connected && state.account == "ChatGPT") {
            return;
        }
        if !NSURL::URLWithString(&NSString::from_str(&url))
            .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
        {
            self.update(|state| state.notice("Could not open Codex Cloud in the browser."));
        }
    }

    fn submit_goal_command(&self) -> bool {
        let (text, has_attachments) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars.as_ref().filter(|state| state.can_send()) else {
                return false;
            };
            let draft = state.editor_prompt();
            (draft.text, !draft.attachments.is_empty())
        };
        let Some(objective) = text
            .trim()
            .strip_prefix("/goal")
            .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
            .map(str::trim)
        else {
            return false;
        };
        if has_attachments {
            self.update(|state| state.notice("Remove attachments before sending a goal command."));
            return true;
        }
        if objective.is_empty() {
            if let Some((objective, budget)) = goal_fields(self.mtm(), "", None, true) {
                self.launch_goal(objective, budget, Some(text));
            }
        } else {
            self.launch_goal(objective.to_owned(), None, Some(text));
        }
        true
    }

    fn launch_goal(&self, objective: String, budget: Option<i64>, draft: Option<String>) {
        self.update(|state| {
            if state.waiting || !state.connected || state.archived {
                state.notice("Open an available chat to start a goal.");
                return;
            }
            let launch = GoalLaunch {
                thread: state.active_thread.clone(),
                workspace: state.projects.current().to_owned(),
                objective,
                budget,
                options: state.turn_options(),
            };
            if state.request(Action::LaunchGoal(launch), "Starting goal…") {
                state.waiting = true;
                state.goal_launching = true;
                state.pending_goal_draft = draft;
            }
        });
    }

    fn tick(&self) {
        #[cfg(debug_assertions)]
        let attachment_fixture_waiting = self.advance_attachment_fixture();
        #[cfg(not(debug_assertions))]
        let attachment_fixture_waiting = false;
        let approval = {
            let mut ivars = self.ivars().0.borrow_mut();
            let Some(state) = ivars.as_mut() else { return };
            state.poll(self)
        };
        self.advance_sidebar_chat();
        #[cfg(debug_assertions)]
        let fixture_waiting = attachment_fixture_waiting || self.advance_automatic_handoff_fixture();
        #[cfg(not(debug_assertions))]
        let fixture_waiting = attachment_fixture_waiting;
        let (approval, dismiss, snapshot, demo_link, demo_image, handoff_snapshot, title_action) = {
            let mut ivars = self.ivars().0.borrow_mut();
            let Some(state) = ivars.as_mut() else {
                return;
            };
            state.poll_mcp_login();
            state.arm_mcp_login_timer(self);
            if approval.is_none() {
                state.load_more_chats();
            }
            state.dispatch_due_schedules();
            state.arm_schedule_timer(self);
            if state.snapshot_title.is_some()
                && !state.snapshot_title_started
                && !state.waiting
                && let Some(thread) = state.active_thread.clone()
            {
                state.snapshot_title_started = state.request(
                    Action::CompactChat {
                        thread,
                        workspace: state.projects.current().to_owned(),
                    },
                    "Compacting chat context…",
                );
                state.waiting = state.snapshot_title_started;
            }
            if state.snapshot_git_review
                && state.connected
                && !state.waiting
                && state.git_review.is_none()
            {
                let scope = if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
                    .is_ok_and(|value| value == "git-staged")
                {
                    ReviewScope::Staged
                } else {
                    ReviewScope::Unstaged
                };
                state.open_git_review(self, scope);
            }
            if state.snapshot_git_commit && state.git_review.is_some() && !state.git_review_pending
            {
                state.snapshot_git_commit = false;
                state.prepare_git_commit();
            }
            if state.snapshot_git_pull_request
                && state.git_review.is_some()
                && !state.git_review_pending
            {
                state.snapshot_git_pull_request = false;
                state.open_git_pull_request();
            }
            if state.git_review.is_some() && !state.git_review_pending {
                if let Some(draft) = state.snapshot_git_feedback.take() {
                    state.preview_git_feedback(draft);
                    state.controls();
                    if draft {
                        state.snapshot_git_review = false;
                    }
                }
            }
            let demo_link = if state.snapshot_file_preview
                && state.file_preview.is_none()
                && state.file_preview_target.is_none()
            {
                let view = &state.views.transcript;
                let range = view
                    .string()
                    .rangeOfString(&NSString::from_str("Review notes"));
                if range.length > 0 {
                    unsafe { view.textStorage() }
                        .and_then(|storage| unsafe {
                            storage.attribute_atIndex_effectiveRange(
                                NSLinkAttributeName,
                                range.location,
                                std::ptr::null_mut(),
                            )
                        })
                        .map(|link| (view.clone(), link, range.location))
                } else {
                    None
                }
            } else {
                None
            };
            let demo_image = if !state.waiting
                && let Some(image) = state.snapshot_image_preview
                && let Some(offset) = state.views.transcript.image_offset(image)
            {
                if state.image_preview.is_some() {
                    state.snapshot.take()
                        .map(|path| (state.views.transcript.clone(), offset, Some(path)))
                } else if !state.image_preview_loading && state.snapshot.is_some() {
                    Some((state.views.transcript.clone(), offset, None))
                } else {
                    None
                }
            } else {
                None
            };
            let handoff_snapshot = (state.snapshot_handoff
                && state.can_review_handoff()
                && state.handoff_model().is_some()
                && state.transcript.entries().any(|entry| entry.role == TranscriptRole::User))
                .then(|| state.snapshot.take())
                .flatten();
            let mut provider_switch_waiting = false;
            let local_ollama_waiting = local_ollama_snapshot_waiting(state)
                || provider_handoff_snapshot_waiting(state);
            if state.demo && state.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("provider-switch")
            {
                let switched = state.active_thread.as_deref().is_some_and(claude_store::is_thread)
                    && state.chat.handoff.is_none();
                let owner = state.engine.as_ref().and_then(Engine::owner_workspace).is_some();
                let text = state.transcript.plain_text();
                let has_reply = text.contains("Report the model") && text.contains("Model haiku.");
                provider_switch_waiting = !switched || state.streaming() || (owner && !has_reply);
                if !switched && !state.waiting
                    && state.can_review_handoff()
                    && let Some(context) = state.continuation_context()
                    && state.models.iter().any(|model| model.id == "claude/haiku")
                {
                    state.views.input.setString(&NSString::from_str("Report the model"));
                    let source_options = state.chat.options.clone();
                    if let Some(other) = state.models.iter().position(|model| model.id == "claude/opus") {
                        state.prepare_provider_switch("claude/haiku".into(), context.clone());
                        state.views.models.selectItemAtIndex(other as isize + 1);
                        state.submit(Submit::Send);
                        assert!(state.chat.handoff.is_none() && state.switching_provider.is_none());
                        assert!(state.pending_prompt.is_none());
                        assert_eq!(state.views.input.string().to_string(), "Report the model");
                        assert!(state.chat.options == source_options);
                    }
                    state.prepare_provider_switch("claude/haiku".into(), context);
                    state.submit(Submit::Send);
                }
                if !provider_switch_waiting {
                    assert!(has_reply);
                    if owner && state.showing_live_history() {
                        if !state.waiting {
                            let latest = state.snapshot.as_ref().unwrap().with_extension("latest.png");
                            assert!(capture(&state.views.window, &latest));
                            let (_, action) = state.earlier_history_request(0).expect("source chat history");
                            state.waiting = state.request(action, "Loading earlier messages…");
                        }
                        provider_switch_waiting = true;
                    } else {
                        assert!(state.history_transcript().plain_text().contains("Verify the local App Server connection."));
                    }
                    assert_eq!(state.threads.iter().filter(|row| row.id == "fixture-thread"
                        || Some(row.id.as_str()) == state.active_thread.as_deref()).count(), 1);
                }
            }
            let tab = &state.chat;
            let title_action = if !state.waiting
                && let Some(suggestion) = &tab.title_suggestion
            {
                match &state.snapshot_title {
                    Some(TitleSnapshot::Accept) => {
                        state.snapshot_title = Some(TitleSnapshot::Renamed(suggestion.title.clone()));
                        Some(TitleSnapshot::Accept)
                    }
                    Some(TitleSnapshot::Dismiss) => {
                        state.snapshot_title = None;
                        Some(TitleSnapshot::Dismiss)
                    }
                    _ => None,
                }
            } else {
                None
            };
            let title_waiting = match &state.snapshot_title {
                Some(TitleSnapshot::Prompt) => state.views.title_suggestion.view.isHidden(),
                Some(TitleSnapshot::Accept | TitleSnapshot::Dismiss) => true,
                Some(TitleSnapshot::Renamed(title)) => tab.title != *title,
                None => false,
            };
            let hosted_pause_waiting = state.demo && state.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("hosted-scheduled-pause")
                && !state.schedules.hosted.snapshot_paused();
            let hosted_wakeup_waiting = cfg!(debug_assertions) && state.demo && state.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("hosted-scheduled-cancel-wakeup")
                && !state.schedules.hosted.snapshot_wakeup_cancelled();
            let hosted_details_waiting =
                state.demo && state.snapshot.is_some() && hosted_wakeup_details_fixture();
            let owner_compact_waiting = state.demo && state.snapshot.is_some()
                && matches!(std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref(),
                    Ok("owner-compact" | "owner-compact-error"))
                && (!state.can_send() || state.active_thread.is_none() || state.views.chat_surface.isHidden());
            let owner_auto_compact_waiting = state.demo && state.snapshot.is_some()
                && matches!(std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref(),
                    Ok("owner-auto-compaction" | "owner-auto-compaction-reopen"))
                && state.owner_auto_compaction_percent.is_none();
            let owner_threshold_waiting = state.demo && state.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").is_ok_and(|mode| mode.starts_with("owner-codex-threshold-"))
                && (!state.connected || state.owner_auto_compaction_percent.is_none());
            let owner_quota_waiting = cfg!(debug_assertions) && state.demo && state.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("owner-quota")
                && (!state.connected || state.owner_quota.is_none());
            let owner_accounts_waiting = cfg!(debug_assertions) && state.demo && state.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("owner-accounts")
                && !state.owner_accounts.is_some_and(|status| status.claude == ProviderAccount::SignedOut
                    && status.codex == ProviderAccount::SignedOut);
            let snapshot = if fixture_waiting || state.snapshot_image_preview.is_some()
                || owner_reconnect_fixture(state)
                || offline_composer_fixture(state)
                || paired_terminal_fixture(state)
                || state.snapshot_handoff
                || hosted_pause_waiting
                || hosted_wakeup_waiting
                || hosted_details_waiting
                || owner_compact_waiting
                || owner_auto_compact_waiting
                || owner_threshold_waiting
                || owner_quota_waiting
                || owner_accounts_waiting
                || provider_switch_waiting
                || local_ollama_waiting
                || (state.demo && !state.views.transcript.images_settled())
                || state.waiting
                || state.quota_loading
                || state.loading_models.is_some()
                || (state.snapshot_git_review && state.git_review_pending)
                || (state.snapshot_file_preview && state.file_preview.is_none())
                || title_waiting
                || title_action.is_some()
            {
                None
            } else {
                state.snapshot.take().map(|path| {
                    let window = state
                        .git_review
                        .as_ref()
                        .filter(|_| state.snapshot_git_review)
                        .map_or_else(
                            || state.views.window.clone(),
                            |review| review.window.clone(),
                        );
                    let window = state
                        .file_preview
                        .as_ref()
                        .filter(|_| state.snapshot_file_preview)
                        .map_or(window, |preview| preview.window.clone());
                    (window, path, state.snapshot_maximized)
                })
            };
            let dismiss = state.interaction_to_dismiss.take();
            (approval, dismiss, snapshot, demo_link, demo_image, handoff_snapshot, title_action)
        };
        if let Some(sheet) = dismiss {
            if let Some(parent) = sheet.sheetParent() {
                parent.endSheet_returnCode(&sheet, NSModalResponseAbort);
            }
            self.schedule_interaction_tick();
        }
        if let Some((view, index, path)) = demo_image {
            let Some(path) = path else {
                view.click_character_for_snapshot(index);
                return;
            };
            let (sheet, workspace, source) = {
                let ivars = self.ivars().0.borrow();
                let state = ivars.as_ref().expect("Kraken state");
                let preview = state.image_preview.as_ref().expect("click opened the image preview");
                assert_eq!(state.views.window.attachedSheet().as_deref(), Some(&*preview.window));
                let source = view.image_source(index).expect("image source");
                let workspace = state.projects.current().to_owned();
                preview.verify_snapshot(&workspace, &source);
                (preview.window.clone(), workspace, source)
            };
            assert!(capture(&sheet, &path));
            if std::env::var_os("KRAKEN_IMAGE_SAVE_FIXTURE").is_some() {
                window_image_preview::verify_save_panel_for_snapshot(&sheet, &workspace, &source);
            }
            self.close_transcript_image(sel!(closeTranscriptImage:), None);
            assert!(view.window().expect("transcript window").attachedSheet().is_none());
            NSApplication::sharedApplication(self.mtm()).terminate(None);
            return;
        }
        if let Some(path) = handoff_snapshot {
            self.review_handoff(None, Some(&path));
            NSApplication::sharedApplication(self.mtm()).terminate(None);
            return;
        }
        match title_action {
            Some(TitleSnapshot::Accept) => self.accept_suggested_title(sel!(acceptSuggestedTitle:), None),
            Some(TitleSnapshot::Dismiss) => {
                self.dismiss_suggested_title(sel!(dismissSuggestedTitle:), None);
                // Dismissing is local, so no backend event will trigger the capture.
                self.tick();
                return;
            }
            _ => {}
        }
        if let Some((view, link, index)) = demo_link {
            unsafe { view.clickedOnLink_atIndex(&link, index) };
        }
        if let Some((window, path, maximized)) = snapshot {
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("composer-dictation") {
                window_dictation::verify(self, &window, &path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("paired-transfer") {
                window_workspace_transfer::verify(self, &path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("paired-chat-takeover")
                && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
            {
                window_chat_takeover::verify(self, path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("managed-job") {
                window_managed_jobs::verify(self, &path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("managed-file-edit") {
                window_managed_file_edits::verify(self, &path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("paired-git-review") {
                self.update(|state| state.verify_paired_git_snapshot(&path));
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("run-location")
                && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
            {
                window_installations::verify(self, &path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("execution-move-window")
                && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
            {
                window_installations::verify_execution_move(self, &path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("pairing-code")
                && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
            {
                window_remote_projects::capture_pairing_alert(self, &path);
                return;
            }
            #[cfg(debug_assertions)]
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("paired-picker")
                && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
            {
                window_remote_projects::verify_picker(self, &path);
                return;
            }
            if let Ok(fixture) = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW") {
                if self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo) {
                    match fixture.as_str() {
                        "composer-cue-restored" => self.verify_composer_draft_cue(&window, &path),
                        "follow-up-draft" => self.verify_follow_up_composer(),
                        "owner-working-row" => self.verify_owner_working_row(&path),
                        "model-label-claude" => self.verify_model_label("claude/default"),
                        "model-label-codex" => self.verify_model_label("fixture-long-codex"),
                        "model-label-ollama" => self.verify_model_label("ollama/qwen2.5-coder:32b-instruct"),
                        _ => {}
                    }
                }
                if fixture == "settings"
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.show_settings(sel!(showSettings:), None);
                    let settings = self.ivars().0.borrow().as_ref().and_then(|state| {
                        state.settings.as_ref().map(|settings| settings.window.clone())
                    }).expect("settings window");
                    assert!(capture(&settings, &path));
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                if fixture == "terminal" {
                    let workspace = self.ivars().0.borrow().as_ref().filter(|state| state.demo)
                        .map(|state| state.projects.current().to_owned());
                    if let Some(workspace) = workspace {
                        let mut terminal = ShellPanel::new(self.mtm(), self, "snapshot".into(), &workspace, None, 0);
                        terminal.append(b"\x1b[32mharbor\x1b[0m % git status --short\r\n M release.md\r\n\x1b[32mharbor\x1b[0m % ");
                        terminal.window.makeKeyAndOrderFront(None);
                        assert!(window_copy_fixture::capture_popup_fixture(&terminal.window, &path));
                        NSApplication::sharedApplication(self.mtm()).terminate(None);
                        return;
                    }
                }
                if fixture == "sidebar-scope-all" {
                    let scope = self.ivars().0.borrow().as_ref().filter(|state| state.demo)
                        .map(|state| state.views.chat_scope.clone());
                    if let Some(scope) = scope {
                        scope.selectItemAtIndex(1);
                        self.select_chat_scope(sel!(selectChatScope:), &scope);
                        assert_eq!(scope.titleOfSelectedItem().unwrap().to_string(), "All Projects");
                    }
                }
                if fixture == "chat"
                    && std::env::var("CODEX_CLIENT_SNAPSHOT_SIZE").as_deref() == Ok("minimum")
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    let check = |wrapped| {
                        let ivars = self.ivars().0.borrow();
                        let views = &ivars.as_ref().unwrap().views;
                        let context = views.chat_context.frame();
                        let approval = views.yolo.frame();
                        if wrapped {
                            assert!(context.origin.y > approval.max().y);
                        } else {
                            assert!(context.max().x < approval.origin.x);
                        }
                        assert!(views.send.frame().max().x <= views.chat_surface.bounds().max().x);
                    };
                    check(true);
                    let minimum = window.frame();
                    let mut standard = minimum;
                    standard.size.width = 1060.;
                    window.setFrame_display(standard, false);
                    check(false);
                    window.setFrame_display(minimum, false);
                    check(true);
                }
                #[cfg(debug_assertions)]
                if fixture == "chat-accessibility"
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    window_open_chats::verify_accessible_chat_menu(self, &window, &path);
                }
                #[cfg(debug_assertions)]
                if fixture == "owner-accounts"
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.capture_owner_accounts(&window, &path);
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                #[cfg(debug_assertions)]
                if fixture == "owner-quota"
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.capture_owner_quota(&path);
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                if let Some(expected) = fixture.strip_prefix("owner-codex-threshold-")
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.capture_owner_codex_threshold(&path, expected);
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                if matches!(fixture.as_str(), "owner-auto-compaction" | "owner-auto-compaction-reopen")
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.capture_owner_auto_compaction(&path, fixture.ends_with("-reopen"));
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                if fixture == "memory-benchmark"
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.measure_memory_fixture(&window, &path);
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                #[cfg(debug_assertions)]
                if fixture == "composer-followups"
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.verify_composer_followups(&window, &path);
                    NSApplication::sharedApplication(self.mtm()).terminate(None);
                    return;
                }
                if fixture == "history-pages" {
                    self.verify_history_snapshot();
                } else if cfg!(debug_assertions) && fixture == "history-scroll" {
                    #[cfg(debug_assertions)]
                    self.verify_history_scroll_snapshot(&window, &path);
                } else if matches!(fixture.as_str(), "history-find" | "history-find-error")
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.verify_history_find_snapshot(fixture.ends_with("-error"));
                } else if matches!(fixture.as_str(), "owner-compact" | "owner-compact-error")
                    && self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                {
                    self.verify_owner_compaction_snapshot(&window, &path, fixture.ends_with("-error"));
                } else if fixture == "owner-artifact"
                    && let Some(preview) = self.ivars().0.borrow().as_ref().filter(|state| state.demo)
                        .and_then(|state| state.file_preview.as_ref())
                {
                    preview.verify_owner_snapshot(&path.with_extension("copy.md"));
                } else if self.ivars().0.borrow().as_ref().is_some_and(|state| state.demo)
                    && fixture.starts_with("tool-output-")
                {
                    self.verify_output_snapshot(fixture.contains("-expanded-"));
                }
            }
            let captured = if maximized {
                capture_maximized(&window, &path)
            } else {
                capture(&window, &path)
            };
            if !captured {
                eprintln!("Unable to capture Kraken's own window");
            }
            NSApplication::sharedApplication(self.mtm()).terminate(None);
            return;
        }
        if let Some(dialog) = approval {
            self.present_dialog(dialog);
        }
        #[cfg(debug_assertions)]
        {
            self.capture_owner_reconnect_fixture();
            self.capture_offline_composer_fixture();
            self.capture_paired_terminal_fixture();
        }
    }

    #[cfg(debug_assertions)]
    fn advance_attachment_fixture(&self) -> bool {
        let (step, input) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars.as_ref().filter(|state| state.demo && state.snapshot.is_some()
                && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("remote-attachments")) else { return false };
            if state.attachment_fixture_step >= 3 { return false; }
            if !state.can_send() || state.streaming() { return true; }
            let replies = state.transcript.entries().filter(|entry| entry.role == TranscriptRole::Assistant).count();
            if replies < usize::from(state.attachment_fixture_step) { return true; }
            (state.attachment_fixture_step, state.views.input.clone())
        };
        if step == 2 {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().unwrap();
            if !state.views.transcript.images_settled() { return true; }
            assert!(state.views.transcript.image_offset(0).is_some());
            assert!(state.views.transcript.image_offset(1).is_some());
            assert!(state.transcript.entries().filter(|entry| entry.role == TranscriptRole::Assistant)
                .all(|entry| entry.text.contains("GPU")));
            println!("REMOTE ATTACHMENTS PASS: two native pasteboard inputs in chat {}.", state.active_thread.as_deref().unwrap());
            drop(ivars);
            self.update(|state| state.attachment_fixture_step = 3);
            return false;
        }
        let board = NSPasteboard::pasteboardWithUniqueName();
        let fixture = std::env::var(if step == 0 { "KRAKEN_DROP_FIXTURE" } else { "KRAKEN_PASTE_FIXTURE" }).unwrap();
        if step == 0 {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&fixture));
            assert!(board.setString_forType(&url.absoluteString().unwrap(), unsafe { NSPasteboardTypeFileURL }));
        } else {
            let bytes = std::fs::read(fixture).unwrap();
            assert!(board.setData_forType(Some(&NSData::with_bytes(&bytes)), &NSString::from_str("public.png")));
        }
        let composer = input.downcast_ref::<window_composer::ComposerTextView>().expect("native composer");
        assert!(composer.attach(&board, step == 0));
        let prefix = if step == 0 { "Drop check." } else { "Paste check." };
        input.setString(&NSString::from_str(&format!("{prefix} Inspect the attached image directly. What is printed beside the white connector, and how many pin positions do you see? Answer in one sentence.")));
        self.update(|state| {
            assert_eq!(state.attachments.len(), 1);
            state.attachment_fixture_step += 1;
            state.submit(Submit::Send);
        });
        true
    }

    #[cfg(debug_assertions)]
    fn capture_paired_terminal_fixture(&self) {
        let (path, button, panel) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars.as_ref().filter(|state| paired_terminal_fixture(state)) else { return };
            if state.shells.is_empty() && !state.connected {
                return;
            }
            (
                state.snapshot.clone().unwrap(),
                state.views.terminal_button.clone(),
                state.shells.first().map(|shell| {
                    (shell.window.clone(), shell.input.clone(), shell.transcript.string().to_string(), shell.id.is_none())
                }),
            )
        };
        let Some((window, input, text, closed)) = panel else {
            assert_eq!(button.title().to_string(), "Terminal");
            unsafe { button.performClick(None) };
            return;
        };
        let command = path.with_extension("command");
        if !command.exists() {
            assert!(!closed, "{text}");
            if text.trim().is_empty() {
                return;
            }
            input.setStringValue(&NSString::from_str("echo $$ > native-terminal.pid; /bin/cat remote-terminal.txt"));
            std::fs::write(command, []).expect("request the fixture command once");
            self.write_shell(sel!(writeTerminalLine:), Some(&input));
            return;
        }
        let content = window.contentView().expect("terminal content");
        let chrome = unsafe { content.superview() }.unwrap_or(content);
        if !path.exists() && text.contains("REMOTE-OWNER-PTY-MARKER") {
            assert!(window.title().to_string().starts_with("Remote Terminal · fixture-owner · "));
            assert!(capture_view(&chrome, &path));
            if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("paired-terminal-quit") {
                NSApplication::sharedApplication(self.mtm()).terminate(None);
            }
        } else if path.exists() && closed {
            assert!(!input.isEnabled());
            assert!(text.contains("Remote terminal disconnected"), "{text}");
            assert!(capture_view(&chrome, &path.with_extension("disconnected.png")));
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        } else if closed {
            panic!("Remote terminal closed before displaying the owner marker: {text}");
        }
    }

    fn verify_follow_up_composer(&self) {
        self.update(|state| {
            state.transcript.clear();
            state.transcript.push(TranscriptRole::User, "Find an inexpensive SATA backplane adapter.".into());
            state.transcript.push(TranscriptRole::Assistant, "I found an ORICO adapter. Amazon’s public listing omits the delivery date.".into());
            state.active_thread = Some("fixture-follow-up".into());
            state.chat.thread = state.active_thread.clone();
            state.show_latest_history();
            let excerpt = state.transcript.follow_up_excerpt().expect("recent exchange");
            let draft = "Can you check the price and delivery date for the ORICO?";

            state.views.input.setString(&NSString::from_str("My own draft"));
            state.follow_up_request = Some((1, true, excerpt.clone()));
            state.finish_follow_up_draft(1, Ok(draft.into()));
            assert_eq!(state.views.input.string().to_string(), "My own draft");
            assert!(state.follow_up_suggestion.is_none());

            state.views.input.setString(&NSString::new());
            state.follow_up_request = Some((2, true, excerpt));
            state.finish_follow_up_draft(2, Ok(draft.into()));
            assert_eq!(state.views.input.string().length(), 0);
            state.start_follow_up_draft(false);
            assert_eq!(state.views.input.string().to_string(), draft);
            assert!(!state.streaming());
            assert!(state.pending_prompt.is_none());
            state.show_chat_header();
            state.show_text(TranscriptPosition::Follow);
        });
    }

    fn verify_owner_working_row(&self, path: &Path) {
        self.update(|state| {
            let thread = state.active_thread.clone().expect("fixture thread");
            let engine = state.engine.take();
            let draft = "Can you send the updated checklist?";
            state.transcript = Transcript::default();
            state.transcript.push(TranscriptRole::User, "Check the status.".into());
            state.views.input.setString(&NSString::from_str(draft));
            state.show_latest_history();
            state.chat_statuses.start(thread.clone());
            state.notice("Kraken couldn’t confirm whether the backend accepted the request. Check the chat before retrying.");
            state.notice("Kraken couldn’t find an active turn for this follow-up. Your draft is in the composer.");
            state.show_text(TranscriptPosition::End);
            assert!(state.views.transcript.working_spinner().is_some());
            assert!(capture_view(&state.views.transcript_scroll, &path.with_extension("before.png")));

            // A notice can render during a batch before its final owner status arrives.
            assert!(state.chat_statuses.sync_running(Vec::new(), Some(&thread)));
            state.poll(self);
            assert!(state.views.transcript.working_spinner().is_none());
            assert!(!state.views.transcript.string().to_string().contains("Working…"));
            assert_eq!(state.views.input.string().to_string(), draft);
            assert!(capture_view(&state.views.transcript_scroll, &path.with_extension("after.png")));
            state.engine = engine;
        });
    }

    fn verify_composer_draft_cue(&self, window: &NSWindow, path: &Path) {
        let (input, original) = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().expect("fixture state");
            (state.views.input.clone().downcast::<window_composer::ComposerTextView>()
                .expect("native composer"), state.chat.key())
        };
        assert!(original.1.is_some());
        assert!(input.shows_placeholder());
        assert_eq!(input.accessibilityPlaceholderValue().unwrap().to_string(), "Write a message…");
        assert!(window.makeFirstResponder(Some(&input)));
        let draft = NSString::from_str("Review the release checklist.");
        unsafe { NSTextInputClient::insertText_replacementRange(&**input, &draft, NSRange::new(0, 0)) };
        assert_eq!(input.string().to_string(), draft.to_string());
        assert!(!input.shows_placeholder());
        assert!(capture(window, &path.with_extension("typed.png")));

        self.new_thread(sel!(newThread:), None);
        assert!(input.shows_placeholder());
        assert!(input.string().length() == 0);
        assert!(capture(window, &path.with_extension("new.png")));
        self.update(|state| {
            assert!(state.open_key(original, || panic!("saved draft was not parked")));
        });
        assert_eq!(input.string().to_string(), draft.to_string());
        assert!(!input.shows_placeholder());
    }

    fn verify_model_label(&self, id: &str) {
        let (picker, index, full_title) = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().expect("fixture state");
            let index = state.models.iter().position(|model| model.id == id).expect("fixture model");
            (state.views.models.clone(), index as isize + 1, state.models[index].name.clone())
        };
        picker.selectItemAtIndex(index);
        self.select_model(sel!(selectModel:), None);
        let ivars = self.ivars().0.borrow();
        let state = ivars.as_ref().expect("fixture state");
        assert_eq!(state.turn_options().model.as_deref(), Some(id));
        assert_eq!(picker.titleOfSelectedItem().unwrap().to_string(), full_title);
        assert_eq!(picker.toolTip().unwrap().to_string(), full_title);
        assert_eq!(picker.cell().unwrap().lineBreakMode(), NSLineBreakMode::ByTruncatingTail);
        let selection = picker.frame();
        let context = state.views.chat_context.frame();
        let approval = state.views.yolo.frame();
        assert!(selection.max().x < context.origin.x);
        assert!(context.max().x < approval.origin.x || context.origin.y > approval.max().y);
    }

    #[cfg(debug_assertions)]
    fn capture_offline_composer_fixture(&self) {
        let fixture = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW");
        let (window, input, send, path, ready, offline) = {
            let ivars = self.ivars().0.borrow();
            let Some(state) = ivars.as_ref().filter(|state| offline_composer_fixture(state)) else { return };
            (
                state.views.window.clone(), state.views.input.clone(), state.views.send.clone(),
                state.snapshot.clone().unwrap(), state.can_send() && state.active_thread.is_some(),
                !state.connected,
            )
        };
        let opened = path.with_extension("opened");
        if !opened.is_file() {
            if ready {
                std::fs::write(opened, []).expect("opened the disposable owner chat");
            }
        } else if offline && !path.is_file() {
            assert!(input.isEditable());
            assert!(!send.isEnabled());
            let first = NSString::from_str("Typed while disconnected.");
            input.setString(&first);
            input.setSelectedRange(NSRange::new(first.length(), 0));
            assert!(!self.text_view_do_command_by_selector(
                sel!(textView:doCommandBySelector:), &input, sel!(insertNewline:),
            ).as_bool());
            unsafe { let _: () = msg_send![&*input, insertNewline: Option::<&AnyObject>::None]; }
            assert_eq!(input.string().to_string(), "Typed while disconnected.\n");
            input.setString(&NSString::from_str("Typed while disconnected.\nStill in the draft."));
            self.send(sel!(sendPrompt:), None);
            assert_eq!(input.string().to_string(), "Typed while disconnected.\nStill in the draft.");
            input.scrollRangeToVisible(NSRange::new(0, 0));
            assert!(capture(&window, &path));
            if fixture.as_deref() == Ok("paired-disconnect") {
                NSApplication::sharedApplication(self.mtm()).terminate(None);
            } else if fixture.as_deref() == Ok("paired-reconnect") {
                self.update(|state| {
                    assert_eq!(state.chat.thread.as_deref(), Some("fixture-thread"));
                    assert!(state.views.terminal_button.isEnabled() && !state.views.terminal_button.isHidden());
                });
                self.reconnect_owner(sel!(reconnectOwner:), None);
            }
        } else if ready && path.is_file() {
            assert_eq!(input.string().to_string(), "Typed while disconnected.\nStill in the draft.");
            assert!(send.isEnabled());
            assert!(capture(&window, &path.with_extension("reconnected.png")));
            self.update(|state| {
                state.snapshot = None;
                if fixture.as_deref() == Ok("paired-reconnect") {
                    assert_eq!(state.active_thread.as_deref(), Some("fixture-thread"));
                    assert_eq!(state.views.terminal_button.title().to_string(), "Terminal");
                }
            });
            if fixture.as_deref() == Ok("paired-reconnect") {
                let button = MainThreadBound::new(send, self.mtm());
                let delay = dispatch2::DispatchTime::try_from(std::time::Duration::from_millis(1500)).unwrap();
                DispatchQueue::main().after(delay, move || {
                    assert!(path.with_extension("explicit-send").exists());
                    let mtm = MainThreadMarker::new().expect("main thread");
                    unsafe { button.get(mtm).performClick(None) };
                    let delay = dispatch2::DispatchTime::try_from(std::time::Duration::from_secs(2)).unwrap();
                    DispatchQueue::main().after(delay, move || {
                        let mtm = MainThreadMarker::new().expect("main thread");
                        NSApplication::sharedApplication(mtm).terminate(None);
                    }).unwrap();
                }).unwrap();
                return;
            }
            unsafe { send.performClick(None) };
        }
    }

    #[cfg(debug_assertions)]
    fn capture_owner_reconnect_fixture(&self) {
        let approve = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() == Ok("owner-reconnect-approve");
        if approve && self.capture_owner_earlier_fixture() {
            return;
        }
        let (window, sheet, path) = {
            let mut ivars = self.ivars().0.borrow_mut();
            let Some(state) = ivars.as_mut().filter(|state| owner_reconnect_fixture(state)) else { return };
            let Some((_, sheet)) = &state.interaction_sheet else { return };
            if !state.streaming() || !state.plan.contains("Recovery plan")
                || !state.queue.iter().any(|item| item.id == "owner-queued")
                || !state.goal.as_ref().is_some_and(|goal| goal.status == "paused"
                    && goal.objective == "Verify the owner fixture.")
                || !state.transcript.plain_text().contains("I need approval to finish the check.")
            {
                return;
            }
            assert!(state.views.transcript.working_spinner().is_some());
            let path = if approve {
                state.snapshot.clone()
            } else {
                state.snapshot.take()
            }.expect("owner fixture output");
            (state.views.window.clone(), sheet.clone(), path)
        };
        assert!(capture(&window, &path));
        let sheet_output = path.with_extension("approval.png");
        sheet.setAppearance(window.appearance().as_deref());
        if let Some(content) = sheet.contentView() {
            content.setWantsLayer(true);
            if let Some(layer) = content.layer() {
                let background = NSColor::whiteColor().CGColor();
                unsafe { let _: () = msg_send![&*layer, setBackgroundColor: &*background]; }
            }
        }
        assert!(capture(&sheet, &sheet_output));
        if approve {
            fn allow_once(view: &NSView) -> Option<Retained<NSButton>> {
                view.subviews().iter().find_map(|child| {
                    child.clone().downcast::<NSButton>().ok()
                        .filter(|button| button.title().to_string() == "Allow once")
                        .or_else(|| allow_once(&child))
                })
            }
            let button = allow_once(&sheet.contentView().expect("approval sheet content"))
                .expect("recovered native approval action");
            unsafe { button.performClick(None) };
        }
    }

    #[cfg(debug_assertions)]
    fn capture_owner_earlier_fixture(&self) -> bool {
        let (earlier, screenshot) = {
            let mut ivars = self.ivars().0.borrow_mut();
            let Some(state) = ivars.as_mut().filter(|state| owner_reconnect_fixture(state)) else { return false };
            let Some(path) = state.snapshot.as_ref().filter(|path| path.is_file()) else { return false };
            if state.streaming() || state.waiting || state.interaction_sheet.is_some() {
                return true;
            }
            assert!(state.views.transcript.working_spinner().is_none());
            if state.showing_live_history() {
                assert!(!state.views.older_history.isHidden(), "the owner's earlier cursor is available");
                (Some(state.views.older_history.clone()), None)
            } else {
                assert!(state.views.transcript.string().to_string().contains("Earlier assistant answer."));
                let output = path.with_extension("earlier.png");
                state.snapshot = None;
                (None, Some((state.views.window.clone(), output)))
            }
        };
        if let Some(earlier) = earlier {
            unsafe { earlier.performClick(None) };
        }
        if let Some((window, output)) = screenshot {
            assert!(capture(&window, &output));
        }
        true
    }

    fn verify_output_snapshot(&self, expanded: bool) {
        let view = self.ivars().0.borrow().as_ref().expect("fixture state").views.transcript.clone();
        let window = view.window().expect("fixture window");
        let size = window.contentView().expect("fixture content").frame().size;
        window.setContentSize(NSSize::new(size.width, size.height + 82.));
        window.makeFirstResponder(Some(&view));
        self.update(|state| state.show_text(TranscriptPosition::End));
        let activate = |label| {
            view.layoutSubtreeIfNeeded();
            let range = view.string().rangeOfString(&NSString::from_str(label));
            assert!(range.length > 0, "missing {label}");
            view.click_character_for_snapshot(range.location + 3);
        };
        let tail = "Check 18: passed";
        assert!(!view.string().to_string().contains(tail));
        activate("Show 4 more lines");
        self.update(|state| state.show_text(TranscriptPosition::Follow));
        assert!(view.string().to_string().contains(tail));
        let expected: String = (1..=18).map(|line| format!("Check {line:02}: passed\n")).collect();
        view.copy_buttons().last().unwrap()
            .verify_copy(&NSPasteboard::pasteboardWithUniqueName(), &expected);
        activate("Show less");
        assert!(!view.string().to_string().contains(tail));
        if expanded {
            activate("Show 4 more lines");
            assert!(view.string().to_string().contains(tail));
        }
    }

    fn measure_memory_fixture(&self, window: &NSWindow, screenshot: &Path) {
        use std::time::{Duration, Instant};

        let dwell_ms = std::env::var("KRAKEN_MEMORY_FIXTURE_DWELL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| (1000..=10000).contains(value))
            .unwrap_or(2500);
        let measure = |stage: &str| {
            eprintln!("kraken-memory-begin {stage}");
            std::thread::sleep(Duration::from_millis(dwell_ms));
            eprintln!("kraken-memory-end {stage}");
        };
        let account_window = self.ivars().0.borrow();
        let initial = account_window.as_ref().expect("fixture window");
        assert!(initial.connected && !initial.waiting && initial.active_thread.is_none());
        let workspace = initial.projects.current().to_owned();
        drop(account_window);
        measure("idle");

        let open = |id: &str| objc2::rc::autoreleasepool(|_| {
            self.update(|state| {
                let row = state.threads.iter().find(|row| row.id == id).expect("fixture chat");
                state.open_chat(row.clone());
            });
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let mut ivars = self.ivars().0.borrow_mut();
                let state = ivars.as_mut().expect("fixture window");
                assert!(state.poll(self).is_none(), "unexpected fixture dialog");
                if !state.waiting && state.active_thread.as_deref() == Some(id)
                    && state.transcript.display_page_count() >= 3
                    && state.views.transcript.string().to_string().contains("The tail of the saved reply.")
                {
                    return;
                }
                drop(ivars);
                assert!(Instant::now() < deadline, "fixture chat {id} did not finish loading");
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        open("fixture-thread");
        measure("long-history");

        for index in 0..20 {
            open(if index % 2 == 0 { "workspace-match" } else { "fixture-thread" });
        }
        measure("after-switches");

        self.update(|state| assert!(state.new_chat(workspace.clone())));
        let released = workspace.join("fixture-memory-unsubscribe.log");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut ivars = self.ivars().0.borrow_mut();
            let state = ivars.as_mut().expect("fixture window");
            assert!(state.poll(self).is_none());
            let subscriptions = std::fs::read_to_string(&released).unwrap_or_default();
            if !state.waiting && state.active_thread.is_none()
                && state.transcript.entries().next().is_none() && subscriptions.lines().count() >= 21
            {
                break;
            }
            drop(ivars);
            assert!(Instant::now() < deadline, "idle cleanup did not complete");
            std::thread::sleep(Duration::from_millis(10));
        }
        measure("after-detach");
        // Capture after the last sample so screen capture does not affect RSS.
        open("fixture-thread");
        assert!(capture(window, screenshot));
    }

    #[cfg(debug_assertions)]
    fn verify_composer_followups(&self, window: &NSWindow, path: &Path) {
        use std::time::{Duration, Instant};

        let (input, send, steer) = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().unwrap();
            assert!(state.can_send() && !state.streaming());
            assert_eq!(state.active_thread.as_deref(), Some("fixture-thread"));
            assert_eq!(state.views.send.title().to_string(), "Send");
            assert!(state.views.steer.isHidden());
            (state.views.input.clone(), state.views.send.clone(), state.views.steer.clone())
        };
        let wait = |ready: &dyn Fn(&State) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if objc2::rc::autoreleasepool(|_| {
                    let mut ivars = self.ivars().0.borrow_mut();
                    let state = ivars.as_mut().unwrap();
                    assert!(state.poll(self).is_none());
                    state.can_send() && ready(state)
                }) {
                    return;
                }
                assert!(Instant::now() < deadline, "composer follow-up did not finish");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        input.setString(&NSString::from_str("Hold the background turn"));
        // Both controls target this controller with its matching AppKit selectors.
        unsafe { send.performClick(None) };
        wait(&State::streaming);
        input.setString(&NSString::from_str("Queue for owner: verify the composer button."));
        unsafe { send.performClick(None) };
        wait(&|state| state.streaming() && state.queue.len() == 1);

        let check_layout = |wrapped| {
            let ivars = self.ivars().0.borrow();
            let views = &ivars.as_ref().unwrap().views;
            assert!(views.stop.isEnabled() && steer.isEnabled() && !steer.isHidden());
            assert_eq!(send.title().to_string(), "Queue");
            assert!(views.yolo.frame().max().x < views.stop.frame().origin.x);
            assert!(views.stop.frame().max().x < steer.frame().origin.x);
            assert!(steer.frame().max().x < send.frame().origin.x);
            assert_eq!(steer.frame().origin.y, send.frame().origin.y);
            assert!(send.frame().max().x <= views.chat_surface.bounds().max().x);
            assert!(views.run_location.frame().max().x < views.queue.frame().origin.x);
            assert!(views.attachment_strip.view().frame().max().x < views.queue.frame().origin.x);
            let context = views.chat_context.frame();
            let approval = views.yolo.frame();
            if wrapped {
                assert!(context.origin.y > approval.max().y);
            } else {
                assert!(context.max().x < approval.origin.x);
            }
        };

        let frame = window.frame();
        let mut wide = frame;
        wide.size.width = 1220.;
        window.setFrame_display(wide, false);
        check_layout(false);
        window.setFrame_display(NSRect::new(frame.origin, window.minSize()), false);
        check_layout(true);
        input.setString(&NSString::from_str("Steer the original turn."));
        assert!(capture(window, path));
        unsafe { steer.performClick(None) };
        wait(&|state| !state.streaming());
        assert_eq!(send.title().to_string(), "Send");
        assert!(steer.isHidden() && input.string().is_empty());
        eprintln!("Verified Mac composer Queue, Steer, and return to Send after the turn completes");
    }

    fn verify_history_snapshot(&self) {
        let (view, earlier, newer, latest, pages) = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().expect("history fixture state");
            assert!(state.demo);
            (
                state.views.transcript.clone(),
                state.views.older_history.clone(),
                state.views.newer_history.clone(),
                state.views.latest_history.clone(),
                state.transcript.display_page_count(),
            )
        };
        assert!(pages >= 3);
        let tail = "The tail of the saved reply.";
        let first = "What did we agree to keep?";
        assert!(view.string().to_string().contains(tail));
        let answer = format!(
            "Long saved reply begins here.\n\n{}{tail}",
            "Keep this previously saved line.\n\n".repeat(4500)
        );
        view.copy_buttons()[0].verify_copy(&NSPasteboard::pasteboardWithUniqueName(), &answer);
        for _ in 1..pages {
            unsafe { earlier.performClick(None) };
        }
        assert!(view.string().to_string().contains(first));
        assert!(!newer.isHidden());
        for _ in 1..pages {
            unsafe { newer.performClick(None) };
        }
        assert!(view.string().to_string().contains(tail));
        unsafe { earlier.performClick(None) };
        unsafe { latest.performClick(None) };
        assert!(view.string().to_string().contains(tail));
        for _ in 1..pages {
            unsafe { earlier.performClick(None) };
        }
        let mut ivars = self.ivars().0.borrow_mut();
        let state = ivars.as_mut().expect("history fixture state");
        state.show_text(TranscriptPosition::Start);
        assert!(view.string().to_string().contains(first));

        state.show_latest_history();
        state.show_text(TranscriptPosition::Start);
        let page = state.history_display_page();
        let scroll = &state.views.transcript_scroll;
        let clip = scroll.contentView();
        clip.scrollToPoint(NSPoint::new(0., 96.));
        scroll.reflectScrolledClipView(&clip);
        let prior_position = clip.bounds().origin;
        assert!(prior_position.y > 0. && !at_transcript_end(scroll));
        assert!(!state.views.transcript_jump.isHidden());
        state.transcript.apply(
            crate::transcript::Update::Reply(
                TranscriptRole::Assistant, "fixture-streaming".into(), 0, Default::default(),
            ),
            "New transcript lines arrive.\n".repeat(2200),
        );
        state.show_text(TranscriptPosition::Follow);
        assert_eq!(state.history_display_page(), page);
        assert_eq!(clip.bounds().origin, prior_position);
        assert!(view.string().to_string().contains(tail));
        assert!(!view.string().to_string().contains("New transcript lines arrive."));
        state.show_latest_history();
        state.show_text(TranscriptPosition::End);
        assert!(view.string().to_string().contains("New transcript lines arrive."));
        assert!(at_transcript_end(&state.views.transcript_scroll));
        state.display_page.set(Some(0));
        state.show_text(TranscriptPosition::Start);
        eprintln!("Verified native history navigation, full long-reply copy, and viewport preservation across streamed pages");
    }

    #[cfg(debug_assertions)]
    fn verify_history_scroll_snapshot(&self, window: &NSWindow, path: &Path) {
        use objc2_core_graphics::{CGEvent, CGScrollEventUnit};
        use std::time::Duration;

        let (view, scroll, pages) = {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().expect("history scroll fixture");
            assert!(state.demo);
            (state.views.transcript.clone(), state.views.transcript_scroll.clone(),
                state.transcript.display_page_count())
        };
        assert!(pages > 1);
        let clip = scroll.contentView();
        let edge = |top| {
            let bounds = clip.bounds();
            let document = clip.documentRect();
            let y = if top { document.origin.y } else { document.max().y - bounds.size.height };
            clip.scrollToPoint(clip.constrainBoundsRect(NSRect::new(NSPoint::new(bounds.origin.x, y), bounds.size)).origin);
            scroll.reflectScrolledClipView(&clip);
        };
        let wheel = |delta| {
            let event = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 1, delta, 0, 0)
                .and_then(|event| NSEvent::eventWithCGEvent(&event)).expect("local scroll event");
            scroll.scrollWheel(&event);
        };
        let pump = |stage, ready: &dyn Fn(&State) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let mut ivars = self.ivars().0.borrow_mut();
                let state = ivars.as_mut().expect("history scroll fixture");
                assert!(state.poll(self).is_none());
                if ready(state) {
                    break;
                }
                drop(ivars);
                assert!(Instant::now() < deadline, "transcript did not finish loading while {stage}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let toward_saved_history = || {
            for _ in 1..pages {
                edge(true);
                wheel(2);
                let seam = view.page_boundary_y().expect("a scroll reveals the adjoining page");
                assert!((seam - clip.bounds().origin.y).abs() < 30., "viewport moved away from the seam");
            }
            edge(true);
            wheel(2);
            wheel(2);
        };
        toward_saved_history();
        self.update(|state| {
            assert!(state.scroll_history_loading.is_some(), "a scroll requests the saved page");
            let thread = state.threads.iter().find(|thread| thread.id == "workspace-match").unwrap().clone();
            state.open_chat(thread);
        });
        pump("switching chats", &|state| !state.waiting && state.active_thread.as_deref() == Some("workspace-match"));
        assert!(view.page_boundary_y().is_none(), "the old page stayed with its chat");
        self.update(|state| {
            let thread = state.threads.iter().find(|thread| thread.id == "fixture-thread").unwrap().clone();
            state.open_chat(thread);
        });
        pump("returning to the original chat", &|state| !state.waiting && state.active_thread.as_deref() == Some("fixture-thread"));
        toward_saved_history();
        pump("fetching older messages", &|state| !state.waiting && state.earlier_pages.len() == 1);
        assert!(view.string().to_string().contains("Earlier provider page needle"));
        assert!(view.string().to_string().contains("Needle inside the long saved reply"));
        let seam = view.page_boundary_y().expect("saved page joined to the current page");
        assert!((seam - clip.bounds().origin.y).abs() < 30.);
        edge(true);
        assert!(capture(window, &path.with_extension("earlier.png")));
        for _ in 1..pages {
            edge(false);
            wheel(-2);
        }
        edge(false);
        assert!(view.string().to_string().contains("The latest end of the saved reply."));
        assert!(at_transcript_end(&scroll));
        eprintln!("Verified native wheel paging in both directions, saved-history loading, and viewport retention across a chat switch");
    }

    fn verify_history_find_snapshot(&self, fail_earlier_page: bool) {
        // The snapshot path has already been taken. Drive the normal search
        // worker and history request loop until each query completes.
        let find = |query: &str| {
            self.update(|state| state.find_transcript(query.into()));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
            loop {
                let mut ivars = self.ivars().0.borrow_mut();
                let state = ivars.as_mut().expect("history find fixture");
                assert!(state.poll(self).is_none());
                if state.history_find.is_none() {
                    return;
                }
                drop(ivars);
                assert!(std::time::Instant::now() < deadline, "search timed out for {query}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let snapshot = || {
            let ivars = self.ivars().0.borrow();
            let state = ivars.as_ref().expect("history find fixture");
            let view: &NSTextView = &state.views.transcript;
            let selection = NSTextInputClient::selectedRange(view);
            let selected = view.string().substringWithRange(selection).to_string();
            (
                state.history_index,
                state.history_display_page(),
                state.views.transcript_scroll.contentView().bounds().origin,
                selection,
                selected,
                state.status_text.borrow().clone(),
            )
        };
        assert_eq!(snapshot().0, 0);
        let first = "Needle inside the long saved reply";
        find(&first.to_uppercase());
        let current = snapshot();
        assert_eq!(current.4, first);
        assert_eq!(current.0, 0);
        let oldest = "Earlier provider page needle";
        find(&oldest.to_uppercase());
        let matched = snapshot();
        if fail_earlier_page {
            assert!(matched.5.starts_with("Search stopped"), "{}", matched.5);
            assert_eq!((&matched.0, &matched.1, &matched.2, &matched.3, &matched.4),
                       (&current.0, &current.1, &current.2, &current.3, &current.4));
            eprintln!("Verified an earlier-page error preserves the native viewport and selection");
            return;
        }
        assert!(matched.0 > 0);
        assert_eq!(matched.4, oldest);
        find("This query has no candidate");
        let absent = snapshot();
        assert_eq!((&absent.0, &absent.1, &absent.2, &absent.3, &absent.4),
                   (&matched.0, &matched.1, &matched.2, &matched.3, &matched.4));
        assert_eq!(absent.5, "No match in this chat");
        find(oldest);
        eprintln!("Verified native Find across a long display page and an earlier provider page, with exact selection and no-match viewport preservation");
    }

    fn verify_owner_compaction_snapshot(&self, window: &NSWindow, output: &Path, rejected: bool) {
        let menu = self.header_chat_menu().expect("owner compaction chat menu");
        let action = menu.itemWithTitle(&NSString::from_str("Compact Chat Context"))
            .expect("manual compaction menu item");
        self.perform_chat_action(&action);
        {
            let state = self.ivars().0.borrow();
            let state = state.as_ref().expect("owner compaction fixture");
            assert!(state.waiting);
            assert_eq!(*state.status_text.borrow(), "Compacting chat context…");
        }
        assert!(capture(window, &output.with_extension("progress.png")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let mut ivars = self.ivars().0.borrow_mut();
            let state = ivars.as_mut().expect("owner compaction fixture");
            assert!(state.poll(self).is_none());
            if !state.waiting {
                let status = state.status_text.borrow();
                if rejected {
                    assert!(status.starts_with("Couldn’t compact chat context."), "{status}");
                } else {
                    assert_eq!(*status, "Chat context compacted");
                }
                eprintln!("Verified owner compaction in the Mac chat menu · {status}");
                break;
            }
            drop(ivars);
            assert!(std::time::Instant::now() < deadline, "owner compaction result timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn capture_owner_auto_compaction(&self, output: &Path, reopened: bool) {
        self.show_settings(sel!(showSettings:), None);
        let (window, field) = {
            let state = self.ivars().0.borrow();
            let settings = state.as_ref().and_then(|state| state.settings.as_ref()).expect("owner Settings");
            (settings.window.clone(), settings.auto_compaction_snapshot_field())
        };
        assert!(field.isEnabled());
        assert_eq!(field.stringValue().to_string(), if reopened { "63" } else { "40" });
        if !reopened {
            assert!(capture(&window, &output.with_extension("default.png")));
            field.setStringValue(&NSString::from_str("63"));
            self.set_auto_compaction_percent(sel!(setAutoCompactionPercent:), &field);
            assert!(!field.isEnabled(), "wait for the owner's write acknowledgement");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !field.isEnabled() {
                let mut ivars = self.ivars().0.borrow_mut();
                let state = ivars.as_mut().expect("owner Settings fixture");
                assert!(state.poll(self).is_none());
                drop(ivars);
                assert!(std::time::Instant::now() < deadline, "owner preference update timed out");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            field.setStringValue(&NSString::from_str("0"));
            self.set_auto_compaction_percent(sel!(setAutoCompactionPercent:), &field);
        }
        assert_eq!(field.stringValue().to_string(), "63");
        assert!(capture(&window, output));
        eprintln!("Verified the owner-backed auto-compaction field shows 63%");
    }

    fn capture_owner_codex_threshold(&self, output: &Path, expected: &str) {
        self.show_settings(sel!(showSettings:), None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let mut ivars = self.ivars().0.borrow_mut();
            let state = ivars.as_mut().expect("owner Settings fixture");
            assert!(state.poll(self).is_none());
            let settings = state.settings.as_ref().expect("owner Settings");
            let value = settings.compaction_snapshot_value();
            if value != "Loading…" {
                match expected {
                    "custom" => {
                        assert!(value.ends_with(" tokens"), "{value}");
                        assert_eq!(value.chars().filter(char::is_ascii_digit).collect::<String>(), "42000");
                    }
                    "default" => assert_eq!(value, "Model default"),
                    "error" => assert_eq!(value, "Unavailable"),
                    _ => panic!("Unknown fixture: {expected}"),
                }
                assert_eq!(settings.auto_compaction_snapshot_field().stringValue().to_string(), "40");
                assert!(capture(&settings.window, output));
                settings.verify_compaction_snapshot_scope(state.projects.current());
                eprintln!("Verified the owner-backed Codex threshold: {value}");
                return;
            }
            drop(ivars);
            assert!(std::time::Instant::now() < deadline, "Codex threshold timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn popup_explainer(&self) -> Option<PopupExplainer> {
        self.ivars().0.borrow().as_ref()?.engine.as_ref().map(Engine::popup_explainer)
    }

    fn schedule_interaction_tick(&self) {
        let target = MainThreadBound::new(objc2::rc::Weak::new(self), self.mtm());
        DispatchQueue::main().exec_async(move || {
            let marker = MainThreadMarker::new().expect("main dispatch queue");
            if let Some(controller) = target.get(marker).load() {
                controller.tick();
            }
        });
    }

    fn interaction_sheet(
        &self,
        request: u64,
        alert: &NSAlert,
        explanation: Option<ExplanationControl>,
        settle: impl FnOnce(&Controller, NSModalResponse) + 'static,
    ) {
        self.begin_interaction(request, alert.window(), |parent, completion| {
            alert.beginSheetModalForWindow_completionHandler(parent, Some(completion));
        }, move |controller, response| {
            let _keep_explanation_alive = explanation;
            settle(controller, response);
        });
    }

    fn begin_interaction(
        &self,
        request: u64,
        window: Retained<NSWindow>,
        present: impl FnOnce(&NSWindow, &block2::Block<dyn Fn(NSModalResponse)>),
        settle: impl FnOnce(&Controller, NSModalResponse) + 'static,
    ) {
        let parent = {
            let mut ivars = self.ivars().0.borrow_mut();
            let Some(state) = ivars.as_mut() else { return };
            state.interaction_sheet = Some((request, window));
            state.presentation_window()
        };
        let controller = objc2::rc::Weak::new(self);
        let settle = RefCell::new(Some(settle));
        let completion = block2::RcBlock::new(move |response: NSModalResponse| {
            let Some(controller) = controller.load() else { return };
            let active = {
                let mut ivars = controller.ivars().0.borrow_mut();
                let Some(state) = ivars.as_mut() else { return };
                if state.interaction_sheet.as_ref().is_none_or(|(active, _)| *active != request) {
                    return;
                }
                state.interaction_sheet.take().is_some()
            };
            if active && let Some(settle) = settle.borrow_mut().take() {
                settle(&controller, response);
            }
            controller.schedule_interaction_tick();
        });
        present(&parent, &completion);
    }

    fn answer_interaction(&self, action: Action) {
        self.update(|state| {
            state.request(action, "Working…");
        });
    }

    fn question_sheet(
        &self,
        request: u64,
        mut questions: VecDeque<Question>,
        mut answers: Vec<(String, String)>,
    ) {
        let Some(question) = questions.pop_front() else {
            self.answer_interaction(Action::AnswerQuestions { request, answers });
            return;
        };
        let (alert, field, menu) = question_alert(self.mtm(), &question);
        let context = PopupContext::question(&question);
        let explanation = ExplanationControl::attach(&alert, self.popup_explainer(), context);
        self.interaction_sheet(request, &alert, Some(explanation), move |controller, response| {
            if response == NSAlertFirstButtonReturn
                && let Some(value) = question_answer(&question, field.as_deref(), menu.as_deref())
            {
                answers.push((question.id, value));
                controller.question_sheet(request, questions, answers);
            } else {
                controller.answer_interaction(Action::AnswerQuestions { request, answers: Vec::new() });
            }
        });
    }

    fn mcp_sheet(&self, request: u64, editor: window_mcp::Editor) {
        let surface = editor.surface.clone();
        self.begin_interaction(request, surface.window(), |parent, completion| {
            surface.begin(parent, completion);
        }, move |controller, selection| {
            if let Some(response) = editor.response(selection) {
                controller.answer_interaction(Action::AnswerMcpElicitation { request, response });
            } else {
                editor.show_invalid();
                controller.mcp_sheet(request, editor);
            }
        });
    }

    fn present_dialog(&self, dialog: Dialog) {
        let mtm = self.mtm();
        match dialog {
            Dialog::WorktreeChat(handoff) => {
                let alert = worktree_chat_alert(mtm, &handoff);
                if alert.runModal() == NSAlertSecondButtonReturn {
                    self.update(|state| state.continue_worktree_chat(handoff));
                }
            }
            Dialog::WorktreeTransfer(transfer) => {
                let alert = worktree_transfer_alert(mtm, &transfer.summary);
                if alert.runModal() == NSAlertSecondButtonReturn {
                    self.update(|state| state.stage_worktree_changes(transfer));
                }
            }
            Dialog::WorktreePicker { workspace, worktrees } => {
                let (alert, picker) = window_git::worktree_picker(mtm, &worktrees);
                if alert.runModal() == NSAlertFirstButtonReturn
                    && let Ok(index) = usize::try_from(picker.indexOfSelectedItem())
                    && let Some(worktree) = worktrees.get(index)
                {
                    self.update(|state| state.open_listed_worktree(&workspace, worktree));
                } else {
                    self.update(|state| {
                        if state.projects.current() == workspace {
                            state.status(if state.streaming() { "Working…" } else { "Ready" });
                        }
                    });
                }
            }
            Dialog::McpInventory { scope, text, servers, needs_load } => self.show_mcp_inventory(scope, &text, servers, needs_load),
            Dialog::AppInventory { scope, result, cursor } => self.show_app_inventory(scope, result, cursor),
            Dialog::Plugins { workspace, result } => self.show_plugins(workspace, result),
            Dialog::ProjectCodexSettings { workspace, view } => self.edit_project_codex(workspace, view),
            Dialog::ChatPermissionProfiles { workspace, thread, profiles } => {
                let (alert, picker) = chat_permission_alert(mtm, &profiles);
                if alert.runModal() == NSAlertFirstButtonReturn
                    && let Ok(index) = usize::try_from(picker.indexOfSelectedItem())
                    && let Some(profile) = profiles.get(index).filter(|profile| profile.allowed)
                {
                    self.update(|state| {
                        if state.projects.current() == workspace && state.chat.thread.as_deref() == Some(thread.as_str())
                            && state.connected && !state.archived && !state.waiting && !state.streaming()
                        {
                            state.waiting = state.request(Action::ChatPermissions {
                                workspace, thread, profile: Some(profile.id.clone()), reply: None,
                            }, "Changing Codex permission profile…");
                        }
                    });
                }
            }
            Dialog::ChooseSkill { workspace, choices } => {
                let alert = NSAlert::new(mtm);
                alert.setMessageText(&NSString::from_str("Use a Skill"));
                let picker = NSPopUpButton::initWithFrame_pullsDown(
                    NSPopUpButton::alloc(mtm),
                    rect(0., 0., 410., 29.),
                    false,
                );
                for choice in &choices {
                    let repeated = choices
                        .iter()
                        .filter(|other| other.title == choice.title)
                        .nth(1)
                        .is_some();
                    let title = if repeated {
                        format!("{} · {}", choice.title, choice.path)
                    } else {
                        choice.title.clone()
                    };
                    picker.addItemWithTitle(&NSString::from_str(&title));
                }
                alert.setAccessoryView(Some(&picker));
                alert.addButtonWithTitle(&NSString::from_str("Add to Draft"));
                alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                if alert.runModal() == NSAlertFirstButtonReturn
                    && let Ok(index) = usize::try_from(picker.indexOfSelectedItem())
                    && let Some(choice) = choices.get(index)
                {
                    self.update(|state| {
                        if state.projects.current() != workspace || state.archived {
                            return;
                        }
                        let mut draft = state.views.input.string().to_string();
                        if draft.contains(&choice.mention) {
                            return;
                        }
                        if draft.len() + choice.mention.len() + 1 > INPUT_LIMIT {
                            state.notice("The draft is too large to add a skill.");
                            return;
                        }
                        if !draft.is_empty() && !draft.ends_with(char::is_whitespace) {
                            draft.push(' ');
                        }
                        draft.push_str(&choice.mention);
                        state.views.input.setString(&NSString::from_str(&draft));
                        state.status("Skill added to this draft");
                    });
                }
            }
            Dialog::SkillConsent { pending, review, remembered } => {
                self.review_draft_skills(pending, review, remembered);
            }
            Dialog::Text {
                title,
                text,
                monospaced,
            } => {
                read_dialog(mtm, &title, &text, monospaced);
            }
            Dialog::Goal => {
                let alert = {
                    let state = self.ivars().0.borrow();
                    let goal = state.as_ref().and_then(|state| state.goal.as_ref());
                    goal_alert(mtm, goal)
                };
                alert.runModal();
            }
            Dialog::ConnectedApps(apps) => {
                connected_apps_alert(mtm, &apps).runModal();
            }
            Dialog::Confirm { request, details, command, choices } => {
                let alert = approval_alert(mtm, &details, command.as_deref(), choices);
                let explanation = ExplanationControl::attach(
                    &alert,
                    self.popup_explainer(),
                    PopupContext::approval(&details, command.as_deref()),
                );
                self.interaction_sheet(request, &alert, Some(explanation), move |controller, response| {
                    let action = if allow_for_session(choices, response) {
                        Action::ApprovalForSession { request }
                    } else {
                        Action::Approval { request, accepted: choices.once && response == NSAlertSecondButtonReturn }
                    };
                    controller.answer_interaction(action);
                });
            }
            Dialog::ProjectChatApproval { request, details, prompt_start, can_allow_for_turn } => {
                let (alert, explanation) =
                    project_chat_alert(mtm, &details, prompt_start, can_allow_for_turn, self.popup_explainer());
                self.interaction_sheet(request, &alert, Some(explanation), move |controller, response| {
                    controller.answer_interaction(project_chat_approval_action(request, response));
                });
            }
            Dialog::Questions { request, questions } => {
                self.question_sheet(request, questions.into(), Vec::new());
            }
            Dialog::McpElicitation { request, background, prompt } => {
                self.mcp_sheet(request, window_mcp::Editor::new(mtm, prompt, background.as_deref()));
            }
            Dialog::Permissions {
                request,
                details,
                filesystem,
                network,
                can_allow_for_session,
            } => {
                let (alert, choices, session) =
                    permission_prompt(mtm, &details, filesystem, network, can_allow_for_session);
                let explanation = ExplanationControl::attach(
                    &alert,
                    self.popup_explainer(),
                    PopupContext::approval(&details, None),
                );
                self.interaction_sheet(request, &alert, Some(explanation), move |controller, response| {
                    let (filesystem, network, scope) = permission_choice(&choices, session.as_deref(), response);
                    controller.answer_interaction(Action::PermissionDecision { request, filesystem, network, scope });
                });
            }
        }
    }

    fn send_terminal_keys(&self, sender: &TerminalTranscript, text: String) -> bool {
        let Ok(ivars) = self.ivars().0.try_borrow() else {
            return false;
        };
        let Some(state) = ivars.as_ref() else {
            return false;
        };
        let id = state
            .shells
            .iter()
            .find(|shell| std::ptr::eq(sender, &*shell.transcript))
            .and_then(|shell| shell.id.as_ref());
        let (Some(id), Some(engine)) = (id, state.engine.as_ref()) else {
            return false;
        };
        engine
            .send(Action::WriteShell { id: id.clone(), text })
            .is_ok()
    }

    fn update(&self, operation: impl FnOnce(&mut State)) {
        let mut ivars = self.ivars().0.borrow_mut();
        let Some(state) = ivars.as_mut() else { return };
        operation(state);
        state.controls();
    }
}

fn approval_alert(
    mtm: MainThreadMarker, details: &str, command: Option<&str>, choices: CommandApprovalChoices,
) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Approval required"));
    let preview = if command.is_some() {
        terminal_preview(mtm, details, command, 449., 185.)
    } else {
        dialog_details(mtm, details)
    };
    let subject = if command.is_some() { "Copy command" } else { "Copy details" };
    alert.setAccessoryView(Some(&copy_preview(mtm, &preview, subject, command.unwrap_or(details))));
    alert.addButtonWithTitle(&NSString::from_str("Deny"));
    if choices.once {
        alert.addButtonWithTitle(&NSString::from_str("Allow once"));
    }
    if choices.session {
        alert.addButtonWithTitle(&NSString::from_str("Allow for this session"));
    }
    alert
}

fn allow_for_session(choices: CommandApprovalChoices, response: NSModalResponse) -> bool {
    choices.session && response == if choices.once { NSAlertThirdButtonReturn } else { NSAlertSecondButtonReturn }
}

const REVOKE_PROJECT_CHAT_APPROVAL: &str = "Revoke Project Chat Auto-Approval";

fn project_chat_alert(
    mtm: MainThreadMarker,
    details: &str,
    prompt_start: Option<usize>,
    can_allow_for_turn: bool,
    explainer: Option<PopupExplainer>,
) -> (Retained<NSAlert>, ExplanationControl) {
    let alert = project_chat_approval_alert(mtm, details, prompt_start, can_allow_for_turn);
    alert.setMessageText(&NSString::from_str("Start a separate chat?"));
    if can_allow_for_turn {
        alert.setInformativeText(&NSString::from_str(
            "Allow for this turn also approves later requests to open chats in this project. Revoke from the Agent menu.",
        ));
    }
    let explanation = ExplanationControl::attach(
        &alert,
        explainer,
        PopupContext::approval(&format!("Start a separate chat?\n\n{details}"), None),
    );
    (alert, explanation)
}

fn project_chat_approval_alert(
    mtm: MainThreadMarker,
    details: &str,
    prompt_start: Option<usize>,
    can_allow_for_turn: bool,
) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Approval required"));
    let section = prompt_start.and_then(|offset| details.split_at_checked(offset));
    let preview = if let Some((metadata, prompt)) = section {
        let rendered = crate::transcript::popup_markdown_sections([(metadata, prompt)]);
        rendered_preview(mtm, rendered, 449., 185.)
    } else {
        dialog_details(mtm, details)
    };
    alert.setAccessoryView(Some(&copy_preview(mtm, &preview, "Copy details", details)));
    alert.addButtonWithTitle(&NSString::from_str("Deny"));
    alert.addButtonWithTitle(&NSString::from_str("Allow once"));
    if can_allow_for_turn {
        alert.addButtonWithTitle(&NSString::from_str("Allow for this turn"));
    }
    alert
}

fn project_chat_approval_action(request: u64, response: NSModalResponse) -> Action {
    let decision = if response == NSAlertSecondButtonReturn {
        ProjectChatDecision::AllowOnce
    } else if response == NSAlertThirdButtonReturn {
        ProjectChatDecision::AllowForTurn
    } else {
        ProjectChatDecision::Deny
    };
    Action::ProjectChatApproval { request, decision }
}

fn permission_alert<'a>(
    mtm: MainThreadMarker,
    details: &str,
    choices: impl IntoIterator<Item = &'a str>,
) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Codex requests permissions"));
    alert.setInformativeText(&NSString::from_str(
        "Any permission you grant applies to this turn.",
    ));
    let preview = dialog_details(mtm, details);
    alert.setAccessoryView(Some(&copy_preview(mtm, &preview, "Copy details", details)));
    for label in choices {
        alert.addButtonWithTitle(&NSString::from_str(label));
    }
    alert
}

fn permission_prompt(
    mtm: MainThreadMarker, details: &str, filesystem: bool, network: bool, can_allow_for_session: bool,
) -> (Retained<NSAlert>, Vec<(bool, bool)>, Option<Retained<NSButton>>) {
    let mut buttons = vec![("Deny", false, false)];
    if filesystem {
        buttons.push(("Allow file access", true, false));
    }
    if network {
        buttons.push(("Allow network", false, true));
    }
    if filesystem && network {
        buttons.push(("Allow both", true, true));
    }
    let alert = permission_alert(mtm, details, buttons.iter().map(|(label, _, _)| *label));
    let session = can_allow_for_session.then(|| {
        alert.setInformativeText(&NSString::from_str(
            "Choose a scope for any permissions you grant. The default is this turn.",
        ));
        let panel = alert.accessoryView().expect("permission details");
        let size = panel.frame().size;
        for view in panel.subviews() {
            let origin = view.frame().origin;
            view.setFrameOrigin(NSPoint::new(origin.x, origin.y + 27.));
        }
        panel.setFrameSize(NSSize::new(size.width, size.height + 27.));
        let checkbox = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str("Allow for this session"), None, None, mtm,
            )
        };
        checkbox.setFrame(rect(0., 0., size.width, 24.));
        panel.addSubview(&checkbox);
        checkbox
    });
    (alert, buttons.into_iter().map(|(_, filesystem, network)| (filesystem, network)).collect(), session)
}

fn permission_choice(
    choices: &[(bool, bool)], session: Option<&NSButton>, response: NSModalResponse,
) -> (bool, bool, Option<PermissionScope>) {
    let (filesystem, network) = usize::try_from(response.saturating_sub(NSAlertFirstButtonReturn))
        .ok().and_then(|index| choices.get(index).copied()).unwrap_or_default();
    let scope = ((filesystem || network) && session.is_some_and(|button| button.state() == NSControlStateValueOn))
        .then_some(PermissionScope::Session);
    (filesystem, network, scope)
}

fn chat_permission_alert(
    mtm: MainThreadMarker,
    profiles: &[PermissionProfile],
) -> (Retained<NSAlert>, Retained<NSPopUpButton>) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Chat Permission Profile"));
    alert.setInformativeText(&NSString::from_str("Applies to future turns in this Codex chat."));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm), rect(0., 0., 370., 29.), false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str("Permission profile")));
    if let Some(menu) = picker.menu() {
        menu.setAutoenablesItems(false);
    }
    for (index, profile) in profiles.iter().enumerate() {
        let title = if profile.allowed { profile.id.clone() } else { format!("{} (blocked by policy)", profile.id) };
        picker.addItemWithTitle(&NSString::from_str(&title));
        if let Some(item) = picker.itemAtIndex(index as isize) {
            item.setEnabled(profile.allowed);
            if let Some(description) = &profile.description {
                item.setToolTip(Some(&NSString::from_str(description)));
            }
        }
    }
    let first_allowed = profiles.iter().position(|profile| profile.allowed);
    if let Some(index) = first_allowed {
        picker.selectItemAtIndex(index as isize);
    } else {
        picker.setEnabled(false);
    }
    alert.setAccessoryView(Some(&picker));
    let apply = alert.addButtonWithTitle(&NSString::from_str("Apply"));
    apply.setEnabled(first_allowed.is_some());
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    (alert, picker)
}

fn read_dialog(mtm: MainThreadMarker, title: &str, text: &str, monospaced: bool) {
    read_alert(mtm, title, text, monospaced).runModal();
}

fn worktree_transfer_alert(mtm: MainThreadMarker, text: &str) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Stage changes in the primary checkout?"));
    let preview = terminal_preview(mtm, text, None, 620., 280.);
    alert.setAccessoryView(Some(&preview));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Stage Changes"));
    alert
}

fn worktree_chat_alert(mtm: MainThreadMarker, handoff: &WorktreeChat) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Continue chat in the primary checkout?"));
    let detail = format!(
        "Codex will create a chat with the saved conversation.\n\nSource: {}\nPrimary checkout: {}",
        handoff.workspace.display(), handoff.destination.display(),
    );
    alert.setInformativeText(&NSString::from_str(&detail));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Continue Chat"));
    alert
}

fn read_alert(mtm: MainThreadMarker, title: &str, text: &str, monospaced: bool) -> Retained<NSAlert> {
    let preview = if monospaced {
        terminal_preview(mtm, text, None, 620., 320.)
    } else {
        scroll_preview(mtm, text, 620., 320., &NSFont::systemFontOfSize(13.))
    };
    let subject = if monospaced { "Copy output" } else { "Copy text" };
    preview_alert(mtm, title, text, &preview, subject)
}

fn plan_alert(mtm: MainThreadMarker, plan: &str) -> Retained<NSAlert> {
    let preview = markdown_preview(mtm, plan, true, 620., 320.);
    preview_alert(mtm, "Turn Plan", plan, &preview, "Copy plan")
}

fn connected_apps_alert(mtm: MainThreadMarker, apps: &[(String, String)]) -> Retained<NSAlert> {
    if apps.is_empty() {
        return read_alert(mtm, "Connected Apps", "No entries reported.", false);
    }
    let sections = apps.iter().map(|(name, description)| (name.as_str(), description.as_str()));
    let source = sections
        .clone()
        .map(|(name, description)| format!("{name}\n{description}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let preview = rendered_preview(
        mtm, crate::transcript::popup_markdown_sections(sections), 620., 320.,
    );
    preview_alert(mtm, "Connected Apps", &source, &preview, "Copy text")
}

fn goal_alert(mtm: MainThreadMarker, goal: Option<&Goal>) -> Retained<NSAlert> {
    let Some(goal) = goal else {
        return read_alert(mtm, "Goal", "This chat has no goal.", false);
    };
    let used = goal.budget.map_or_else(
        || format!("{} tokens used", goal.tokens),
        |budget| format!("{} of {budget} tokens used", goal.tokens),
    );
    let metadata = format!("{}\n{used}", goal.status);
    let source = format!("{}\n\n{metadata}", goal.objective);
    let preview = markdown_preview(mtm, &goal.objective, true, 620., 320.);
    let alert = preview_alert(mtm, "Goal", &source, &preview, "Copy text");
    alert.setInformativeText(&NSString::from_str(&metadata));
    alert
}

fn preview_alert(
    mtm: MainThreadMarker,
    title: &str,
    source: &str,
    preview: &NSScrollView,
    copy_label: &str,
) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setAccessoryView(Some(&copy_preview(mtm, preview, copy_label, source)));
    alert.addButtonWithTitle(&NSString::from_str("Close"));
    alert
}

fn cloud_open_task_alert(mtm: MainThreadMarker) -> (Retained<NSAlert>, Retained<NSTextField>) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Open Hosted Task"));
    alert.setInformativeText(&NSString::from_str("Continue the task in Codex Cloud in your browser."));
    let field = text_input(mtm, rect(0., 0., 320., 26.));
    field.setPlaceholderString(Some(&NSString::from_str("Task ID from Recent Tasks")));
    field.setAccessibilityLabel(Some(&NSString::from_str("Cloud task ID")));
    alert.setAccessoryView(Some(&field));
    alert.window().setInitialFirstResponder(Some(&field));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Open in Codex Cloud"));
    (alert, field)
}

fn cloud_submit_fields(mtm: MainThreadMarker) -> Option<(String, String)> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("New Cloud Task"));
    alert.setInformativeText(&NSString::from_str(
        "Run a task in the selected Codex Cloud environment on the current Git branch.",
    ));
    let fields = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 460., 212.));
    let environment = text_input(mtm, rect(0., 182., 460., 27.));
    environment.setPlaceholderString(Some(&NSString::from_str("Environment ID")));
    environment.setAccessibilityLabel(Some(&NSString::from_str("Environment ID")));
    fields.addSubview(&environment);
    let prompt_label = label(mtm, "Task instructions", rect(0., 153., 460., 19.), &fields);
    prompt_label.setFont(Some(&NSFont::systemFontOfSize(13.)));
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., 460., 144.));
    scroll.setBorderType(NSBorderType::BezelBorder);
    scroll.setHasVerticalScroller(true);
    let input = NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(0., 0., 450., 144.));
    input.setFont(Some(&NSFont::systemFontOfSize(13.)));
    input.setRichText(false);
    input.setVerticallyResizable(true);
    input.setTextContainerInset(NSSize::new(6., 6.));
    input.setAccessibilityLabel(Some(&NSString::from_str("Task instructions")));
    scroll.setDocumentView(Some(&input));
    fields.addSubview(&scroll);
    alert.setAccessoryView(Some(&fields));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Submit Cloud Task"));
    (alert.runModal() == NSAlertSecondButtonReturn).then(|| {
        (
            environment.stringValue().to_string(),
            input.string().to_string(),
        )
    })
}

fn goal_fields(
    mtm: MainThreadMarker,
    objective: &str,
    budget: Option<i64>,
    start: bool,
) -> Option<(String, Option<i64>)> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(if start {
        "Start a Goal"
    } else {
        "Edit Goal"
    }));
    if start {
        alert.setInformativeText(&NSString::from_str("Codex can continue across turns until the objective is complete or paused. Tool approvals and account limits still apply."));
    }
    let fields = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 460., 154.));
    let (objective, criteria) = objective
        .split_once("\n\nCompletion criteria\n")
        .unwrap_or((objective, ""));
    let objective_input = text_input(mtm, rect(0., 104., 456., 27.));
    label(mtm, "Objective", rect(0., 134., 456., 17.), &fields);
    objective_input.setStringValue(&NSString::from_str(objective));
    objective_input
        .setPlaceholderString(Some(&NSString::from_str("What should Codex accomplish?")));
    fields.addSubview(&objective_input);
    let criteria_input = text_input(mtm, rect(0., 54., 456., 27.));
    label(
        mtm,
        "Completion criteria",
        rect(0., 84., 456., 17.),
        &fields,
    );
    criteria_input.setStringValue(&NSString::from_str(criteria));
    criteria_input.setPlaceholderString(Some(&NSString::from_str(
        "Example: All integration tests pass",
    )));
    fields.addSubview(&criteria_input);
    let budget_input = text_input(mtm, rect(0., 5., 456., 27.));
    budget_input.setPlaceholderString(Some(&NSString::from_str("Token budget (optional)")));
    if let Some(budget) = budget {
        budget_input.setStringValue(&NSString::from_str(&budget.to_string()));
    }
    fields.addSubview(&budget_input);
    alert.setAccessoryView(Some(&fields));
    alert
        .window()
        .setInitialFirstResponder(Some(&objective_input));
    alert.addButtonWithTitle(&NSString::from_str(if start {
        "Start Goal"
    } else {
        "Save Goal"
    }));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if alert.runModal() != NSAlertFirstButtonReturn {
        return None;
    }
    let mut objective = objective_input.stringValue().to_string();
    let criteria = criteria_input.stringValue().to_string();
    if !objective.trim().is_empty() && !criteria.trim().is_empty() {
        objective.push_str("\n\nCompletion criteria\n");
        objective.push_str(criteria.trim());
    }
    let budget = budget_input.stringValue().to_string();
    let budget = if budget.trim().is_empty() {
        None
    } else {
        match budget.trim().parse::<i64>().ok().filter(|value| *value > 0) {
            Some(value) => Some(value),
            None => {
                let error = NSAlert::new(mtm);
                error.setMessageText(&NSString::from_str(
                    "Enter a positive whole-number token budget.",
                ));
                error.runModal();
                return None;
            }
        }
    };
    Some((objective, budget))
}

const TERMINAL_LINE_HINT: &str = "Type a shell command and press Return";

struct ShellPanel {
    window: Retained<NSWindow>,
    input: Retained<NSTextField>,
    interrupt: Retained<NSButton>,
    transcript: Retained<TerminalTranscript>,
    direct_input: Retained<NSButton>,
    screen: TerminalScreen,
    id: Option<String>,
}

impl ShellPanel {
    fn new(
        mtm: MainThreadMarker,
        controller: &Controller,
        id: String,
        workspace: &Path,
        host: Option<&str>,
        index: usize,
    ) -> Self {
        let frame = rect(0., 0., 640., 388.);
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
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        let folder = workspace
            .file_name()
            .unwrap_or(workspace.as_os_str())
            .to_string_lossy();
        let title = match host {
            Some(host) => format!("Remote Terminal · {host} · {}", workspace.display()),
            None => format!("Project Terminal · {folder}"),
        };
        window.setTitle(&NSString::from_str(&title));
        window.setMinSize(NSSize::new(450., 260.));
        window.setDelegate(Some(ProtocolObject::from_ref(controller)));
        let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
        window.setContentView(Some(&root));
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let height = NSAutoresizingMaskOptions::ViewHeightSizable;
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(12., 49., 616., 326.));
        scroll.setHasVerticalScroller(true);
        scroll.setAutoresizingMask(width | height);
        let transcript =
            TerminalTranscript::new(mtm, rect(0., 0., 612., 322.), controller);
        transcript.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(
            12.,
            unsafe { NSFontWeightRegular },
        )));
        transcript.setEditable(false);
        transcript.setSelectable(true);
        transcript.setVerticallyResizable(true);
        transcript.setAutoresizingMask(width);
        transcript.setTextContainerInset(NSSize::new(7., 7.));
        if let Some(container) = unsafe { transcript.textContainer() } {
            container.setWidthTracksTextView(true);
            container.setLineFragmentPadding(0.);
        }
        scroll.setDocumentView(Some(&transcript));
        root.addSubview(&scroll);
        let direct_input = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str("Direct input"),
                Some(controller),
                Some(sel!(toggleTerminalDirectInput:)),
                mtm,
            )
        };
        direct_input.setFrame(rect(12., 12., 108., 28.));
        direct_input.setKeyEquivalent(&NSString::from_str("i"));
        direct_input.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
        );
        direct_input.setToolTip(Some(&NSString::from_str(
            "Send keystrokes to the terminal as you type (Shift-Command-I).",
        )));
        root.addSubview(&direct_input);
        let input = text_input(mtm, rect(126., 12., 395., 28.));
        input.setPlaceholderString(Some(&NSString::from_str(TERMINAL_LINE_HINT)));
        input.setAutoresizingMask(width);
        if let Some(cell) = input.cell() {
            cell.setSendsActionOnEndEditing(false);
        }
        unsafe {
            input.setTarget(Some(controller));
            input.setAction(Some(sel!(writeTerminalLine:)));
        }
        root.addSubview(&input);
        let marked = label(mtm, "", rect(132., 17., 389., 18.), &root);
        marked.setAccessibilityLabel(Some(&NSString::from_str("Terminal text composition")));
        marked.setLineBreakMode(NSLineBreakMode::ByTruncatingHead);
        marked.setAutoresizingMask(width);
        marked.setHidden(true);
        transcript.attach_text_input(&input, &marked);
        let interrupt = button(
            mtm,
            "Interrupt",
            rect(531., 12., 96., 28.),
            controller,
            sel!(interruptTerminal:),
            &root,
        );
        interrupt.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        window.center();
        let origin = window.frame().origin;
        let offset = 24. * index as f64;
        window.setFrameOrigin(NSPoint::new(origin.x + offset, origin.y - offset));
        let (rows, cols) = grid_size(&transcript);
        Self {
            window,
            interrupt,
            input,
            transcript,
            direct_input,
            screen: TerminalScreen::new(rows, cols),
            id: Some(id),
        }
    }

    fn set_direct_input(&mut self, enabled: bool) {
        self.transcript.set_direct_input(enabled);
        self.screen.refresh(&self.transcript, enabled);
        self.input.setPlaceholderString(Some(&NSString::from_str(if enabled {
            "Type in the terminal to send keys"
        } else {
            TERMINAL_LINE_HINT
        })));
        if enabled {
            self.window.makeFirstResponder(Some(&self.transcript));
            self.input.setEnabled(false);
        } else {
            self.input.setEnabled(true);
            self.window.makeFirstResponder(Some(&self.input));
        }
    }

    fn append(&mut self, bytes: &[u8]) -> String {
        self.screen.process(bytes, &self.transcript)
    }

    fn end(&mut self, message: &str) {
        self.id = None;
        self.transcript.set_direct_input(false);
        self.screen.finish(&self.transcript, message);
        self.direct_input.setState(NSControlStateValueOff);
        self.direct_input.setEnabled(false);
        self.input.setEnabled(false);
        self.interrupt.setEnabled(false);
    }
}

fn copy_preview(mtm: MainThreadMarker, preview: &NSScrollView, label: &str, text: &str) -> Retained<NSView> {
    let size = preview.frame().size;
    let panel = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., size.width, size.height + 28.));
    panel.addSubview(preview);
    let copy = CopyButton::new(
        mtm, label, text.to_owned(), rect(size.width - COPY_WIDTH, size.height + 5., COPY_WIDTH, COPY_HEIGHT),
    );
    panel.addSubview(&copy);
    panel
}

fn terminal_preview(
    mtm: MainThreadMarker,
    details: &str,
    command: Option<&str>,
    width: f64,
    height: f64,
) -> Retained<NSScrollView> {
    rendered_preview(mtm, crate::transcript::popup_terminal(details, command), width, height)
}

fn markdown_preview(
    mtm: MainThreadMarker,
    source: &str,
    web_links: bool,
    width: f64,
    height: f64,
) -> Retained<NSScrollView> {
    rendered_preview(mtm, crate::transcript::popup_markdown(source, web_links), width, height)
}

fn rendered_preview(
    mtm: MainThreadMarker,
    rendered: crate::transcript::Rendered,
    width: f64,
    height: f64,
) -> Retained<NSScrollView> {
    let scroll = scroll_preview(mtm, "", width, height, &NSFont::systemFontOfSize(13.));
    style_preview(&scroll, rendered);
    scroll
}

fn fitted_markdown_preview(
    mtm: MainThreadMarker,
    source: &str,
    width: f64,
    max_height: f64,
    accessibility_label: &str,
) -> Retained<NSScrollView> {
    let preview = markdown_preview(mtm, source, false, width, max_height);
    preview.setDrawsBackground(false);
    preview.setAutohidesScrollers(true);
    let body = preview.documentView()
        .and_then(|view| view.downcast::<NSTextView>().ok())
        .expect("Markdown preview uses a text view");
    body.setAccessibilityLabel(Some(&NSString::from_str(accessibility_label)));
    body.setDrawsBackground(false);
    // The shared renderer leaves paragraph breaks between blocks. Drop the
    // trailing breaks so a one-line description needs only one line of space.
    if let Some(storage) = unsafe { body.textStorage() } {
        let contents = body.string().to_string();
        let end = contents.trim_end_matches('\n').encode_utf16().count();
        if end < storage.length() {
            storage.deleteCharactersInRange(NSRange::new(end, storage.length() - end));
        }
    }
    if let (Some(layout), Some(container)) = unsafe { (body.layoutManager(), body.textContainer()) } {
        layout.ensureLayoutForTextContainer(&container);
        let height = layout.usedRectForTextContainer(&container).size.height;
        preview.setFrameSize(NSSize::new(width, (height.ceil() + 12.).clamp(30., max_height)));
    }
    preview
}

fn style_preview(scroll: &NSScrollView, rendered: crate::transcript::Rendered) {
    if let Some(preview) = scroll.documentView().and_then(|view| view.downcast::<NSTextView>().ok()) {
        // NSTextBlock requires TextKit 1, as in the transcript.
        let _ = unsafe { preview.layoutManager() };
        preview.setAutomaticLinkDetectionEnabled(false);
        if let Some(storage) = unsafe { preview.textStorage() } {
            storage.setAttributedString(&style_rendered(
                rendered,
                scroll.mtm(),
                scroll.frame().size.width,
            ));
        }
    }
}

fn dialog_details(mtm: MainThreadMarker, details: &str) -> Retained<NSScrollView> {
    scroll_preview(mtm, details, 449., 185., &NSFont::systemFontOfSize(13.))
}

fn scroll_preview(
    mtm: MainThreadMarker,
    details: &str,
    width: f64,
    height: f64,
    font: &NSFont,
) -> Retained<NSScrollView> {
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0., 0., width, height));
    scroll.setHasVerticalScroller(true);
    let preview =
        NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(0., 0., width - 4., height));
    preview.setEditable(false);
    preview.setVerticallyResizable(true);
    preview.setFont(Some(font));
    preview.setTextContainerInset(NSSize::new(6., 6.));
    if let Some(container) = unsafe { preview.textContainer() } {
        container.setWidthTracksTextView(true);
    }
    preview.setString(&NSString::from_str(details));
    scroll.setDocumentView(Some(&preview));
    scroll
}

fn question_alert(
    mtm: MainThreadMarker,
    question: &Question,
) -> (
    Retained<NSAlert>,
    Option<Retained<NSTextField>>,
    Option<Retained<NSPopUpButton>>,
) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&question.title));
    alert.addButtonWithTitle(&NSString::from_str("Answer"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let has_menu = !question.options.is_empty();
    let can_type = !has_menu || question.other;
    let height = if has_menu && can_type { 68. } else { 36. };
    let panel = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 400., height));
    if !question.text.trim().is_empty() {
        let preview = fitted_markdown_preview(mtm, &question.text, 400., 168., "Question");
        preview.setFrameOrigin(NSPoint::new(0., height + 6.));
        panel.setFrameSize(NSSize::new(400., height + 6. + preview.frame().size.height));
        panel.addSubview(&preview);
    }
    let menu = has_menu.then(|| {
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(0., height - 34., 396., 30.),
            false,
        );
        picker.addItemWithTitle(&NSString::from_str("Choose an answer"));
        for (index, (label, description)) in question.options.iter().enumerate() {
            picker.addItemWithTitle(&NSString::from_str(&format!("{} · {label}", index + 1)));
            if let Some(item) = picker.itemAtIndex(index as isize + 1) {
                let prose = crate::transcript::popup_markdown(description, false).text;
                item.setToolTip(Some(&NSString::from_str(prose.trim_end())));
            }
        }
        panel.addSubview(&picker);
        picker
    });
    let field = can_type.then(|| {
        let frame = rect(4., 2., 391., 27.);
        let field = if question.secret {
            let secure: Retained<NSSecureTextField> =
                unsafe { msg_send![NSSecureTextField::alloc(mtm),initWithFrame:frame] };
            configure_text_input(&secure);
            secure.into_super()
        } else {
            text_input(mtm, frame)
        };
        field.setPlaceholderString(Some(&NSString::from_str(if has_menu {
            "Or type another answer"
        } else {
            "Your answer"
        })));
        panel.addSubview(&field);
        field
    });
    alert.setAccessoryView(Some(&panel));
    if let Some(responder) = field
        .as_deref()
        .map(|field| field as &NSView)
        .or_else(|| menu.as_deref().map(|menu| menu as &NSView))
    {
        alert.window().setInitialFirstResponder(Some(responder));
    }
    (alert, field, menu)
}

fn question_answer(
    question: &Question,
    field: Option<&NSTextField>,
    menu: Option<&NSPopUpButton>,
) -> Option<String> {
    if let Some(answer) = field
        .map(|field| field.stringValue().to_string())
        .filter(|value| !value.trim().is_empty())
    {
        return Some(answer);
    }
    let index = usize::try_from(menu?.indexOfSelectedItem())
        .ok()?
        .checked_sub(1)?;
    question.options.get(index).map(|(label, _)| label.clone())
}

fn prompt(mtm: MainThreadMarker, title: &str, initial: &str) -> Option<String> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    let field = text_input(mtm, rect(0., 0., 280., 24.));
    field.setStringValue(&NSString::from_str(initial));
    alert.setAccessoryView(Some(&field));
    alert.addButtonWithTitle(&NSString::from_str("Save"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    (alert.runModal() == NSAlertFirstButtonReturn).then(|| field.stringValue().to_string())
}

fn confirm_delete(mtm: MainThreadMarker, title: &str) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str("Permanently delete this chat?"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "Codex will delete “{title}” and its descendant chats."
    )));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Delete Chat"));
    alert.runModal() == NSAlertSecondButtonReturn
}

fn confirm_writer_handoff(mtm: MainThreadMarker, title: &str) -> bool {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Take over write access?"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "Kraken will reopen “{title}” here. The other instance can stop this chat’s current turn and restart its App Server once it confirms its other Codex work is idle and its queues are empty."
    )));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert.addButtonWithTitle(&NSString::from_str("Take Over"));
    alert.runModal() == NSAlertSecondButtonReturn
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn configure_text_input(field: &NSTextField) {
    field.setBezeled(true);
    field.setBezelStyle(NSTextFieldBezelStyle::RoundedBezel);
    field.setUsesSingleLineMode(true);
}

fn text_input(mtm: MainThreadMarker, frame: NSRect) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), frame);
    configure_text_input(&field);
    field
}

fn label(
    mtm: MainThreadMarker,
    text: &str,
    position: NSRect,
    view: &NSView,
) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    field.setFrame(position);
    view.addSubview(&field);
    field
}

fn button(
    mtm: MainThreadMarker,
    title: &str,
    position: NSRect,
    controller: &Controller,
    method: Sel,
    view: &NSView,
) -> Retained<NSButton> {
    // Each target selector is implemented on Controller above.
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(controller),
            Some(method),
            mtm,
        )
    };
    button.setFrame(position);
    view.addSubview(&button);
    button
}

fn popup(
    mtm: MainThreadMarker,
    titles: &[&str],
    position: NSRect,
    controller: &Controller,
    method: Sel,
    view: &NSView,
) -> Retained<NSPopUpButton> {
    let popup = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), position, false);
    for title in titles {
        popup.addItemWithTitle(&NSString::from_str(title));
    }
    // Controller implements each target-action selector used below.
    unsafe {
        popup.setTarget(Some(controller));
        popup.setAction(Some(method));
    }
    popup.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin);
    view.addSubview(&popup);
    popup
}

/// A borderless pull-down shown as an SF Symbol and a small arrow. Item 0 is
/// the icon title item, so the choices keep the indexes 1… that the plain
/// popups used.
fn icon_menu(
    mtm: MainThreadMarker,
    image: &str,
    tip: &str,
    titles: &[&str],
    position: NSRect,
    controller: &Controller,
    method: Sel,
    view: &NSView,
) -> Retained<NSPopUpButton> {
    let menu = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), position, true);
    menu.addItemWithTitle(&NSString::from_str(""));
    for title in titles {
        menu.addItemWithTitle(&NSString::from_str(title));
    }
    let description = NSString::from_str(tip);
    if let (Some(item), Some(icon)) = (
        menu.itemAtIndex(0),
        NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(image),
            Some(&description),
        ),
    ) {
        item.setImage(Some(&icon));
    }
    // Controller implements each target-action selector used with this.
    unsafe {
        menu.setTarget(Some(controller));
        menu.setAction(Some(method));
    }
    menu.setBordered(false);
    menu.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    menu.setToolTip(Some(&description));
    menu.setAccessibilityLabel(Some(&description));
    view.addSubview(&menu);
    menu
}

fn semibold(size: f64) -> Retained<NSFont> {
    // AppKit exports the system font weight as a constant.
    NSFont::systemFontOfSize_weight(size, unsafe { NSFontWeightSemibold })
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct SidebarBackground;

    impl SidebarBackground {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let (top, bottom) = if dark_appearance(&self.effectiveAppearance()) {
                (0x1e2237, 0x2b1b38)
            } else {
                (0xebeff9, 0xf3edf8)
            };
            if let Some(gradient) = NSGradient::initWithStartingColor_endingColor(
                NSGradient::alloc(),
                &rgb(top),
                &rgb(bottom),
            ) {
                gradient.drawInRect_angle(self.bounds(), -90.);
            }
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn appearance_changed(&self) {
            unsafe { let _: () = msg_send![super(self), viewDidChangeEffectiveAppearance]; }
            self.setNeedsDisplay(true);
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<Option<ContextUsage>>]
    struct ContextRing;

    impl ContextRing {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let percent = self.ivars().get().map_or(0, ContextUsage::percent_used);
            draw_ring(percent, &NSColor::systemTealColor(), &NSColor::tertiaryLabelColor());
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<Option<u8>>]
    struct QuotaRing;

    impl QuotaRing {
        /// Fills with the share of the plan left, purple while there is room,
        /// orange under a quarter and red under a tenth.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let left = self.ivars().get().unwrap_or(0);
            let dark = dark_appearance(&self.effectiveAppearance());
            let color = match (left, dark) {
                (0..=10, false) => 0xa93b4a,
                (0..=10, true) => 0xf38389,
                (11..=25, false) => 0x915418,
                (11..=25, true) => 0xf39b53,
                (_, false) => 0x7544aa,
                (_, true) => 0xc79be9,
            };
            let track = if dark { 0x8a739d } else { 0x8d759f };
            draw_ring(left, &rgb(color), &rgb(track));
        }
    }
);

/// Draws a 30-point ring with a clockwise arc from the top for `percent`.
fn draw_ring(percent: u8, color: &NSColor, track_color: &NSColor) {
    let center = NSPoint::new(15., 15.);
    let radius = 13.;
    let track = NSBezierPath::bezierPathWithOvalInRect(rect(2., 2., 26., 26.));
    track.setLineWidth(1.75);
    track_color.setStroke();
    track.stroke();
    if percent == 0 {
        return;
    }
    color.setStroke();
    if percent >= 100 {
        track.stroke();
    } else {
        let arc = NSBezierPath::bezierPath();
        arc.setLineWidth(2.);
        arc.setLineCapStyle(NSLineCapStyle::Round);
        arc.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle_clockwise(
            center, radius, 90., 90. - f64::from(percent) * 3.6, true,
        );
        arc.stroke();
    }
}

struct ContextMeter {
    ring: Retained<ContextRing>,
    percent: Retained<NSTextField>,
    button: Retained<NSButton>,
    popover: Retained<NSPopover>,
    occupancy: Retained<NSTextField>,
    usage: Retained<NSTextField>,
    cache: Retained<NSTextField>,
    turn: Retained<NSTextField>,
    turn_cache: Retained<NSTextField>,
    last_request: Cell<Option<TokenCounts>>,
    last_turn: Cell<Option<TokenCounts>>,
}

impl ContextMeter {
    const NO_CONTEXT: &str = "Context window usage unavailable";
    const NO_REQUEST: &str = "No request counts reported";
    const NO_TURN: &str = "No verified turn counts";

    fn new(mtm: MainThreadMarker, parent: &NSView, controller: &Controller) -> Self {
        // The ring and label use local AppKit coordinates with the origin at bottom left.
        let ring: Retained<ContextRing> = unsafe {
            msg_send![super(ContextRing::alloc(mtm).set_ivars(Cell::new(None))),
                initWithFrame: rect(285., 32., 30., 30.)]
        };
        let percent = label(mtm, "–", rect(0., 8., 30., 13.), &ring);
        percent.setAlignment(NSTextAlignment::Center);
        percent.setFont(Some(&semibold(8.5)));
        percent.setTextColor(Some(&NSColor::secondaryLabelColor()));
        percent.setAccessibilityElement(false);
        let button = button(mtm, "", ring.bounds(), controller, sel!(showContextUsage:), &ring);
        button.setBordered(false);
        button.setTransparent(true);
        button.setAccessibilityLabel(Some(&NSString::from_str("Context usage")));
        button.setToolTip(Some(&NSString::from_str("Show context usage")));
        parent.addSubview(&ring);

        let popover = NSPopover::new(mtm);
        let content = NSViewController::new(mtm);
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 312., 204.));
        let heading = label(mtm, "Context usage", rect(16., 173., 280., 22.), &view);
        heading.setFont(Some(&semibold(15.)));
        let occupancy = label(mtm, Self::NO_CONTEXT, rect(16., 152., 280., 17.), &view);
        occupancy.setTextColor(Some(&NSColor::secondaryLabelColor()));
        panel(mtm, rect(16., 143., 280., 1.), &NSColor::separatorColor(), 0., &view);
        let recent = label(mtm, "Latest model request", rect(16., 119., 280., 17.), &view);
        recent.setFont(Some(&semibold(12.)));
        let usage = label(mtm, Self::NO_REQUEST, rect(16., 100., 280., 17.), &view);
        let cache = label(mtm, "", rect(16., 82., 280., 17.), &view);
        cache.setTextColor(Some(&NSColor::secondaryLabelColor()));
        panel(mtm, rect(16., 72., 280., 1.), &NSColor::separatorColor(), 0., &view);
        let completed = label(mtm, "Latest completed turn", rect(16., 48., 280., 17.), &view);
        completed.setFont(Some(&semibold(12.)));
        let turn = label(mtm, Self::NO_TURN, rect(16., 29., 280., 17.), &view);
        let turn_cache = label(mtm, "", rect(16., 11., 280., 17.), &view);
        turn_cache.setTextColor(Some(&NSColor::secondaryLabelColor()));
        content.setView(&view);
        popover.setContentViewController(Some(&content));
        popover.setContentSize(view.frame().size);
        popover.setBehavior(NSPopoverBehavior::Transient);
        Self {
            ring,
            percent,
            button,
            popover,
            occupancy,
            usage,
            cache,
            turn,
            turn_cache,
            last_request: Cell::new(None),
            last_turn: Cell::new(None),
        }
    }

    fn update(&self, context: Option<ContextUsage>, request: Option<TokenCounts>, turn: Option<TokenCounts>) {
        let context_changed = self.ring.ivars().replace(context) != context;
        let request_changed = self.last_request.replace(request) != request;
        let turn_changed = self.last_turn.replace(turn) != turn;
        if !context_changed && !request_changed && !turn_changed {
            return;
        }
        if context_changed {
            let percent = context.map_or_else(|| "–".into(), |usage| format!("{}%", usage.percent_used()));
            self.percent.setStringValue(&NSString::from_str(&percent));
            self.ring.setNeedsDisplay(true);
        }
        let occupancy = context.map_or_else(
            || Self::NO_CONTEXT.into(),
            |usage| {
                format!(
                    "{} of {} tokens used ({}%)",
                    token_count(usage.tokens),
                    token_count(usage.capacity),
                    usage.percent_used(),
                )
            },
        );
        self.occupancy.setStringValue(&NSString::from_str(&occupancy));
        Self::show_counts(&self.usage, &self.cache, request, Self::NO_REQUEST);
        Self::show_counts(&self.turn, &self.turn_cache, turn, Self::NO_TURN);
        let hint = NSString::from_str(&format!("{occupancy}. Click for request and turn usage."));
        self.button.setToolTip(Some(&hint));
        self.button.setAccessibilityLabel(Some(&NSString::from_str(&format!("Context usage. {occupancy}"))));
    }

    fn show_counts(usage_label: &NSTextField, cache_label: &NSTextField, counts: Option<TokenCounts>, empty: &str) {
        let usage = counts.map_or_else(|| empty.into(), |counts| {
            format!("Input {} · Output {}", token_count(counts.input), token_count(counts.output))
        });
        let cache = counts.map_or_else(String::new, |counts| counts.cache_percent().map_or_else(
            || format!("Cached input {}", token_count(counts.cached_input)),
            |percent| format!("Cached input {} ({percent}%)", token_count(counts.cached_input)),
        ));
        usage_label.setStringValue(&NSString::from_str(&usage));
        cache_label.setStringValue(&NSString::from_str(&cache));
    }
}

fn token_count(count: u64) -> String {
    NSNumberFormatter::localizedStringFromNumber_numberStyle(
        &NSNumber::new_u64(count),
        NSNumberFormatterStyle::DecimalStyle,
    ).to_string()
}

struct TitleSuggestionView {
    view: Retained<NSView>,
    title: Retained<NSTextField>,
    accept: Retained<NSButton>,
}

impl TitleSuggestionView {
    fn new(mtm: MainThreadMarker, controller: &Controller, chat: &NSView) -> Self {
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let right = NSAutoresizingMaskOptions::ViewMinXMargin;
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(273., 433., 757., 42.));
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin | width);
        let fill = panel(
            mtm,
            view.bounds(),
            &NSColor::controlBackgroundColor(),
            8.,
            &view,
        );
        fill.setBorderWidth(1.);
        fill.setBorderColor(&NSColor::separatorColor());
        fill.setAutoresizingMask(width);
        let heading = label(mtm, "Suggested title", rect(13., 24., 250., 14.), &view);
        heading.setFont(Some(&NSFont::systemFontOfSize(11.)));
        heading.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let title = label(mtm, "", rect(13., 5., 555., 18.), &view);
        title.setFont(Some(&semibold(13.)));
        title.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        title.setAutoresizingMask(width);
        let accept = button(
            mtm,
            "Use Title",
            rect(574., 7., 85., 28.),
            controller,
            sel!(acceptSuggestedTitle:),
            &view,
        );
        accept.setAutoresizingMask(right);
        let dismiss = button(
            mtm,
            "Dismiss",
            rect(660., 7., 84., 28.),
            controller,
            sel!(dismissSuggestedTitle:),
            &view,
        );
        dismiss.setAutoresizingMask(right);
        view.setHidden(true);
        chat.addSubview(&view);
        Self {
            view,
            title,
            accept,
        }
    }

    fn update(
        &self,
        transcript: &NSScrollView,
        goal_banner: &NSView,
        suggestion: Option<&TitleSuggestion>,
        ready: bool,
    ) {
        let visible = suggestion.is_some();
        if self.view.isHidden() == visible {
            let delta = if visible { -TITLE_BANNER_HEIGHT } else { TITLE_BANNER_HEIGHT };
            let mut transcript_frame = transcript.frame();
            transcript_frame.size.height += delta;
            transcript.setFrame(transcript_frame);
            let mut goal_frame = goal_banner.frame();
            goal_frame.origin.y += delta;
            goal_banner.setFrame(goal_frame);
            self.view.setHidden(!visible);
        }
        self.accept.setEnabled(ready);
        if let Some(suggestion) = suggestion {
            let title = NSString::from_str(&suggestion.title);
            self.title.setStringValue(&title);
            self.title.setToolTip(Some(&title));
        }
    }
}

struct GoalBanner {
    view: Retained<NSView>,
    objective: Retained<NSTextField>,
    objective_source: RefCell<String>,
    progress: Retained<NSTextField>,
    toggle: Retained<NSButton>,
}

impl GoalBanner {
    fn new(mtm: MainThreadMarker, controller: &Controller, chat: &NSView) -> Self {
        let width = NSAutoresizingMaskOptions::ViewWidthSizable;
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(273., 426., 757., 54.));
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinYMargin | width);
        let fill = panel(
            mtm,
            view.bounds(),
            &NSColor::controlBackgroundColor(),
            8.,
            &view,
        );
        fill.setBorderWidth(1.);
        fill.setBorderColor(&NSColor::separatorColor());
        fill.setAutoresizingMask(width);
        let objective = label(mtm, "", rect(13., 28., 606., 18.), &view);
        objective.setFont(Some(&semibold(13.)));
        objective.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        objective.setAutoresizingMask(width);
        let progress = label(mtm, "", rect(13., 9., 606., 16.), &view);
        progress.setTextColor(Some(&NSColor::secondaryLabelColor()));
        progress.setAutoresizingMask(width);
        let toggle = button(
            mtm,
            "Pause Goal",
            rect(629., 13., 116., 28.),
            controller,
            sel!(toggleGoal:),
            &view,
        );
        toggle.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        view.setHidden(true);
        chat.addSubview(&view);
        Self {
            view,
            objective,
            objective_source: RefCell::default(),
            progress,
            toggle,
        }
    }

    fn update(&self, transcript: &NSScrollView, goal: Option<&Goal>, ready: bool) {
        let visible = goal.is_some();
        if self.view.isHidden() == visible {
            let mut frame = transcript.frame();
            frame.size.height += if visible {
                -GOAL_BANNER_HEIGHT
            } else {
                GOAL_BANNER_HEIGHT
            };
            transcript.setFrame(frame);
            self.view.setHidden(!visible);
        }
        let Some(goal) = goal else {
            return;
        };
        let status = match goal.status.as_str() {
            "active" => "Active",
            "paused" => "Paused",
            "complete" => "Complete",
            "blocked" => "Blocked",
            "budgetLimited" => "Token budget reached",
            "usageLimited" => "Usage limit reached",
            status => status,
        };
        let mut previous_objective = self.objective_source.borrow_mut();
        if *previous_objective != goal.objective {
            previous_objective.clone_from(&goal.objective);
            let prose = crate::transcript::popup_markdown(&goal.objective, false).text;
            let summary = prose
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("");
            self.objective.setStringValue(&NSString::from_str(summary));
            self.objective.setToolTip(Some(&NSString::from_str(prose.trim_end())));
        }
        let tokens = match goal.budget {
            Some(budget) => format!("{} / {budget} tokens", goal.tokens),
            None => format!("{} tokens", goal.tokens),
        };
        let progress = NSString::from_str(&format!("Goal · {status} · {tokens}"));
        if self.progress.stringValue() != progress {
            self.progress.setStringValue(&progress);
        }
        let toggle = matches!(goal.status.as_str(), "active" | "paused");
        self.toggle.setHidden(!toggle);
        self.toggle.setEnabled(toggle && ready);
        self.toggle
            .setTitle(&NSString::from_str(if goal.status == "paused" {
                "Resume Goal"
            } else {
                "Pause Goal"
            }));
    }
}

/// A theme color. The base values are written in green; Kraken recolors them
/// purple. Brightness and saturation are kept, so light text stays light on
/// dark fills.
fn brand(hex: u32) -> Retained<NSColor> {
    let color = rgb(hex);
    let (mut hue, mut saturation, mut brightness, mut alpha) = (0., 0., 0., 0.);
    unsafe {
        color.getHue_saturation_brightness_alpha(
            &mut hue,
            &mut saturation,
            &mut brightness,
            &mut alpha,
        );
    }
    NSColor::colorWithHue_saturation_brightness_alpha(0.76, saturation, brightness, alpha)
}

fn rgb(hex: u32) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from((hex >> 16) & 255) / 255.,
        f64::from((hex >> 8) & 255) / 255.,
        f64::from(hex & 255) / 255.,
        1.,
    )
}

fn dark_appearance(appearance: &NSAppearance) -> bool {
    let (aqua, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
    let supported = objc2_foundation::NSArray::from_slice(&[aqua, dark]);
    appearance.bestMatchFromAppearancesWithNames(&supported).as_deref() == Some(dark)
}

/// A native dynamic color, resolved by AppKit after appearance changes.
fn appearance_color(light: u32, dark: u32) -> Retained<NSColor> {
    dynamic_appearance_color(rgb(light), rgb(dark))
}

fn chat_background_color() -> Retained<NSColor> {
    dynamic_appearance_color(NSColor::textBackgroundColor(), rgb(0x181818))
}

fn dynamic_appearance_color(light: Retained<NSColor>, dark: Retained<NSColor>) -> Retained<NSColor> {
    let provider = block2::RcBlock::new(move |appearance: std::ptr::NonNull<NSAppearance>| {
        // AppKit supplies its effective appearance as a valid object to this block.
        let color = if dark_appearance(unsafe { appearance.as_ref() }) { &dark } else { &light };
        std::ptr::NonNull::new(Retained::autorelease_ptr(color.clone())).expect("retained color")
    });
    // The copied block retains both colors and returns an autoreleased AppKit color.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

fn panel(
    mtm: MainThreadMarker,
    frame: NSRect,
    color: &NSColor,
    radius: f64,
    parent: &NSView,
) -> Retained<NSBox> {
    let panel = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    panel.setBoxType(NSBoxType::Custom);
    panel.setBorderWidth(0.);
    panel.setCornerRadius(radius);
    panel.setFillColor(color);
    parent.addSubview(&panel);
    panel
}

fn symbol(button: &NSButton, name: &str, description: &str, position: NSCellImagePosition) {
    let description = NSString::from_str(description);
    if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&description),
    ) {
        button.setImage(Some(&image));
        button.setImagePosition(position);
    }
    button.setToolTip(Some(&description));
    button.setAccessibilityLabel(Some(&description));
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct SidebarDocument;

    impl SidebarDocument {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }
    }
);

/// One provider's quota in the sidebar: a ring that fills with the share
/// left, the provider's logo inside it, and the percentage beside it.
struct QuotaTile {
    provider: QuotaProvider,
    ring: Retained<QuotaRing>,
    percent: Retained<NSTextField>,
    name: Retained<NSTextField>,
    button: Retained<NSButton>,
}

impl QuotaTile {
    const WIDTH: f64 = 106.;

    fn new(
        mtm: MainThreadMarker,
        provider: QuotaProvider,
        sidebar: &NSView,
        controller: &Controller,
    ) -> Self {
        let ring: Retained<QuotaRing> = unsafe {
            msg_send![super(QuotaRing::alloc(mtm).set_ivars(Cell::new(None))),
                initWithFrame: rect(0., 0., 30., 30.)]
        };
        sidebar.addSubview(&ring);
        if let Some((image, size)) = provider_logo(provider) {
            let inset = (ring.bounds().size.width - size) / 2.;
            let logo =
                NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(inset, inset, size, size));
            logo.setImage(Some(&image));
            if image.isTemplate() {
                logo.setContentTintColor(Some(&rgb(0xd97757)));
            }
            logo.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            ring.addSubview(&logo);
        }
        let percent = label(mtm, "–", rect(0., 0., 64., 16.), sidebar);
        percent.setFont(Some(&semibold(12.)));
        percent.setTextColor(Some(&NSColor::labelColor()));
        let name = label(mtm, provider.name(), rect(0., 0., 64., 14.), sidebar);
        name.setFont(Some(&NSFont::systemFontOfSize(11.)));
        name.setTextColor(Some(&NSColor::secondaryLabelColor()));
        name.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        // A borderless, untitled button over the tile takes the click; its
        // tag tells showQuota: which tile to anchor the popover to.
        let button = button(mtm, "", rect(0., 0., Self::WIDTH, 38.), controller, sel!(showQuota:), sidebar);
        button.setBordered(false);
        button.setTransparent(true);
        button.setTag(provider as isize);
        button.setAccessibilityLabel(Some(&NSString::from_str(&format!("{} quota", provider.name()))));
        for view in [&*ring as &NSView, &percent, &name, &button] {
            view.setAutoresizingMask(NSAutoresizingMaskOptions::empty());
        }
        Self { provider, ring, percent, name, button }
    }

    /// Puts the tile's left edge at `x` in the sidebar's bottom quota row.
    fn place(&self, x: f64) {
        self.ring.setFrame(rect(x + 4., 32., 30., 30.));
        self.percent.setFrame(rect(x + 40., 46., 64., 16.));
        self.name.setFrame(rect(x + 40., 31., 64., 14.));
        self.button.setFrame(rect(x, 28., Self::WIDTH, 38.));
    }

    fn set_hidden(&self, hidden: bool) {
        for view in [&*self.ring as &NSView, &self.percent, &self.name, &self.button] {
            view.setHidden(hidden);
        }
    }

    fn show(&self, left: Option<u8>, tip: &str) {
        self.percent.setStringValue(&NSString::from_str(
            &left.map_or_else(|| "–".into(), |left| format!("{left}% left")),
        ));
        if self.ring.ivars().replace(left) != left {
            self.ring.setNeedsDisplay(true);
        }
        let tip = NSString::from_str(tip);
        self.button.setToolTip(Some(&tip));
        self.ring.setToolTip(Some(&tip));
    }
}

/// Use the system symbols without bundling third-party marks.
fn provider_logo(provider: QuotaProvider) -> Option<(Retained<NSImage>, f64)> {
    let fallback = match provider {
        QuotaProvider::Claude => "sparkle",
        QuotaProvider::Codex => "terminal",
    };
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(fallback),
        Some(&NSString::from_str(provider.name())),
    )
    .map(|image| (image, 16.))
}

/// Plan quota is account-wide, so it lives at the bottom of the sidebar with
/// a ring per provider, like the composer's context meter.
struct QuotaViews {
    tiles: [QuotaTile; 2],
    provider: QuotaProvider,
    popover: Retained<NSPopover>,
    heading: Retained<NSTextField>,
    details: Retained<NSTextView>,
    refresh: Retained<NSButton>,
}

impl QuotaViews {
    fn new(mtm: MainThreadMarker, sidebar: &NSView, controller: &Controller) -> Self {
        let tiles = [QuotaProvider::Claude, QuotaProvider::Codex]
            .map(|provider| QuotaTile::new(mtm, provider, sidebar, controller));
        for (index, tile) in tiles.iter().enumerate() {
            tile.place(14. + index as f64 * QuotaTile::WIDTH);
        }

        let popover = NSPopover::new(mtm);
        let content = NSViewController::new(mtm);
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 370., 250.));
        let heading = label(
            mtm,
            "",
            rect(17., 213., 214., 24.),
            &view,
        );
        heading.setFont(Some(&NSFont::boldSystemFontOfSize(15.)));
        let refresh = button(
            mtm,
            "Refresh",
            rect(270., 210., 85., 29.),
            controller,
            sel!(refreshQuota:),
            &view,
        );
        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(15., 12., 340., 191.));
        scroll.setHasVerticalScroller(true);
        let details = NSTextView::initWithFrame(NSTextView::alloc(mtm), rect(0., 0., 336., 191.));
        details.setEditable(false);
        details.setVerticallyResizable(true);
        details.setFont(Some(&NSFont::systemFontOfSize(13.)));
        details.setTextContainerInset(NSSize::new(4., 5.));
        if let Some(container) = unsafe { details.textContainer() } {
            container.setWidthTracksTextView(true);
        }
        scroll.setDocumentView(Some(&details));
        view.addSubview(&scroll);
        content.setView(&view);
        popover.setContentViewController(Some(&content));
        popover.setContentSize(view.frame().size);
        popover.setBehavior(NSPopoverBehavior::Transient);
        Self {
            tiles,
            provider: QuotaProvider::Claude,
            popover,
            heading,
            details,
            refresh,
        }
    }
}

fn reset_time(window: QuotaWindow) -> Option<String> {
    let date = NSDate::dateWithTimeIntervalSince1970(window.resets_at? as f64);
    Some(
        NSDateFormatter::localizedStringFromDate_dateStyle_timeStyle(
            &date,
            NSDateFormatterStyle::MediumStyle,
            NSDateFormatterStyle::ShortStyle,
        )
        .to_string(),
    )
}

fn quota_line(fallback: &str, window: QuotaWindow) -> String {
    let label = match window.minutes {
        Some(minutes) if minutes % 1440 == 0 => format!("{}d window", minutes / 1440),
        Some(minutes) if minutes % 60 == 0 => format!("{}h window", minutes / 60),
        Some(minutes) => format!("{minutes}m window"),
        None => format!("{fallback} window"),
    };
    let mut line = format!("{label} · {}% left", 100 - window.used_percent);
    if let Some(time) = reset_time(window) {
        line.push_str(&format!(" · Resets {time}"));
    }
    line
}

fn capture_maximized(window: &NSWindow, path: &Path) -> bool {
    let (Some(screen), Some(content)) = (window.screen(), window.contentView()) else {
        return false;
    };
    let frame = window.frame();
    let visible = screen.visibleFrame();
    let style = window.styleMask();
    if frame != visible
        || !style.contains(NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable)
        || style.contains(NSWindowStyleMask::FullScreen)
    {
        eprintln!(
            "Expected a maximized desktop window: frame {frame:?}, work area {visible:?}, style {style:?}"
        );
        return false;
    }
    if std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").is_ok_and(|mode| mode.starts_with("sidebar-wide")) {
        let split = content
            .subviews()
            .iter()
            .find_map(|view| view.downcast::<SidebarSplit>().ok())
            .expect("workspace split view");
        split.drag_for_snapshot(window);
    }
    eprintln!(
        "Verified maximized desktop window: frame {frame:?}, work area {visible:?}, style {style:?}"
    );
    // The content view's AppKit-owned parent includes the title bar.
    let view = unsafe { content.superview() }.unwrap_or(content);
    capture_view(&view, path)
}

fn capture(window: &NSWindow, path: &Path) -> bool {
    window.contentView().is_some_and(|view| capture_view(&view, path))
}

fn hosted_wakeup_details_fixture() -> bool {
    cfg!(debug_assertions)
        && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref()
            == Ok("hosted-scheduled-wakeup-details")
}

fn owner_reconnect_fixture(state: &State) -> bool {
    cfg!(debug_assertions) && state.demo && state.snapshot.is_some()
        && state.engine.as_ref().and_then(Engine::owner_workspace).is_some()
        && matches!(std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref(),
            Ok("owner-reconnect" | "owner-reconnect-approve"))
}

fn offline_composer_fixture(state: &State) -> bool {
    cfg!(debug_assertions) && state.demo && state.snapshot.is_some()
        && state.engine.as_ref().and_then(Engine::owner_workspace).is_some()
        && matches!(std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref(),
            Ok("owner-offline-composer" | "paired-disconnect" | "paired-reconnect"))
}

fn paired_terminal_fixture(state: &State) -> bool {
    cfg!(debug_assertions) && state.demo && state.snapshot.is_some()
        && state.projects.remote_host().is_some()
        && matches!(std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref(),
            Ok("paired-terminal" | "paired-terminal-quit"))
}

fn local_ollama_snapshot_waiting(state: &mut State) -> bool {
    if !cfg!(debug_assertions) || !state.demo || state.snapshot.is_none() {
        return false;
    }
    let mode = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").unwrap_or_default();
    if !matches!(mode.as_str(), "ollama-new" | "ollama-resume" | "ollama-refused" | "ollama-offline") {
        return false;
    }
    if mode == "ollama-offline" {
        if state.waiting || !state.connected || state.loading_models.is_some()
            || !state.chat.options.model.as_deref().is_some_and(is_local_ollama_model)
        {
            return true;
        }
        assert!(state.chat.thread.is_some());
        assert!(!state.models.iter().any(|model| is_local_ollama_model(&model.id)));
        assert!(state.views.input.isEditable());
        state.views.input.setString(&NSString::from_str("Draft while Ollama is offline."));
        state.submit(Submit::Send);
        assert_eq!(state.views.input.string().to_string(), "Draft while Ollama is offline.");
        assert!(!state.can_send());
        return false;
    }
    if !state.can_send() || state.streaming() || state.loading_models.is_some() {
        return true;
    }
    let model = "ollama/kraken-route-fixture:latest";
    let first = "Reply with exactly one word: Hello.";
    let draft = if mode == "ollama-resume" { "Reply with exactly one word: Again." } else { first };
    if state.views.input.string().to_string() == draft && state.pending_prompt.is_none()
        && state.status_text.borrow().contains("local Ollama route")
    {
        if mode == "ollama-refused" {
            assert!(state.active_thread.is_none());
        }
        return false;
    }
    if state.transcript.entries().any(|entry| entry.role == TranscriptRole::User && entry.text.as_str() == draft) {
        assert!(state.selected_model().is_some_and(|choice| choice.id == model));
        assert!(state.transcript.entries().any(|entry| entry.role == TranscriptRole::Assistant));
        return false;
    }
    if mode == "ollama-resume" {
        if state.active_thread.is_none() || !state.transcript.plain_text().contains(first) {
            return true;
        }
        assert!(state.selected_model().is_some_and(|choice| choice.id == model));
    } else {
        let Some(index) = state.models.iter().position(|choice| choice.id == model) else { return true };
        state.views.models.selectItemAtIndex(index as isize + 1);
        state.save_model_options();
    }
    state.views.input.setString(&NSString::from_str(draft));
    state.submit(Submit::Send);
    true
}

fn provider_handoff_snapshot_waiting(state: &mut State) -> bool {
    if !cfg!(debug_assertions) || !state.demo || state.snapshot.is_none() {
        return false;
    }
    let mode = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").unwrap_or_default();
    if !matches!(mode.as_str(), "hosted-approved" | "hosted-refused" | "local-approved" | "local-refused") {
        return false;
    }
    let local = mode.starts_with("local-");
    let refused = mode.ends_with("-refused");
    let local_prompt = "Reply with exactly one word: Hello.";
    let (source, draft) = if local { ("Review the hosted fixture plan.", local_prompt) }
        else { (local_prompt, "Continue with this reviewed context.") };
    if state.waiting || state.streaming() || state.loading_models.is_some() {
        return true;
    }
    if !refused && !state.showing_live_history() {
        assert!(state.history_transcript().plain_text().contains(source));
        return false;
    }
    if state.status_text.borrow().contains("confirm the reviewed provider change") {
        assert!(refused);
        assert_eq!(state.views.input.string().to_string(), draft);
        assert_ne!(state.uses_local_inference(), local);
        assert!(state.transcript.plain_text().contains(source));
        return false;
    }
    if state.uses_local_inference() == local && state.transcript.plain_text().contains(draft)
        && state.transcript.entries().any(|entry| entry.role == TranscriptRole::Assistant)
    {
        assert!(!refused);
        let Some((_, action)) = state.earlier_history_request(0) else {
            panic!("The continued chat should link the earlier transcript");
        };
        let latest = state.snapshot.as_ref().expect("provider snapshot output").with_extension("latest.png");
        assert!(capture(&state.views.window, &latest));
        state.waiting = state.request(action, "Loading earlier messages…");
        return true;
    }
    if state.uses_local_inference() != local && state.transcript.plain_text().contains(source)
        && state.can_review_handoff()
        && let Some(model) = state.handoff_model().map(|choice| choice.id.clone())
    {
        assert_eq!(is_local_ollama_model(&model), local);
        state.views.input.setString(&NSString::from_str(draft));
        state.prepare_provider_switch(model, "Edited context: preserve the reviewed regression plan.".into());
        state.submit(Submit::Send);
    }
    true
}

fn capture_view(view: &NSView, path: &Path) -> bool {
    view.layoutSubtreeIfNeeded();
    view.displayIfNeeded();
    let bounds = view.bounds();
    let Some(image) = view.bitmapImageRepForCachingDisplayInRect(bounds) else {
        return false;
    };
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &image);
    // The system encoder receives a typed, empty options dictionary.
    let data = unsafe {
        image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    data.is_some_and(|data| {
        data.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true)
    })
}

#[path = "window_copy_fixture.rs"]
mod window_copy_fixture;
#[cfg(debug_assertions)]
#[path = "window_owner_quota_fixture.rs"]
mod window_owner_quota_fixture;
#[cfg(debug_assertions)]
#[path = "window_owner_accounts_fixture.rs"]
mod window_owner_accounts_fixture;
#[path = "window_project_chat_fixture.rs"]
mod window_project_chat_fixture;

fn accounts_menu(mtm: MainThreadMarker, controller: &Controller) -> Retained<NSMenu> {
    let account_menu = NSMenu::new(mtm);
    account_menu.setTitle(&NSString::from_str("Accounts"));
    for (title, action) in [
        ("Codex Account (ChatGPT)…", Some(sel!(accountAction:))),
        ("Restart Codex", Some(sel!(restartCodex:))),
        ("", None),
        ("Sign In to Claude…", Some(sel!(claudeSignIn:))),
        ("Sign Out of Claude…", Some(sel!(claudeSignOut:))),
        ("Claude Account Status", Some(sel!(claudeStatus:))),
    ] {
        let Some(action) = action else {
            account_menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        };
        let item = unsafe {
            account_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(""),
            )
        };
        // Controller implements each account action.
        unsafe { item.setTarget(Some(controller)) };
    }
    account_menu
}

pub(crate) fn show_remote_start_error(message: &str) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.activate();
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Could not open Remote workspace"));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.runModal();
}

/// The app menu bar. Its items target the installation window in front; see `show_installation`.
fn build_main_menu(mtm: MainThreadMarker, app: &NSApplication, controller: &Retained<Controller>) -> Retained<NSMenu> {
    let controller = controller.clone();
    let menu = NSMenu::new(mtm);
    let app_entry = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    unsafe {
        let settings = app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Settings…"),
            Some(sel!(showSettings:)),
            &NSString::from_str(","),
        );
        settings.setTarget(Some(&controller));
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str(&format!("Quit {}", crate::app_name())),
            Some(sel!(terminate:)),
            &NSString::from_str("q"),
        );
    }
    app_entry.setSubmenu(Some(&app_menu));
    menu.addItem(&app_entry);

    let account_entry = NSMenuItem::new(mtm);
    let account_menu = accounts_menu(mtm, &controller);
    account_entry.setSubmenu(Some(&account_menu));
    menu.addItem(&account_entry);

    let agent_entry = NSMenuItem::new(mtm);
    let agent_menu = NSMenu::new(mtm);
    agent_menu.setTitle(&NSString::from_str("Agent"));
    for (title, action) in [
        ("Auto-Approve Tool Requests (YOLO)", sel!(toggleAutoApprove:)),
        ("Screen Tool Output for Prompt Injection", sel!(toggleInjectionGuard:)),
        ("Keep Mac Awake While Working", sel!(toggleKeepAwake:)),
    ] {
        let item = unsafe {
            agent_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(""),
            )
        };
        // Controller implements each toggle.
        unsafe { item.setTarget(Some(&controller)) };
    }
    agent_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let computer_use = unsafe {
        agent_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Computer Use Permissions…"),
            Some(sel!(showComputerUsePermissions:)),
            &NSString::from_str(""),
        )
    };
    unsafe { computer_use.setTarget(Some(&controller)) };
    let notifications = unsafe {
        agent_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Enable Mac Notifications…"),
            Some(sel!(enableMacNotifications:)),
            &NSString::from_str(""),
        )
    };
    unsafe { notifications.setTarget(Some(&controller)) };
    let revoke = unsafe {
        agent_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str(REVOKE_PROJECT_CHAT_APPROVAL),
            Some(sel!(revokeProjectChatApproval:)),
            &NSString::from_str(""),
        )
    };
    unsafe { revoke.setTarget(Some(&controller)) };
    revoke.setHidden(true);
    agent_entry.setSubmenu(Some(&agent_menu));
    menu.addItem(&agent_entry);

    let edit_entry = NSMenuItem::new(mtm);
    let edit_menu = NSMenu::new(mtm);
    edit_menu.setTitle(&NSString::from_str("Edit"));
    for (title, action, shortcut) in [
        ("Undo", sel!(undo:), "z"),
        ("Redo", sel!(redo:), "Z"),
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
    ] {
        unsafe {
            edit_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(shortcut),
            );
        }
    }
    edit_entry.setSubmenu(Some(&edit_menu));
    menu.addItem(&edit_entry);

    let navigate_entry = NSMenuItem::new(mtm);
    let navigate_menu = NSMenu::new(mtm);
    navigate_menu.setTitle(&NSString::from_str("Navigate"));
    for (title, action, shortcut) in [
        ("Go to Command…", sel!(commandMenu:), "k"),
        ("Go to Command…", sel!(commandMenu:), "P"),
        ("New Chat", sel!(newThread:), "n"),
        ("Open Project Folder…", sel!(openFolder:), "o"),
        ("Scheduled", sel!(showScheduled:), ""),
        ("Git Changes", sel!(openGitChanges:), ""),
        ("Draft Follow-up", sel!(draftFollowUp:), ""),
    ] {
        let item = unsafe {
            navigate_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(shortcut),
            )
        };
        // Controller implements the action selector for each command.
        unsafe { item.setTarget(Some(&controller)) };
        item.setAlternate(shortcut == "P");
    }
    navigate_entry.setSubmenu(Some(&navigate_menu));
    menu.addItem(&navigate_entry);

    let window_entry = NSMenuItem::new(mtm);
    let window_menu = NSMenu::new(mtm);
    window_menu.setTitle(&NSString::from_str("Window"));
    unsafe {
        let terminal = window_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("New Terminal"),
            Some(sel!(openProjectTerminal:)),
            &NSString::from_str("T"),
        );
        terminal.setTarget(Some(&controller));
        let close = window_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Close Window"),
            Some(sel!(closeChatOrWindow:)),
            &NSString::from_str("w"),
        );
        close.setTarget(Some(&controller));
    }
    window_menu.addItem(&NSMenuItem::separatorItem(mtm));
    window_entry.setSubmenu(Some(&window_menu));
    menu.addItem(&window_entry);
    app.setMainMenu(Some(&menu));
    app.setWindowsMenu(Some(&window_menu));
    agent_menu
}

pub fn run(
    engine: Engine,
    projects: ProjectBook,
    initial_threads: Vec<String>,
    snapshot: Option<PathBuf>,
    owner_link: Option<kraken::owner_link::Link>,
) {
    open_installation(engine, projects, initial_threads, snapshot, owner_link, None);
}

/// A further installation window opened inside the running app.
struct Secondary {
    frame: NSRect,
    lock: Option<std::fs::File>,
}

/// One installation open in this process: this Mac, or an Remote workspace owner.
struct Installation {
    /// Installation ID and workspace; `None` for this Mac.
    location: Option<(String, PathBuf)>,
    controller: Retained<Controller>,
    _wake: Arc<MainThreadBound<Retained<Controller>>>,
    _lock: Option<std::fs::File>,
}

thread_local! {
    static INSTALLATIONS: RefCell<Vec<Installation>> = const { RefCell::new(Vec::new()) };
}

fn installation_controllers() -> Vec<Retained<Controller>> {
    INSTALLATIONS.with_borrow(|open| open.iter().map(|installation| installation.controller.clone()).collect())
}

/// Builds an installation window. The first one also owns the menu bar and runs the app.
fn open_installation(
    engine: Engine,
    projects: ProjectBook,
    initial_threads: Vec<String>,
    snapshot: Option<PathBuf>,
    owner_link: Option<kraken::owner_link::Link>,
    secondary: Option<Secondary>,
) {
    let primary = secondary.is_none();
    let location = owner_link.as_ref().map(|link| (link.installation_id().to_owned(), projects.current().to_owned()));
    let mtm = MainThreadMarker::new().expect("AppKit entry point must be on the main thread");
    let demo = std::env::var("CODEX_CLIENT_VISUAL_FIXTURE").is_ok_and(|value| value == "1");
    let app = NSApplication::sharedApplication(mtm);
    let fixture_view = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").unwrap_or_default();
    let minimum_snapshot = demo && snapshot.is_some()
        && std::env::var("CODEX_CLIENT_SNAPSHOT_SIZE").as_deref() == Ok("minimum");
    let snapshot_appearance = snapshot.as_ref().and_then(|_| {
        let dark = match std::env::var("CODEX_CLIENT_SNAPSHOT_APPEARANCE").as_deref() {
            Ok("dark") if demo => true,
            Ok("light") if demo => false,
            _ => fixture_view == "sidebar-wide-dark"
                || (demo && fixture_view.starts_with("tool-output-") && fixture_view.ends_with("-dark")),
        };
        let name = unsafe { if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } };
        NSAppearance::appearanceNamed(name)
    });
    if demo && snapshot_appearance.is_some() {
        app.setAppearance(snapshot_appearance.as_deref());
    }
    if engine.owner_workspace().is_none() {
        let _ = engine.send(Action::SetAutoCompactionPercent(auto_compaction_percent()));
    }
    if demo
        && let Some(path) = snapshot.as_deref()
        && let Ok(mode) = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
        && let Some(kind) = mode.strip_prefix("popup-")
    {
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        #[cfg(debug_assertions)]
        if kind == "cloud-inventory" {
            let host = projects.remote_host().expect("managed Remote fixture");
            let link = owner_link.as_ref().expect("managed Remote fixture link");
            window_managed_jobs::capture_inventory(mtm, projects.current(), host, link.socket(), path);
            engine.stop();
            return;
        }
        if kind == "mac-notifications" {
            let alert = notifications_alert(mtm);
            alert.layout();
            let window = alert.window();
            window.orderBack(None);
            assert!(window_copy_fixture::capture_popup_fixture(&window, path));
            engine.stop();
            return;
        }
        if window_project_chat_fixture::capture_fixture(mtm, &engine, projects.current(), kind, path)
            || window_explanation::capture_fixture(mtm, &engine, kind, path)
            || window_copy_fixture::capture_fixture(mtm, kind, path)
        {
            engine.stop();
            return;
        }
    }
    let skills_fixture = std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").ok()
        .filter(|view| demo && snapshot.is_some()
            && matches!(view.as_str(), "codex-skills" | "codex-skill-connections"));
    if primary {
        app.setActivationPolicy(if skills_fixture.is_some() {
            NSApplicationActivationPolicy::Accessory
        } else {
            NSApplicationActivationPolicy::Regular
        });
    }
    let controller: Retained<Controller> = unsafe {
        msg_send![
            super(Controller::alloc(mtm).set_ivars(Ivars(RefCell::new(None)))),
            init
        ]
    };
    if primary {
        app.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    }
    let agent_menu = primary.then(|| build_main_menu(mtm, &app, &controller));

    let size = rect(0., 0., 1060., 690.);
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let window: Retained<NSWindow> = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            size,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setCollectionBehavior(
        window.collectionBehavior() | NSWindowCollectionBehavior::FullScreenPrimary,
    );
    let wide_sidebar_preview = demo && snapshot.is_some() && fixture_view.starts_with("sidebar-wide");
    let snapshot_maximized = demo
        && snapshot.is_some()
        && (fixture_view == "startup-maximized" || wide_sidebar_preview);
    let maximize_on_launch = snapshot.is_none() || snapshot_maximized;
    if snapshot_appearance.is_some() {
        window.setAppearance(snapshot_appearance.as_deref());
    }
    unsafe {
        window.setReleasedWhenClosed(false);
    }
    window.setTitle(&NSString::from_str(crate::app_name()));
    window.setMinSize(NSSize::new(840., 520.));
    let root = NSView::initWithFrame(NSView::alloc(mtm), size);
    window.setContentView(Some(&root));
    let top = NSAutoresizingMaskOptions::ViewMinYMargin;
    let right = NSAutoresizingMaskOptions::ViewMinXMargin;
    let width = NSAutoresizingMaskOptions::ViewWidthSizable;
    let height = NSAutoresizingMaskOptions::ViewHeightSizable;

    let background = panel(mtm, size, &NSColor::textBackgroundColor(), 0., &root);
    background.setAutoresizingMask(width | height);
    let (split, sidebar, workspace_surface) = SidebarSplit::new(mtm, size, snapshot.is_none());
    root.addSubview(&split);
    let chat_surface = NSView::initWithFrame(NSView::alloc(mtm), size);
    chat_surface.setAutoresizingMask(width | height);
    workspace_surface.addSubview(&chat_surface);
    chat_surface.setPostsFrameChangedNotifications(true);
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &controller,
            sel!(composerLayoutChanged:),
            Some(NSViewFrameDidChangeNotification),
            Some(&chat_surface),
        );
    }
    let chat_background = panel(mtm, size, &chat_background_color(), 0., &chat_surface);
    chat_background.setAutoresizingMask(width | height);
    let schedule_pane = SchedulePane::new(mtm, &controller, &workspace_surface);

    let sidebar_background: Retained<SidebarBackground> = unsafe {
        msg_send![SidebarBackground::alloc(mtm), initWithFrame: sidebar.bounds()]
    };
    sidebar_background.setAutoresizingMask(width | height);
    sidebar.addSubview(&sidebar_background);
    let watermark = NSData::with_bytes(include_bytes!("../macos/brand/kraken-sidebar.svg"));
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &watermark) {
        let art = NSImageView::initWithFrame(
            NSImageView::alloc(mtm), rect(0., 96., SIDEBAR_WIDTH, 222.),
        );
        art.setImage(Some(&image));
        art.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        art.setAlphaValue(0.18);
        art.setAccessibilityElement(false);
        art.setAutoresizingMask(width);
        sidebar.addSubview(&art);
    }

    let new_fill = panel(
        mtm,
        rect(20., 632., 159., 28.),
        &appearance_color(0x603c87, 0x5d3a82),
        7.,
        &sidebar,
    );
    new_fill.setAutoresizingMask(top | width);
    let new = button(
        mtm,
        "New Chat",
        rect(17., 629., 165., 34.),
        &controller,
        sel!(newThread:),
        &sidebar,
    );
    new.setAutoresizingMask(top | width);
    new.setBordered(false);
    new.setContentTintColor(Some(&NSColor::whiteColor()));
    symbol(
        &new,
        "square.and.pencil",
        "New Chat",
        NSCellImagePosition::ImageLeading,
    );
    new.setImageHugsTitle(true);
    new.setKeyEquivalent(&NSString::from_str("t"));
    new.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
    let browse = button(
        mtm,
        "Open",
        rect(189., 629., 41., 34.),
        &controller,
        sel!(openFolder:),
        &sidebar,
    );
    browse.setAutoresizingMask(top | right);
    browse.setBordered(false);
    symbol(
        &browse,
        "folder.badge.plus",
        "Open Project Folder",
        NSCellImagePosition::ImageOnly,
    );

    let schedule_highlight = panel(
        mtm,
        rect(20., 596., 208., 28.),
        &appearance_color(0xdfd1ef, 0x503c61),
        7.,
        &sidebar,
    );
    schedule_highlight.setAutoresizingMask(top | width);
    schedule_highlight.setHidden(true);
    let schedule_button = button(
        mtm,
        "Scheduled",
        rect(22., 593., 112., 34.),
        &controller,
        sel!(showScheduled:),
        &sidebar,
    );
    schedule_button.setAutoresizingMask(top);
    schedule_button.setBordered(false);
    schedule_button.setContentTintColor(Some(&NSColor::labelColor()));
    symbol(
        &schedule_button,
        "calendar",
        "Scheduled",
        NSCellImagePosition::ImageLeading,
    );
    schedule_button.setImageHugsTitle(true);

    let projects_label = label(mtm, "Projects", rect(21., 557., 134., 19.), &sidebar);
    projects_label.setFont(Some(&semibold(12.)));
    projects_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    projects_label.setAutoresizingMask(top);
    let project_list = popup(
        mtm,
        &[],
        rect(16., 519., 174., 31.),
        &controller,
        sel!(selectProject:),
        &sidebar,
    );
    project_list.setAccessibilityLabel(Some(&NSString::from_str("Current project")));
    project_list.setAutoresizingMask(top | width);
    let project_actions = popup(
        mtm,
        &[
            "⋯",
            "Rename Project…",
            "Move Up",
            "Move Down",
            "Browse Files…",
            "Manage Codex Skills…",
            "Codex Plugins…",
            "MCP Servers",
            "Connected Apps",
            "Effective Settings",
            "Use a Skill…",
            "Scheduled Tasks…",
            "Managed Policy",
            "Chat Permission Profile…",
            "Edit Workspace Codex Settings…",
            "Remote Workspaces…",
            "Copy Workspace to Installation…",
            "Workspace Jobs…",
            "Edit Workspace File…",
            "Cloud Inventory…",
            "Sync Shared Configuration…",
        ],
        rect(190., 519., 42., 31.),
        &controller,
        sel!(projectAction:),
        &sidebar,
    );
    project_actions.setToolTip(Some(&NSString::from_str("Project Actions")));
    for index in 17..=19 {
        if let Some(item) = project_actions.itemAtIndex(index) {
            item.setHidden(true);
        }
    }
    if projects.remote_host().is_some() {
        project_actions.setAutoenablesItems(false);
        for index in [1, 2, 3, 4, 5, 10, 15] {
            if let Some(item) = project_actions.itemAtIndex(index) {
                item.setEnabled(false);
            }
        }
    }
    project_actions.setAccessibilityLabel(Some(&NSString::from_str("Project Actions")));
    project_actions.setAutoresizingMask(top | right);

    let divider = panel(
        mtm, rect(19., 494., 210., 1.), &appearance_color(0xcec0dc, 0x503e5c), 0., &sidebar,
    );
    divider.setAutoresizingMask(top | width);
    let chat_heading = label(mtm, "Chats", rect(21., 459., 80., 23.), &sidebar);
    chat_heading.setFont(Some(&semibold(16.)));
    chat_heading.setTextColor(Some(&NSColor::labelColor()));
    chat_heading.setAutoresizingMask(top);
    let chat_scope = popup(
        mtm,
        &["This Project", "All Projects"],
        rect(108., 455., 124., 29.),
        &controller,
        sel!(selectChatScope:),
        &sidebar,
    );
    chat_scope.setAccessibilityLabel(Some(&NSString::from_str("Chat list scope")));
    chat_scope.setAutoresizingMask(top | right);
    chat_scope.setHidden(engine.owner_workspace().is_some());
    let search_frame = panel(
        mtm,
        rect(20., 422., 208., 26.),
        &appearance_color(0xe9e0f3, 0x362842),
        9.,
        &sidebar,
    );
    search_frame.setAutoresizingMask(top | width);
    let search =
        NSSearchField::initWithFrame(NSSearchField::alloc(mtm), rect(21., 424., 206., 22.));
    let placeholder = NSMutableAttributedString::initWithString(
        NSMutableAttributedString::alloc(),
        &NSString::from_str("Search chats"),
    );
    unsafe {
        placeholder.addAttribute_value_range(
            NSForegroundColorAttributeName,
            &appearance_color(0x60546d, 0xbdaecb),
            NSRange::new(0, placeholder.length()),
        );
    }
    search.setPlaceholderAttributedString(Some(&placeholder));
    search.setAccessibilityLabel(Some(&NSString::from_str("Search chats")));
    search.setTextColor(Some(&NSColor::labelColor()));
    search.setBezeled(false);
    search.setDrawsBackground(false);
    search.setSendsWholeSearchString(true);
    search.setAutoresizingMask(top | width);
    unsafe {
        search.setTarget(Some(&controller));
        search.setAction(Some(sel!(searchThreads:)));
    }
    sidebar.addSubview(&search);
    let pinned_filter = button(
        mtm,
        "Pinned",
        rect(16., 382., 96., 30.),
        &controller,
        sel!(togglePinnedThreads:),
        &sidebar,
    );
    pinned_filter.setAutoresizingMask(top);
    let archives = button(
        mtm,
        "Archives",
        rect(117., 382., 114., 30.),
        &controller,
        sel!(toggleArchives:),
        &sidebar,
    );
    archives.setAutoresizingMask(top);

    let threads = ThreadRows::new(mtm, rect(18., 77., 212., 293.), &controller, &sidebar);

    let root = &chat_surface;
    let project_name = label(mtm, "", rect(280., 647., 395., 19.), root);
    project_name.setFont(Some(&semibold(12.)));
    project_name.setTextColor(Some(&NSColor::secondaryLabelColor()));
    project_name.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    project_name.setAutoresizingMask(top | width);
    let execution_host = label(mtm, "", rect(698., 647., 330., 19.), root);
    execution_host.setAlignment(NSTextAlignment::Right);
    execution_host.setFont(Some(&semibold(12.)));
    execution_host.setTextColor(Some(&NSColor::secondaryLabelColor()));
    execution_host.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
    execution_host.setAutoresizingMask(top | right);
    let title = label(mtm, "New Chat", rect(278., 607., 512., 35.), root);
    title.setFont(Some(&semibold(27.)));
    title.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    title.setAutoresizingMask(top | width);
    let back_to_parent = button(
        mtm,
        "Back to parent",
        rect(837., 612., 147., 28.),
        &controller,
        sel!(backToParentChat:),
        root,
    );
    back_to_parent.setAutoresizingMask(top | right);
    back_to_parent.setHidden(true);
    let chat_actions = button(
        mtm,
        "Chat Actions",
        rect(996., 612., 35., 28.),
        &controller,
        sel!(showChatActions:),
        root,
    );
    chat_actions.setBordered(false);
    chat_actions.setAutoresizingMask(top | right);
    symbol(&chat_actions, "ellipsis.circle", "Chat actions", NSCellImagePosition::ImageOnly);
    chat_actions.setHidden(true);
    let quota = QuotaViews::new(mtm, &sidebar, &controller);
    let cloud_menu = popup(
        mtm,
        &[
            "Cloud",
            "Recent Tasks",
            "Task Status…",
            "Preview Patch…",
            "Apply Patch…",
            "New Cloud Task…",
            "Open Hosted Task…",
        ],
        rect(699., 577., 94., 26.),
        &controller,
        sel!(cloudAction:),
        root,
    );
    cloud_menu.setAutoresizingMask(top | right);
    let remote = projects.remote_host().is_some();
    let terminal_button = button(
        mtm,
        if remote { "Reconnect" } else { "Terminal" },
        rect(796., 577., 96., 26.),
        &controller,
        if remote { sel!(reconnectOwner:) } else { sel!(openProjectTerminal:) },
        root,
    );
    terminal_button.setAutoresizingMask(top | right);
    let account_button = button(
        mtm,
        "Accounts",
        rect(898., 577., 134., 26.),
        &controller,
        sel!(showAccounts:),
        root,
    );
    account_button.setAutoresizingMask(top | right);
    let status = label(
        mtm,
        "Connecting…",
        rect(280., 582., 412., 18.),
        root,
    );
    status.setTextColor(Some(&NSColor::secondaryLabelColor()));
    status.setFont(Some(&NSFont::systemFontOfSize(12.)));
    status.setAutoresizingMask(top | width);
    let rule = panel(
        mtm,
        rect(SIDEBAR_WIDTH, 568., 812., 1.),
        &NSColor::separatorColor(),
        0.,
        root,
    );
    rule.setAutoresizingMask(top | width);

    // The chat toolbar is a quiet row of icons, right-aligned: history
    // paging (shown only when there is more), then Plan, Find, and the Goal,
    // Git and Review menus.
    let icon = |title: &str, image: &str, tip: &str, x: f64, method: Sel| {
        let view = button(mtm, title, rect(x, 487., 30., 27.), &controller, method, root);
        view.setBordered(false);
        symbol(&view, image, tip, NSCellImagePosition::ImageOnly);
        view.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        view.setAutoresizingMask(top | right);
        view
    };
    let older_history = icon("Earlier", "arrow.up.circle", "Show earlier messages", 704., sel!(showOlderHistory:));
    let edit_message = icon("Edit a saved message", "pencil", "Edit a saved message in a new chat", 668., sel!(showSavedMessageEdits:));
    edit_message.setHidden(true);
    let newer_history = icon("Newer", "arrow.down.circle", "Show newer messages", 736., sel!(showNewerHistory:));
    let latest_history = icon("Latest", "arrow.down.to.line.circle", "Jump to the latest messages", 768., sel!(showLatestHistory:));
    let plan = icon("Plan", "list.bullet.clipboard", "Show the turn plan", 808., sel!(showTurnPlan:));
    let find = icon("Find", "magnifyingglass", "Find in this chat (⌘F)", 840., sel!(findInTranscript:));
    find.setKeyEquivalent(&NSString::from_str("f"));
    find.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
    let goal = icon_menu(
        mtm,
        "target",
        "Goal",
        &[
            "View Goal",
            "Start Goal…",
            "Pause Goal",
            "Resume Goal",
            "Clear Goal",
            "Edit Goal…",
        ],
        rect(878., 487., 46., 27.),
        &controller,
        sel!(goalAction:),
        root,
    );
    if let Some(menu) = goal.menu() {
        menu.setAutoenablesItems(false);
    }
    let git = icon_menu(
        mtm,
        "arrow.triangle.branch",
        "Inspect this project's Git changes",
        if remote {
            &["Working Tree", "Staged Changes", "Unstaged Changes"]
        } else { &[
            "Working Tree",
            "Staged Changes",
            "Unstaged Changes",
            "Switch Worktree…",
            "Create Worktree…",
            "Local Branches",
            "Switch Branch…",
            "Stage File…",
            "Unstage File…",
            "Preview Worktree Handoff…",
            "Stage Changes in Primary…",
            "Continue Chat in Primary…",
        ] },
        rect(930., 487., 46., 27.),
        &controller,
        sel!(inspectGit:),
        root,
    );
    let review = icon_menu(
        mtm,
        "checkmark.bubble",
        "Start a code review in this chat",
        &[
            "Working Tree",
            "Against Base Branch…",
            "Commit…",
            "Custom Instructions…",
        ],
        rect(982., 487., 46., 27.),
        &controller,
        sel!(reviewChanges:),
        root,
    );
    for view in [&goal, &git, &review] {
        view.setAutoresizingMask(top | right);
    }

    let transcript_frame = rect(273., 164., 757., 313.);
    let scroll = Retained::into_super(TranscriptScrollView::new(mtm, transcript_frame, &controller));
    scroll.setBorderType(NSBorderType::NoBorder);
    scroll.setDrawsBackground(false);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    scroll.setAutoresizingMask(width | height);
    let transcript = TranscriptView::new(mtm, rect(0., 0., 750., 344.));
    transcript.setAccessibilityLabel(Some(&NSString::from_str("Chat transcript")));
    transcript.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    scroll.setDocumentView(Some(&transcript));
    root.addSubview(&scroll);
    let goal_banner = GoalBanner::new(mtm, &controller, root);
    let title_suggestion = TitleSuggestionView::new(mtm, &controller, root);
    // Open chats live in the sidebar now, so the toolbar row, the goal banner
    // and the transcript move up into the band the tab strip used.
    const TAB_STRIP_BAND: f64 = 34.;
    for view in root.subviews().iter() {
        let mut frame = view.frame();
        if (420. ..=500.).contains(&frame.origin.y) {
            frame.origin.y += TAB_STRIP_BAND;
            view.setFrame(frame);
        }
    }
    let mut frame = scroll.frame();
    frame.size.height += TAB_STRIP_BAND;
    scroll.setFrame(frame);

    let transcript_jump = button(
        mtm,
        "Jump to latest messages",
        rect(transcript_frame.max().x - 46., transcript_frame.origin.y + 8., 32., 32.),
        &controller,
        sel!(showLatestHistory:),
        root,
    );
    transcript_jump.setBezelStyle(NSBezelStyle::Circular);
    symbol(
        &transcript_jump,
        "arrow.down",
        "Jump to latest messages",
        NSCellImagePosition::ImageOnly,
    );
    transcript_jump.setAutoresizingMask(right);
    transcript_jump.setHidden(true);

    let clip = scroll.contentView();
    clip.setPostsBoundsChangedNotifications(true);
    clip.setPostsFrameChangedNotifications(true);
    // Only the transcript clip view is observed. AppKit posts on the main
    // thread and Controller implements the notification selector.
    unsafe {
        for name in [NSViewBoundsDidChangeNotification, NSViewFrameDidChangeNotification] {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &controller,
                sel!(transcriptViewportChanged:),
                Some(name),
                Some(&clip),
            );
        }
    }

    let composer = panel(
        mtm,
        rect(274., 24., 755., 127.),
        &NSColor::controlBackgroundColor(),
        13.,
        root,
    );
    composer.setBorderWidth(1.);
    composer.setBorderColor(&NSColor::separatorColor());
    composer.setAutoresizingMask(width);
    let message = label(mtm, "Message", rect(288., 119., 63., 19.), root);
    message.setFont(Some(&semibold(12.)));
    message.setTextColor(Some(&NSColor::secondaryLabelColor()));
    let speed = popup(
        mtm, &[], rect(283., 112., 73., 27.), &controller, sel!(selectTurnOptions:), root,
    );
    speed.setAutoresizingMask(NSAutoresizingMaskOptions::empty());
    speed.setAccessibilityLabel(Some(&NSString::from_str("Response speed")));
    speed.setToolTip(Some(&NSString::from_str("Speed for turns started by sending a message here")));
    speed.setHidden(true);
    let queue = popup(
        mtm,
        &["Queued"],
        rect(780., 112., 100., 27.),
        &controller,
        sel!(queueAction:),
        root,
    );
    queue.setAutoresizingMask(right);
    queue.setAccessibilityLabel(Some(&NSString::from_str("Queued messages")));
    queue.setToolTip(Some(&NSString::from_str("Run or remove queued messages")));
    if let Some(menu) = queue.menu() {
        menu.setAutoenablesItems(false);
    }
    let attach = button(
        mtm,
        "Attach…",
        rect(882., 112., 77., 27.),
        &controller,
        sel!(attachPromptFiles:),
        root,
    );
    attach.setAutoresizingMask(right);
    let clear_attachments = button(
        mtm,
        "Clear",
        rect(962., 112., 55., 27.),
        &controller,
        sel!(clearPromptAttachments:),
        root,
    );
    clear_attachments.setAutoresizingMask(right);
    symbol(
        &clear_attachments,
        "trash",
        "Remove all attachments",
        NSCellImagePosition::ImageOnly,
    );
    clear_attachments.setHidden(true);
    // YOLO sits just left of Stop and Send, where you decide how a message
    // runs. It is a quiet chip: a soft tint only while auto-approve is on.
    let yolo_fill = panel(mtm, rect(778., 36., 106., 24.), &NSColor::clearColor(), 7., root);
    yolo_fill.setAutoresizingMask(right);
    let yolo = button(
        mtm,
        "Ask First",
        rect(778., 33., 106., 30.),
        &controller,
        sel!(toggleAutoApprove:),
        root,
    );
    yolo.setAutoresizingMask(right);
    yolo.setBordered(false);
    yolo.setFont(Some(&NSFont::systemFontOfSize(12.)));
    let run_location = popup(mtm, &[], rect(359., 112., 170., 27.), &controller, sel!(selectRunLocation:), root);
    run_location.setAutoresizingMask(NSAutoresizingMaskOptions::empty());
    run_location.setAccessibilityLabel(Some(&NSString::from_str("Runs on")));
    run_location.setToolTip(Some(&NSString::from_str("Default execution machine for new chats")));
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &controller,
            sel!(reloadRunLocations:),
            Some(NSPopUpButtonWillPopUpNotification),
            Some(&run_location),
        );
    }
    let run_locations = if projects.remote_host().is_none() {
        projects.remote_projects().unwrap_or_default()
    } else {
        window_installations::saved_locations()
    };
    let attachment_strip = AttachmentStrip::new(mtm, &controller, root, rect(533., 112., 239., 30.));

    let field = panel(
        mtm,
        rect(282., 71., 738., 41.),
        &NSColor::textBackgroundColor(),
        9.,
        root,
    );
    field.setBorderWidth(1.);
    field.setBorderColor(&NSColor::separatorColor());
    field.setAutoresizingMask(width);
    let editor = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(286., 72., 730., 39.));
    editor.setBorderType(NSBorderType::NoBorder);
    editor.setDrawsBackground(false);
    editor.setHasVerticalScroller(true);
    editor.setAutohidesScrollers(true);
    editor.setAutoresizingMask(width);
    let editor_size = editor.contentSize();
    let input = window_composer::ComposerTextView::new(
        mtm,
        rect(0., 0., editor_size.width, editor_size.height),
        true,
    );
    input.setRichText(false);
    input.setDrawsBackground(false);
    input.setAccessibilityLabel(Some(&NSString::from_str("Message")));
    input.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
    let font = NSFont::systemFontOfSize(14.);
    input.setFont(Some(&font));
    let line_height = unsafe { input.layoutManager() }
        .map_or(17., |layout| layout.defaultLineHeightForFont(&font));
    let vertical_inset = ((editor_size.height - line_height) / 2.).floor();
    input.setTextContainerInset(NSSize::new(6., vertical_inset));
    input.setVerticallyResizable(true);
    input.setHorizontallyResizable(false);
    input.setAutoresizingMask(width);
    if let Some(container) = unsafe { input.textContainer() } {
        container.setWidthTracksTextView(true);
    }
    editor.setDocumentView(Some(&input));
    root.addSubview(&editor);
    let input: Retained<NSTextView> = Retained::into_super(input);
    let composer_rule = panel(
        mtm,
        rect(286., 68., 730., 1.),
        &NSColor::separatorColor(),
        0.,
        root,
    );
    composer_rule.setAutoresizingMask(width);

    let context_meter = ContextMeter::new(mtm, root, &controller);
    let model_frame = rect(317., 35., 220., 25.);
    let models = popup(
        mtm,
        &["Default model"],
        model_frame,
        &controller,
        sel!(selectModel:),
        root,
    );
    models.setAccessibilityLabel(Some(&NSString::from_str("Model")));
    if let Some(cell) = models.cell() {
        cell.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    }
    models.setAutoresizingMask(NSAutoresizingMaskOptions::empty());
    let effort_frame = rect(model_frame.max().x, 35., 87., 25.);
    let efforts = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        effort_frame,
        false,
    );
    efforts.addItemWithTitle(&NSString::from_str("Effort"));
    unsafe {
        efforts.setTarget(Some(&controller));
        efforts.setAction(Some(sel!(selectTurnOptions:)));
    }
    root.addSubview(&efforts);
    let refresh_frame = rect(effort_frame.max().x, 35., 28., 25.);
    let load_models = button(
        mtm,
        "Models",
        refresh_frame,
        &controller,
        sel!(loadModels:),
        root,
    );
    load_models.setBordered(false);
    symbol(
        &load_models,
        "arrow.clockwise",
        "Load available models",
        NSCellImagePosition::ImageOnly,
    );

    let context_frame = rect(refresh_frame.max().x + 1., 35., 116., 25.);
    let chat_context = popup(
        mtm,
        &["Chat Context"],
        context_frame,
        &controller,
        sel!(addChatContext:),
        root,
    );
    chat_context.setToolTip(Some(&NSString::from_str(
        "Add saved chat context to the draft",
    )));
    chat_context.setAccessibilityLabel(Some(&NSString::from_str("Add Chat Context")));
    chat_context.setAutoresizingMask(NSAutoresizingMaskOptions::empty());

    let stop = button(
        mtm,
        "Stop",
        rect(889., 33., 43., 30.),
        &controller,
        sel!(stopTurn:),
        root,
    );
    stop.setAutoresizingMask(right);
    stop.setBordered(false);
    stop.setKeyEquivalent(&NSString::from_str("\u{1b}"));
    stop.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    symbol(
        &stop,
        "stop.fill",
        "Stop turn",
        NSCellImagePosition::ImageOnly,
    );
    let steer = button(
        mtm,
        "Steer",
        rect(864., 33., 66., 30.),
        &controller,
        sel!(steerTurn:),
        root,
    );
    steer.setAutoresizingMask(right);
    steer.setToolTip(Some(&NSString::from_str("Use this message to steer the running turn")));
    steer.setHidden(true);
    let send_fill = panel(mtm, rect(936., 36., 80., 24.), &brand(0x2c7459), 7., root);
    send_fill.setAutoresizingMask(right);
    let send = button(
        mtm,
        "Send",
        rect(933., 33., 86., 30.),
        &controller,
        sel!(sendPrompt:),
        root,
    );
    send.setAutoresizingMask(right);
    send.setKeyEquivalent(&NSString::from_str("\r"));
    send.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
    send.setBordered(false);
    send.setFont(Some(&semibold(13.)));
    send.setToolTip(Some(&NSString::from_str("Return or ⌘↩ sends or queues during a turn · Shift+↩ inserts a newline")));
    let wide_at = size.size.width - yolo.frame().origin.x + context_frame.max().x + 8.;
    let composer_layout = window_composer::ComposerLayout::new(&composer, &scroll, &[
        &context_meter.ring, &models, &efforts, &load_models, &chat_context,
        &composer_rule, &field, &editor, &message, &speed, &queue, &attach,
        &clear_attachments, attachment_strip.view(), &run_location, &transcript_jump,
    ], wide_at);
    split.apply_preferred_width();

    let chat_loading = window_chat_loading::ChatLoadingView::new(&controller, root);
    let workspace = projects.current().to_owned();
    let continuations_file = (!demo).then(|| projects.tabs_file()).flatten()
        .map(|file| file.with_extension("continuations.json"));
    let continuations = crate::handoff::Continuations::open(continuations_file)
        .unwrap_or_else(|error| {
            eprintln!("Could not load chat continuations: {error}");
            crate::handoff::Continuations::open(None).expect("in-memory continuations")
        });
    let owner_window = engine.owner_workspace().is_some();
    let persistent_owner_fixture = cfg!(debug_assertions) && owner_window && demo && snapshot.is_some()
        && matches!(fixture_view.as_str(), "owner-reconnect" | "owner-reconnect-approve" | "paired-chat-takeover");
    let all_project_chats_fixture = cfg!(debug_assertions) && !owner_window && demo && snapshot.is_some()
        && fixture_view == "all-project-chats";
    let execution_move_fixture = cfg!(debug_assertions) && demo && fixture_view == "execution-move-window";
    let tabs_file = ((!demo && snapshot.is_none() && (owner_window || initial_threads.is_empty()))
        || persistent_owner_fixture || all_project_chats_fixture || execution_move_fixture)
        .then(|| projects.tabs_file())
        .flatten();
    let startup_tabs = if initial_threads.is_empty() && (tabs_file.is_some() || snapshot.is_some()) {
        projects
            .tabs_file()
            .and_then(|file| crate::tabs_store::load(&file, &workspace))
    } else {
        None
    };
    let schedule_notice = if owner_window {
        Some("Scheduled work is managed by the workspace host.")
    } else if demo || snapshot.is_some() {
        Some("Scheduled tasks are disabled for this preview.")
    } else {
        None
    };
    let mut schedules = ScheduleUi::open(projects.schedules_file(), schedule_notice);
    let scheduled_preview = demo
        && snapshot.is_some()
        && matches!(fixture_view.as_str(), "scheduled" | "sidebar-wide-scheduled");
    let hosted_preview = demo && snapshot.is_some()
        && (matches!(fixture_view.as_str(), "hosted-scheduled" | "hosted-scheduled-pause")
            || cfg!(debug_assertions) && fixture_view == "hosted-scheduled-cancel-wakeup"
            || hosted_wakeup_details_fixture());
    let snapshot_git_review = demo
        && snapshot.is_some()
        && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").is_ok_and(|value| {
            matches!(
                value.as_str(),
                "git-review"
                    | "paired-git-review"
                    | "git-split"
                    | "git-staged"
                    | "git-commit"
                    | "git-comment"
                    | "git-comment-draft"
                    | "git-pr"
                    | "git-pr-files"
            )
        });
    let snapshot_git_commit = snapshot_git_review
        && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").is_ok_and(|value| value == "git-commit");
    let snapshot_git_pull_request = snapshot_git_review
        && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW")
            .is_ok_and(|value| matches!(value.as_str(), "git-pr" | "git-pr-files"));
    let snapshot_git_feedback = snapshot_git_review
        .then(
            || match std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() {
                Ok("git-comment") => Some(false),
                Ok("git-comment-draft") => Some(true),
                _ => None,
            },
        )
        .flatten();
    if scheduled_preview {
        schedules.load_preview(workspace.clone());
    }
    if hosted_preview {
        schedules.hosted.load_snapshot();
    }
    let shared_catalog = primary && !demo && engine.owner_workspace().is_none() && !run_locations.is_empty();
    if shared_catalog {
        chat_scope.selectItemAtIndex(1);
    }
    let all_project_chats = shared_catalog.then(|| AllProjectChats::new(projects.entries()));
    let state = State {
        follow_up_request: None,
        follow_up_suggestion: None,
        owner_link,
        owner_reconnecting: false,
        owner_open_request: 0,
        pending_owner_open: None,
        embedded_chat: None,
        sidebar_open: None,
        run_locations,
        run_location_signature: RefCell::default(),
        managed_job_key: None,
        managed_jobs_busy: false,
        chat_takeover_busy: false,
        chat_takeover_pending: tabs_file.as_deref().and_then(|tabs| {
            projects.remote_host().and_then(|_| window_chat_takeover::pending_thread(tabs))
        }),
        incoming_takeover: None,
        skill_use: None,
        mcp_oauth: WindowMcpLogin::default(),
        app_inventory_pending: None,
        plugin_workspace: None,
        skill_use_request: 0,
        interaction_queue: VecDeque::new(),
        interaction_sheet: None,
        interaction_to_dismiss: None,
        engine: Some(engine),
        owner_turn_target: None,
        projects,
        schedules,
        settings: None,
        owner_auto_compaction_percent: None,
        views: Views {
            window,
            workspace_surface,
            chat_surface,
            chat_loading,
            schedule_pane,
            schedule_highlight,
            schedule_button,
            goal_banner,
            title_suggestion,
            context_meter,
            composer_layout,
            transcript_scroll: scroll,
            projects: project_list,
            project_actions,
            status,
            account_button,
            yolo,
            yolo_fill,
            terminal_button,
            run_location,
            cloud_menu,
            chat_title: title,
            execution_host,
            back_to_parent,
            project_name,
            chat_heading,
            chat_scope,
            quota,
            threads,
            chat_actions,
            edit_message,
            search,
            archives,
            pinned_filter,
            chat_context,
            queue,
            attach,
            clear_attachments,
            attachment_strip,
            steer,
            transcript,
            transcript_jump,
            older_history,
            newer_history,
            latest_history,
            review,
            git,
            goal,
            plan,
            input,
            message_label: message,
            speed,
            models,
            efforts,
            load_models,
            send,
            send_fill,
            stop,
            new,
            browse,
        },
        account: "",
        owner_accounts: None,
        login_request: false,
        login_browser_open: false,
        quota: None,
        owner_quota: None,
        quota_loading: false,
        quota_failed: false,
        threads: Vec::new(),
        linked_catalog_revision: 0,
        linked_chat_change_source: None,
        all_project_chats,
        project_chat_request: 0,
        next_cursor: None,
        thread_list_expanded: false,
        owner_catalog_changed: false,
        search: String::new(),
        archived: false,
        codex_writer: None,
        pinned_only: false,
        active_thread: None,
        models: Vec::new(),
        loading_models: None,
        hosted_codex_provider: None,
        claude_signed_in: None,
        codex_down: None,
        pending_prompt: None,
        pending_attachment_sources: Vec::new(),
        attachment_upload_percent: None,
        attachment_target: Arc::new(MainThreadBound::new(objc2::rc::Weak::new(&controller), mtm)),
        #[cfg(debug_assertions)]
        attachment_fixture_step: 0,
        pending_chat_quote: None,
        pending_message_edit: None,
        attachments: Vec::new(),
        queue: Vec::new(),
        queue_error: None,
        provider_status: None,
        goal: None,
        goal_launching: false,
        pending_goal_draft: None,
        plan: String::new(),
        shells: Vec::new(),
        file_preview: None,
        image_preview: None,
        image_preview_loading: false,
        skills_window: None,
        file_preview_target: None,
        git_review: None,
        git_review_pending: false,
        chat: ChatState::blank(workspace),
        parked: HashMap::new(),
        project_selection: HashMap::new(),
        reload_after_attach: false,
        transcript: Transcript::default(),
        earlier_pages: Vec::new(),
        history_origin: None,
        history_index: 0,
        scroll_older_page: None,
        scroll_history_loading: None,
        history_find: None,
        display_page: Cell::new(None),
        painted_display_page: Cell::new(0),
        first_page_cursor: None,
        waiting: true,
        chat_statuses: ChatStatuses::default(),
        keep_awake: keep_awake_setting(),
        awake: RefCell::new(None),
        status_text: RefCell::default(),
        connected: false,
        demo,
        startup_selection: Some(StartupSelection { saved: startup_tabs, threads: initial_threads }),
        chats_file: tabs_file,
        continuations,
        handoff_revision: 0,
        switching_provider: None,
        pin_after_switch: HashMap::new(),
        snapshot_title: if demo && snapshot.is_some() {
            match std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").as_deref() {
                Ok("title") => Some(TitleSnapshot::Prompt),
                Ok("title-accepted") => Some(TitleSnapshot::Accept),
                Ok("title-dismissed") => Some(TitleSnapshot::Dismiss),
                _ => None,
            }
        } else {
            None
        },
        snapshot_title_started: false,
        snapshot_file_preview: demo
            && snapshot.is_some()
            && matches!(fixture_view.as_str(), "artifact" | "owner-artifact"),
        snapshot_image_preview: if demo && snapshot.is_some() {
            match fixture_view.as_str() {
                "image-preview-attachment" => Some(0),
                "image-preview-workspace" => Some(1),
                _ => None,
            }
        } else {
            None
        },
        snapshot,
        snapshot_maximized,
        snapshot_git_review,
        snapshot_git_commit,
        snapshot_git_feedback,
        snapshot_git_pull_request,
        snapshot_handoff: demo
            && std::env::var("CODEX_CLIENT_SNAPSHOT_VIEW").is_ok_and(|value| value == "handoff"),
    };
    state.show_workspace();
    state.show_threads();
    state.show_chat_header();
    state.show_scheduled(scheduled_preview || hosted_preview);
    state.controls();
    let window = &state.views.window;
    if minimum_snapshot {
        window.setFrame_display(NSRect::new(window.frame().origin, window.minSize()), false);
    }
    window.center();
    if let Some(secondary) = &secondary {
        window.setFrame_display(secondary.frame, false);
    } else if maximize_on_launch
        && let Some(screen) = window.screen().or_else(|| NSScreen::mainScreen(mtm))
    {
        window.setFrame_display(screen.visibleFrame(), false);
    }
    state.update_composer_layout();
    #[cfg(debug_assertions)]
    if demo && fixture_view == "shared-configuration" && let Some(path) = state.snapshot.as_ref() {
        window_installations::capture_sync(&state, path);
        return;
    }
    if let Some(fixture) = skills_fixture {
        let mut state = state;
        let path = state.snapshot.take().expect("skills snapshot path");
        controller.ivars().0.replace(Some(state));
        window_skills::capture_fixture(&controller, &path, fixture == "codex-skill-connections");
        if let Some(engine) = controller.ivars().0.borrow_mut().take().and_then(|state| state.engine) {
            engine.stop();
        }
        return;
    }
    if primary {
        window.makeKeyAndOrderFront(None);
    }
    if state.snapshot_title.is_some() {
        state.views.window.setContentSize(size.size);
    }
    state
        .views
        .window
        .makeFirstResponder(Some(if scheduled_preview || hosted_preview {
            &*state.views.schedule_button as &NSResponder
        } else {
            &state.views.input
        }));
    let wake_target = Arc::new(MainThreadBound::new(controller.clone(), mtm));
    if state.demo && state.snapshot.is_some() {
        let target = Arc::downgrade(&wake_target);
        state.views.transcript.set_image_wake(move || {
            if let Some(target) = target.upgrade() {
                let mtm = MainThreadMarker::new().expect("main dispatch queue");
                target.get(mtm).tick();
            }
        });
    }
    let target = Arc::downgrade(&wake_target);
    let scheduled = Arc::new(AtomicBool::new(false));
    let wake = move || {
        if scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let target = target.clone();
        let scheduled = Arc::clone(&scheduled);
        DispatchQueue::main().exec_async(move || {
            scheduled.store(false, Ordering::Release);
            if let Some(target) = target.upgrade() {
                let marker = MainThreadMarker::new().expect("main dispatch queue");
                target.get(marker).tick();
            }
        });
    };
    let engine = state.engine.as_ref().expect("initial App Server");
    engine.set_wake(Box::new(wake));
    let (auto_approve, guard) = if demo && fixture_view.starts_with("ollama-") {
        (false, false)
    } else {
        safety_settings()
    };
    let _ = engine.send(Action::Safety {
        auto_approve,
        guard,
    });
    if let Some(agent_menu) = &agent_menu {
        show_keep_awake(agent_menu, keep_awake_setting());
        show_safety(agent_menu, auto_approve, guard);
    }
    show_yolo(&state.views, auto_approve, guard);
    controller.ivars().0.replace(Some(state));
    #[cfg(debug_assertions)]
    if demo && fixture_view == "sidebar-chat-loading" {
        window_chat_loading::verify_fixture(&controller);
        if let Some(engine) = controller.ivars().0.borrow_mut().take().and_then(|state| state.engine) {
            engine.stop();
        }
        return;
    }
    #[cfg(debug_assertions)]
    if all_project_chats_fixture {
        window_open_chats::capture_all_projects_fixture(&controller);
        if let Some(engine) = controller.ivars().0.borrow_mut().take().and_then(|state| state.engine) {
            engine.stop();
        }
        return;
    }
    if hosted_preview && fixture_view == "hosted-scheduled-pause" {
        controller.pause_hosted_snapshot();
    }
    if hosted_preview {
        if fixture_view == "hosted-scheduled-cancel-wakeup" {
            controller.hosted_wakeup_snapshot(false);
        } else if hosted_wakeup_details_fixture() {
            controller.hosted_wakeup_snapshot(true);
        }
    }
    let initial = Arc::clone(&wake_target);
    DispatchQueue::main().exec_async(move || {
        let marker = MainThreadMarker::new().expect("main dispatch queue");
        initial.get(marker).tick();
    });
    if !primary {
        // Hidden installation windows would keep Kraken alive after its visible window closed.
        let windows: Vec<_> = installation_controllers().iter().chain([&controller])
            .filter_map(|controller| controller.ivars().0.try_borrow().ok()?.as_ref().map(|state| state.views.window.clone()))
            .collect();
        let first_secondary = INSTALLATIONS.with_borrow(Vec::len) == 1;
        for (index, window) in windows.iter().enumerate() {
            if first_secondary || index + 1 == windows.len() {
                unsafe {
                    NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                        &controller,
                        sel!(installationWindowClosed:),
                        Some(objc2_app_kit::NSWindowWillCloseNotification),
                        Some(window),
                    );
                }
            }
        }
    }
    let lock = secondary.and_then(|secondary| secondary.lock);
    INSTALLATIONS.with_borrow_mut(|open| open.push(Installation {
        location, controller: controller.clone(), _wake: wake_target, _lock: lock,
    }));
    if primary {
        if shared_catalog {
            window_installations::connect_saved_workspaces(&controller);
        }
        app.activate();
        app.run();
        INSTALLATIONS.with_borrow_mut(Vec::clear);
    }
}

const NEW_CHAT_MODEL_KEY: &str = "NewChatModel";
const AUTO_APPROVE_KEY: &str = "AutoApproveToolRequests";
const GUARD_KEY: &str = "ScreenToolOutputForInjection";
const KEEP_AWAKE_KEY: &str = "KeepAwakeWhileWorking";
const AUTO_COMPACTION_PERCENT_KEY: &str = "AutoCompactionPercent";

fn auto_compaction_percent() -> u8 {
    saved_auto_compaction_percent().unwrap_or(DEFAULT_AUTO_COMPACTION_PERCENT)
}

fn saved_auto_compaction_percent() -> Option<u8> {
    let value = NSUserDefaults::standardUserDefaults()
        .integerForKey(&NSString::from_str(AUTO_COMPACTION_PERCENT_KEY));
    u8::try_from(value).ok().filter(|value| (1..=100).contains(value))
}

fn preferred_new_chat_model() -> Option<String> {
    NSUserDefaults::standardUserDefaults()
        .stringForKey(&NSString::from_str(NEW_CHAT_MODEL_KEY))
        .map(|id| id.to_string())
}

fn new_chat_model(
    models: &[ModelChoice],
    preference: Option<&str>,
    has_quota: impl Fn(Option<&ModelChoice>) -> bool,
) -> Option<usize> {
    let preferred = models.iter().position(|model| Some(model.id.as_str()) == preference);
    if preference.is_some_and(is_local_ollama_model) {
        return preferred;
    }
    let claude_models = || models.iter().enumerate()
        .filter(|(_, model)| model.id.starts_with(CLAUDE_MODEL_PREFIX))
        .map(|(index, _)| index);
    let claude_default = claude_models().find(|&index| models[index].id.ends_with("/default"))
        .or_else(|| claude_models().next());
    let default = preferred.or(claude_default);
    // None uses the Codex server's configured model.
    [default, claude_default, None].into_iter()
        .chain(claude_models().map(Some))
        .find(|index| has_quota(index.map(|index| &models[index])))
        .unwrap_or(default)
}

fn save_preferred_new_chat_model(model: Option<&str>) {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str(NEW_CHAT_MODEL_KEY);
    if let Some(model) = model {
        // NSString is a property-list value accepted by setObject:forKey:.
        unsafe { defaults.setObject_forKey(Some(&NSString::from_str(model)), &key) };
    } else {
        defaults.removeObjectForKey(&key);
    }
}

/// Keeping the Mac awake during turns is on unless turned off.
fn keep_awake_setting() -> bool {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str(KEEP_AWAKE_KEY);
    defaults.objectForKey(&key).is_none() || defaults.boolForKey(&key)
}

fn show_keep_awake(menu: &NSMenu, on: bool) {
    if let Some(item) = menu.itemAtIndex(2) {
        item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
    }
}

/// Auto-approval and the injection guard, as saved in user defaults. The guard
/// is off unless the user turned it on because of false positives.
fn safety_settings() -> (bool, bool) {
    let defaults = NSUserDefaults::standardUserDefaults();
    (
        defaults.boolForKey(&NSString::from_str(AUTO_APPROVE_KEY)),
        defaults.boolForKey(&NSString::from_str(GUARD_KEY)),
    )
}

fn save_safety_settings(auto_approve: bool, guard: bool) {
    let defaults = NSUserDefaults::standardUserDefaults();
    defaults.setBool_forKey(auto_approve, &NSString::from_str(AUTO_APPROVE_KEY));
    defaults.setBool_forKey(guard, &NSString::from_str(GUARD_KEY));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

fn computer_use_permissions_alert(mtm: MainThreadMarker) -> Retained<NSAlert> {
    let status = |allowed| if allowed { "Allowed" } else { "Off" };
    // Both system calls report the current process's access without requesting it.
    let recording = status(unsafe { CGPreflightScreenCaptureAccess() });
    let accessibility = status(unsafe { AXIsProcessTrusted() });
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Computer Use Permissions"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "Screen & System Audio Recording — {recording}\nAccessibility — {accessibility}\n\n\
         To change access for this copy of Kraken, open System Settings → Privacy & Security.\n\n\
         A Computer Use provider may need its own permissions."
    )));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert
}

fn notifications_alert(mtm: MainThreadMarker) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Enable Mac notifications?"));
    alert.setInformativeText(&NSString::from_str(
        "Get alerts for background turns and pending approvals. Chat text stays in Kraken. You can change access in System Settings → Notifications.",
    ));
    alert.addButtonWithTitle(&NSString::from_str("Enable Notifications"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    alert
}

fn agent_menu(mtm: MainThreadMarker) -> Option<Retained<NSMenu>> {
    let main = NSApplication::sharedApplication(mtm).mainMenu()?;
    (0..main.numberOfItems())
        .filter_map(|index| main.itemAtIndex(index)?.submenu())
        .find(|menu| menu.title().to_string() == "Agent")
}

/// Shows the YOLO state in the chip beside Send: plain text when tools ask
/// first, a soft orange tint when they run automatically, and a soft red tint
/// when that also runs without the injection guard.
fn show_yolo(views: &Views, auto_approve: bool, guard: bool) {
    let (title, image, tint, help) = match (auto_approve, guard) {
        (true, true) => (
            "Auto",
            "bolt",
            NSColor::systemOrangeColor(),
            "YOLO is on: tool requests run without asking, and tool output is screened for prompt injection. Click to turn it off.",
        ),
        (true, false) => (
            "Auto · No Guard",
            "exclamationmark.shield",
            NSColor::systemRedColor(),
            "YOLO is on and the injection guard is off: tool requests run without asking and nothing screens tool output. Click to turn YOLO off.",
        ),
        (false, _) => (
            "Ask First",
            "hand.raised",
            NSColor::secondaryLabelColor(),
            "Tool requests ask first. Click to turn on YOLO.",
        ),
    };
    let fill = if auto_approve {
        tint.colorWithAlphaComponent(0.14)
    } else {
        NSColor::clearColor()
    };
    symbol(&views.yolo, image, help, NSCellImagePosition::ImageLeading);
    views.yolo.setTitle(&NSString::from_str(title));
    views.yolo.setImageHugsTitle(true);
    views.yolo.setContentTintColor(Some(&tint));
    views.yolo_fill.setFillColor(&fill);
}

fn show_safety(menu: &NSMenu, auto_approve: bool, guard: bool) {
    for (index, on) in [(0, auto_approve), (1, guard)] {
        if let Some(item) = menu.itemAtIndex(index) {
            item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
        }
    }
}

#[cfg(test)]
mod default_model_tests {
    use super::*;

    #[test]
    fn new_chat_prefers_reported_quota_and_preserves_local_preferences() {
        let models = ["codex", "claude/default", "claude/sonnet", "ollama/model"]
            .map(|id| ModelChoice {
                id: id.into(),
                name: id.into(),
                efforts: Vec::new(),
                service_tiers: Vec::new(),
            });
        let has_quota = |available, model: Option<&ModelChoice>| {
            available == model.map(|model| model.id.as_str())
        };
        assert_eq!(
            new_chat_model(&models, Some("codex"), |model| has_quota(Some("claude/default"), model)),
            Some(1),
        );
        assert_eq!(
            new_chat_model(&models, Some("claude/default"), |model| has_quota(None, model)),
            None,
        );
        assert_eq!(
            new_chat_model(&models, None, |model| has_quota(Some("claude/sonnet"), model)),
            Some(2),
        );
        assert_eq!(new_chat_model(&models, Some("codex"), |_| false), Some(0));
        assert_eq!(new_chat_model(&models, Some("ollama/model"), |_| true), Some(3));
        assert_eq!(new_chat_model(&models, Some("ollama/missing"), |_| true), None);
    }
}
