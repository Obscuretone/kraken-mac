use super::*;
use crate::engine::{ProjectCodexEdit, ProjectCodexValues, ProjectMcpChange, ProjectMcpSetup, ProjectMcpTransport, ProjectPluginChange, ProjectPluginMode, ProjectPluginView, WebSearchMode};

const WEB_LABELS: [&str; 4] = ["Disabled", "Cached", "Indexed", "Live"];

struct Editor {
    alert: Retained<NSAlert>,
    model: Retained<NSTextField>,
    search: Retained<NSPopUpButton>,
    tokens: Retained<NSTextField>,
    mcp: Retained<NSPopUpButton>,
    mcp_changes: Vec<ProjectMcpChange>,
    plugins: Option<PluginEditor>,
}

struct PluginEditor {
    picker: Retained<NSPopUpButton>,
    choices: Vec<Option<ProjectPluginChange>>,
}

impl PluginEditor {
    fn new(mtm: MainThreadMarker, view: &ProjectPluginView, content: &NSView) -> Self {
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm), rect(175., 49., 358., 30.), false,
        );
        label(mtm, "Workspace plugin", rect(0., 55., 173., 20.), content);
        picker.setAccessibilityLabel(Some(&NSString::from_str("Workspace plugin")));
        if let Some(menu) = picker.menu() {
            menu.setAutoenablesItems(false);
        }
        let notice = view.notice.as_deref();
        let title = if notice.is_some() { "Plugin settings unavailable" }
            else if view.plugins.is_empty() { "No installed local plugins" } else { "Choose a plugin change" };
        picker.addItemWithTitle(&NSString::from_str(title));
        picker.setEnabled(notice.is_none() && !view.plugins.is_empty());
        let mut choices = vec![None];
        for plugin in &view.plugins {
            let id = &plugin.selection.id;
            let inherited = plugin.inherited.map_or("Provider default", plugin_state);
            let effective = plugin_state(plugin.effective);
            picker.addItemWithTitle(&NSString::from_str(&format!("{id} · Effective {effective} · Inherited {inherited}")));
            if let Some(item) = picker.itemAtIndex(choices.len() as isize) {
                item.setEnabled(false);
            }
            choices.push(None);
            for (mode, name, current) in [
                (ProjectPluginMode::Inherit, "Inherit", plugin.workspace.is_none()),
                (ProjectPluginMode::Enabled, "Enable", plugin.workspace == Some(true)),
                (ProjectPluginMode::Disabled, "Disable", plugin.workspace == Some(false)),
            ] {
                let current = if current { " (current)" } else { "" };
                picker.addItemWithTitle(&NSString::from_str(&format!("{name} {id}{current}")));
                choices.push(Some(ProjectPluginChange { selection: plugin.selection.clone(), mode }));
            }
        }
        if let [plugin] = view.plugins.as_slice() {
            let summary = format!("Effective {} · Inherited {}", plugin_state(plugin.effective),
                plugin.inherited.map_or("provider default", plugin_state));
            label(mtm, &summary, rect(178., 28., 352., 20.), content)
                .setTextColor(Some(&NSColor::secondaryLabelColor()));
        }
        let hint = notice.unwrap_or("New Codex chats use the setting after you save.");
        label(mtm, hint, rect(0., 7., 530., 20.), content)
            .setTextColor(Some(&NSColor::secondaryLabelColor()));
        content.addSubview(&picker);
        Self { picker, choices }
    }

    fn change(&self) -> Option<ProjectPluginChange> {
        usize::try_from(self.picker.indexOfSelectedItem()).ok().and_then(|index| self.choices.get(index)?.clone())
    }
}

fn plugin_state(enabled: bool) -> &'static str {
    if enabled { "On" } else { "Off" }
}

impl Editor {
    fn new(mtm: MainThreadMarker, project: &str, view: &ProjectCodexView) -> Self {
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("Workspace Codex Settings"));
        alert.setInformativeText(&NSString::from_str(&format!(
            "{project} · .codex/config.toml\nBlank fields inherit Codex defaults."
        )));
        let plugin_height = if view.plugin_settings.is_some() { 81. } else { 0. };
        let mcp_height = if view.mcp_servers.is_some() { 50. } else { 0. };
        let lower_rows = plugin_height + mcp_height;
        let width = if view.plugin_settings.is_some() { 532. } else { 426. };
        let content = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., width, 156. + lower_rows));
        let row = |name, effective: &str, y| {
            label(mtm, name, rect(0., y + 4., 173., 20.), &content);
            let text = label(mtm, &format!("Effective · {effective}"), rect(178., y - 17., 248., 17.), &content);
            text.setTextColor(Some(&NSColor::secondaryLabelColor()));
            text.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        };
        row("Default model", view.effective.model.as_deref().unwrap_or("Provider default"), 124. + lower_rows);
        let model = text_input(mtm, rect(178., 124. + lower_rows, 248., 25.));
        model.setAccessibilityLabel(Some(&NSString::from_str("Default model")));
        model.setPlaceholderString(Some(&NSString::from_str("Inherit")));
        model.setStringValue(&NSString::from_str(view.local.model.as_deref().unwrap_or("")));
        content.addSubview(&model);

        row("Web search", effective_web(view), 74. + lower_rows);
        let search = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm), rect(175., 71. + lower_rows, 254., 30.), false,
        );
        search.setAccessibilityLabel(Some(&NSString::from_str("Web search")));
        search.addItemWithTitle(&NSString::from_str("Inherit"));
        if let Some(menu) = search.menu() {
            menu.setAutoenablesItems(false);
        }
        for (index, (mode, title)) in WebSearchMode::ALL.into_iter().zip(WEB_LABELS).enumerate() {
            let allowed = view.allowed_web.contains(&mode);
            let item_title = if allowed { title.to_owned() } else { format!("{title} (blocked by policy)") };
            search.addItemWithTitle(&NSString::from_str(&item_title));
            if let Some(item) = search.itemAtIndex(index as isize + 1) {
                item.setEnabled(allowed);
            }
            if view.local.web_search == Some(mode) {
                search.selectItemAtIndex(index as isize + 1);
            }
        }
        content.addSubview(&search);

        row("Auto-compact at", &effective_tokens(view), 24. + lower_rows);
        let tokens = text_input(mtm, rect(178., 24. + lower_rows, 150., 25.));
        tokens.setAccessibilityLabel(Some(&NSString::from_str("Auto-compaction token limit")));
        tokens.setPlaceholderString(Some(&NSString::from_str("Inherit")));
        let local_limit = view.local.compaction_tokens.map_or_else(String::new, |limit| limit.to_string());
        tokens.setStringValue(&NSString::from_str(&local_limit));
        content.addSubview(&tokens);
        label(mtm, "tokens", rect(337., 28. + lower_rows, 75., 20.), &content);

        let mcp = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm), rect(175., 21. + plugin_height, 254., 30.), false,
        );
        let mut mcp_changes = Vec::new();
        if let Some(servers) = &view.mcp_servers {
            label(mtm, "Workspace MCP server", rect(0., 28. + plugin_height, 173., 20.), &content);
            mcp.setAccessibilityLabel(Some(&NSString::from_str("Workspace MCP server")));
            mcp.addItemWithTitle(&NSString::from_str(if servers.is_empty() {
                "No configured servers"
            } else {
                "Leave connections unchanged"
            }));
            mcp.setEnabled(!servers.is_empty());
            for server in servers {
                for enabled in [true, false] {
                    let action = if enabled { "Enable" } else { "Disable" };
                    let current = if enabled == server.enabled { " (current)" } else { "" };
                    mcp.addItemWithTitle(&NSString::from_str(&format!("{action} {}{current}", server.name)));
                    mcp_changes.push(ProjectMcpChange {
                        server: server.name.clone(), enabled, revision: server.revision.clone(),
                    });
                }
            }
            content.addSubview(&mcp);
        }
        let plugins = view.plugin_settings.as_ref().map(|settings| PluginEditor::new(mtm, settings, &content));
        alert.setAccessoryView(Some(&content));
        alert.addButtonWithTitle(&NSString::from_str("Save"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        if view.mcp_setup_available {
            alert.addButtonWithTitle(&NSString::from_str("Add MCP Server…"));
        }
        Self { alert, model, search, tokens, mcp, mcp_changes, plugins }
    }

    fn values(&self) -> Option<ProjectCodexValues> {
        let model = self.model.stringValue().to_string();
        let model = model.trim();
        if model.len() > 160 || model.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return None;
        }
        let tokens = self.tokens.stringValue().to_string();
        let compaction_tokens = if tokens.trim().is_empty() { None } else {
            Some(tokens.trim().parse::<i64>().ok().filter(|value| *value > 0)?)
        };
        let web_search = self.search.indexOfSelectedItem().checked_sub(1)
            .and_then(|index| usize::try_from(index).ok()).and_then(|index| WebSearchMode::ALL.get(index).copied());
        Some(ProjectCodexValues { model: (!model.is_empty()).then(|| model.into()), web_search, compaction_tokens })
    }

    fn mcp_change(&self) -> Option<ProjectMcpChange> {
        let index = usize::try_from(self.mcp.indexOfSelectedItem().checked_sub(1)?).ok()?;
        self.mcp_changes.get(index).cloned()
    }
}

impl Controller {
    pub(super) fn edit_project_codex(&self, workspace: PathBuf, view: ProjectCodexView) {
        let project = workspace.file_name().unwrap_or(workspace.as_os_str()).to_string_lossy();
        let editor = Editor::new(self.mtm(), &project, &view);
        let mut mcp_setup: Option<ProjectMcpSetup> = None;
        loop {
            let response = editor.alert.runModal();
            if response == NSAlertThirdButtonReturn && view.mcp_setup_available {
                let button = editor.alert.buttons().objectAtIndex(2);
                if mcp_setup.take().is_some() {
                    editor.alert.setInformativeText(&NSString::from_str(&format!("{project} · .codex/config.toml\nBlank fields inherit Codex defaults.")));
                    button.setTitle(&NSString::from_str("Add MCP Server…"));
                } else {
                    let names = view.mcp_servers.iter().flatten().map(|server| server.name.as_str()).collect::<Vec<_>>();
                    if let Some(setup) = new_mcp_server(self.mtm(), &project, &names) {
                        editor.alert.setInformativeText(&NSString::from_str(&format!("{project} · .codex/config.toml\nSave to add and enable {} for this workspace.", setup.name)));
                        button.setTitle(&NSString::from_str("Remove Pending Server"));
                        mcp_setup = Some(setup);
                    }
                }
                continue;
            }
            if response != NSAlertFirstButtonReturn {
                break;
            }
            let Some(values) = editor.values() else {
                editor.alert.setInformativeText(&NSString::from_str("Enter a model ID and a positive whole token limit, or leave either field blank."));
                continue;
            };
            self.update(|state| {
                if state.projects.current() == workspace && !state.waiting && state.connected {
                    state.waiting = state.request(Action::ProjectCodexSettings {
                        workspace, edit: Some(ProjectCodexEdit {
                            revision: view.revision, values, mcp: editor.mcp_change(), mcp_setup,
                            plugin: editor.plugins.as_ref().and_then(PluginEditor::change),
                        }), include_plugins: view.plugin_settings.is_some(), reply: None,
                    }, "Saving workspace Codex settings…");
                }
            });
            break;
        }
    }
}

fn new_mcp_server(mtm: MainThreadMarker, project: &str, names: &[&str]) -> Option<ProjectMcpSetup> {
    let chooser = NSAlert::new(mtm);
    chooser.setMessageText(&NSString::from_str("Add a Workspace MCP Server"));
    chooser.setInformativeText(&NSString::from_str(&format!("Choose how Codex connects to this server in {project}.")));
    chooser.addButtonWithTitle(&NSString::from_str("HTTP Endpoint"));
    chooser.addButtonWithTitle(&NSString::from_str("Local Command"));
    chooser.addButtonWithTitle(&NSString::from_str("Cancel"));
    let http = match chooser.runModal() {
        response if response == NSAlertFirstButtonReturn => true,
        response if response == NSAlertSecondButtonReturn => false,
        _ => return None,
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(if http { "HTTP MCP Server" } else { "Local MCP Server" }));
    alert.setInformativeText(&NSString::from_str(&format!("Workspace · {project}\nCodex connects after you save the workspace settings.")));
    let content = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 485., 172.));
    let field = |title, placeholder, y| {
        label(mtm, title, rect(0., y + 3., 142., 20.), &content);
        let field = text_input(mtm, rect(150., y, 335., 25.));
        field.setAccessibilityLabel(Some(&NSString::from_str(title)));
        field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
        content.addSubview(&field);
        field
    };
    let name = field("Server name", "example-server", 142.);
    let endpoint = field(if http { "Endpoint URL" } else { "Executable" }, if http { "https://example.com/mcp" } else { "/path/to/server" }, 102.);
    let token = http.then(|| {
        let token = field("Bearer token variable", "Optional, e.g. MCP_TOKEN", 62.);
        label(mtm, "Use an environment variable name. Leave blank for OAuth or public servers.", rect(0., 31., 485., 20.), &content)
            .setTextColor(Some(&NSColor::secondaryLabelColor()));
        token
    });
    let args = (!http).then(|| {
        label(mtm, "Arguments", rect(0., 70., 142., 20.), &content);
        label(mtm, "One per line", rect(0., 49., 142., 18.), &content).setTextColor(Some(&NSColor::secondaryLabelColor()));
        let frame = rect(0., 0., 335., 81.);
        let view = NSTextView::initWithFrame(NSTextView::alloc(mtm), frame);
        view.setRichText(false);
        view.setAccessibilityLabel(Some(&NSString::from_str("Arguments, one per line")));
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(150., 8., 335., 81.));
        scroll.setHasVerticalScroller(true);
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll.setDocumentView(Some(&view));
        content.addSubview(&scroll);
        view
    });
    alert.setAccessoryView(Some(&content));
    alert.addButtonWithTitle(&NSString::from_str("Continue"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    while alert.runModal() == NSAlertFirstButtonReturn {
        let name = name.stringValue().to_string().trim().to_owned();
        let endpoint = endpoint.stringValue().to_string().trim().to_owned();
        let transport = if let Some(token) = &token {
            let token = token.stringValue().to_string().trim().to_owned();
            ProjectMcpTransport::Http { url: endpoint, bearer_token_env_var: (!token.is_empty()).then_some(token) }
        } else {
            let args = args.as_ref().expect("local command argument editor").string().to_string();
            ProjectMcpTransport::Stdio { command: endpoint, args: args.lines().map(str::to_owned).collect() }
        };
        let setup = ProjectMcpSetup { name, transport };
        let validation = if names.contains(&setup.name.as_str()) {
            Err("An MCP server with that name is already configured. Choose a different name.")
        } else {
            setup.validate()
        };
        match validation {
            Ok(()) => return Some(setup),
            Err(error) => alert.setInformativeText(&NSString::from_str(error)),
        }
    }
    None
}

pub(super) fn saved_summary(view: &ProjectCodexView) -> String {
    let mut lines = vec![
        format!("Effective model · {}", view.effective.model.as_deref().unwrap_or("Provider default")),
        format!("Effective Web search · {}", effective_web(view)),
        format!("Effective auto-compaction threshold · {}", effective_tokens(view)),
    ];
    if view.local.model.as_ref().is_some_and(|model| view.effective.model.as_ref() != Some(model))
        || view.local.web_search.is_some_and(|mode| view.effective.web_search != Some(mode))
        || view.local.compaction_tokens.is_some_and(|tokens| view.effective.compaction_tokens != Some(tokens))
    {
        lines.push("Codex returned different effective values for one or more settings saved in this project.".into());
    }
    if let Some(change) = &view.mcp_saved {
        let state = if change.enabled { "Enabled" } else { "Disabled" };
        lines.push(format!("{state} {} for this workspace. Codex refreshes loaded chats for their next turn.", change.server));
    }
    if let Some(name) = &view.mcp_added {
        lines.push(format!("Added {name} to this workspace. Open MCP Servers to check its connection."));
    }
    if let Some(change) = &view.plugin_saved {
        let action = match change.mode {
            ProjectPluginMode::Inherit => "Restored inheritance for",
            ProjectPluginMode::Enabled => "Enabled",
            ProjectPluginMode::Disabled => "Disabled",
        };
        let id = &change.selection.id;
        let effective = view.plugin_settings.as_ref().and_then(|settings|
            settings.plugins.iter().find(|plugin| &plugin.selection.id == id));
        lines.push(format!("{action} {id} in this workspace.{} New Codex chats use this setting.",
            effective.map_or_else(String::new, |plugin| format!(" Effective state is {}.", plugin_state(plugin.effective)))));
    }
    lines.join("\n\n")
}

fn effective_web(view: &ProjectCodexView) -> &'static str {
    view.effective.web_search.and_then(|mode| WebSearchMode::ALL.iter().position(|option| *option == mode))
        .map_or("Provider default", |index| WEB_LABELS[index])
}

fn effective_tokens(view: &ProjectCodexView) -> String {
    view.effective.compaction_tokens.map_or_else(|| "Model default".into(), |limit| format!("{limit} tokens"))
}
