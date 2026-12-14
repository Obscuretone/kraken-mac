use super::*;
use crate::engine::{PluginCatalogue, PluginCommand, PluginResult};

impl State {
    pub(super) fn request_plugins(&mut self, workspace: PathBuf, command: PluginCommand) {
        if self.plugin_workspace.is_some() || self.projects.current() != workspace {
            return;
        }
        let status = if matches!(command, PluginCommand::Catalogue) {
            "Reading Codex plugins…"
        } else {
            "Updating Codex profile plugins…"
        };
        if self.request(
            Action::Plugins {
                workspace: workspace.clone(),
                command,
                reply: None,
            },
            status,
        ) {
            self.plugin_workspace = Some(workspace);
        }
    }
}

impl Controller {
    pub(super) fn show_plugins(&self, workspace: PathBuf, result: PluginResult) {
        if !self
            .ivars()
            .0
            .borrow()
            .as_ref()
            .is_some_and(|state| state.projects.current() == workspace)
        {
            return;
        }
        let mtm = self.mtm();
        let (details, choices) = match result {
            Ok(catalogue) => plugin_choices(catalogue, &workspace),
            Err(message) => (message, Vec::new()),
        };
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str("Codex Plugins"));
        alert.setInformativeText(&NSString::from_str(
            "These changes apply to this Codex profile. Open a new chat to use the updated plugins.",
        ));
        let accessory = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., 590., 290.));
        let preview = scroll_preview(mtm, &details, 590., 250., &NSFont::systemFontOfSize(13.));
        preview.setFrame(rect(0., 40., 590., 250.));
        accessory.addSubview(&preview);
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(0., 2., 480., 31.),
            false,
        );
        picker.setAccessibilityLabel(Some(&NSString::from_str("Codex plugin action")));
        for (label, _, _) in &choices {
            picker.addItemWithTitle(&NSString::from_str(label));
        }
        if !choices.is_empty() {
            accessory.addSubview(&picker);
        }
        alert.setAccessoryView(Some(&accessory));
        alert.addButtonWithTitle(&NSString::from_str("Close"));
        alert.addButtonWithTitle(&NSString::from_str("Workspace Catalogue"));
        if !choices.is_empty() {
            alert.addButtonWithTitle(&NSString::from_str("Review Change…"));
        }
        let response = alert.runModal();
        if response == NSAlertSecondButtonReturn {
            self.update(|state| {
                if state.projects.current() == workspace {
                    state.request(
                        Action::InspectInventory {
                            workspace,
                            kind: Inventory::Plugins,
                        },
                        "Reading the workspace plugin catalogue…",
                    );
                }
            });
            return;
        }
        if response != NSAlertThirdButtonReturn {
            self.update(|state| {
                state.status(if state.streaming() {
                    "Working…"
                } else {
                    "Ready"
                })
            });
            return;
        }
        let Some((label, detail, command)) = usize::try_from(picker.indexOfSelectedItem())
            .ok()
            .and_then(|index| choices.into_iter().nth(index))
        else {
            return;
        };
        let confirm = NSAlert::new(mtm);
        confirm.setMessageText(&NSString::from_str(&format!("{label}?")));
        confirm.setInformativeText(&NSString::from_str(&detail));
        confirm.addButtonWithTitle(&NSString::from_str("Cancel"));
        let title = match command {
            PluginCommand::Register(_) => "Register Marketplace",
            PluginCommand::Install(_) => "Install Plugin",
            PluginCommand::Remove(_) => "Remove Plugin",
            PluginCommand::Catalogue => return,
        };
        confirm.addButtonWithTitle(&NSString::from_str(title));
        if confirm.runModal() == NSAlertSecondButtonReturn {
            self.update(|state| state.request_plugins(workspace, command));
        } else {
            self.update(|state| {
                state.status(if state.streaming() {
                    "Working…"
                } else {
                    "Ready"
                })
            });
        }
    }
}

fn plugin_choices(
    catalogue: PluginCatalogue,
    workspace: &Path,
) -> (String, Vec<(String, String, PluginCommand)>) {
    let mut sections = Vec::new();
    let mut choices = Vec::new();
    if catalogue.changed {
        sections.push("Codex confirmed the profile change.".into());
    }
    if let Some(notice) = catalogue.workspace_notice {
        sections.push(notice);
    }
    if let Some(registration) = catalogue.workspace_marketplace {
        sections.push(format!(
            "Workspace marketplace available to register\n{}\n{}",
            registration.name,
            workspace.display()
        ));
        choices.push((
            format!("Register {}", registration.name),
            format!(
                "Add this workspace marketplace to the Codex profile?\n\n{}",
                workspace.display()
            ),
            PluginCommand::Register(registration),
        ));
    }
    for plugin in catalogue.plugins {
        let state = if plugin.installed {
            "Installed"
        } else if plugin.can_install {
            "Available"
        } else {
            "Unavailable"
        };
        let version = plugin.version.as_deref().unwrap_or("Unknown");
        sections.push(format!(
            "{}\n{state} · Version {version}\nMarketplace: {}\nPlugin source: {}",
            plugin.selection.id,
            plugin.marketplace.display(),
            plugin.source.display()
        ));
        let action = if plugin.installed {
            "Remove"
        } else if plugin.can_install {
            "Install"
        } else {
            continue;
        };
        let label = format!("{action} {}", plugin.selection.id);
        let detail = format!(
            "{action} this plugin for the Codex profile?\n\nVersion {version}\nMarketplace: {}\nPlugin source: {}",
            plugin.marketplace.display(),
            plugin.source.display()
        );
        let command = if plugin.installed {
            PluginCommand::Remove(plugin.selection)
        } else {
            PluginCommand::Install(plugin.selection)
        };
        choices.push((label, detail, command));
    }
    if sections.is_empty() {
        sections.push("No local plugins are registered for this profile.".into());
    }
    (sections.join("\n\n"), choices)
}
