use super::*;
use crate::engine::{
    AppAccountAction, AppAccountView, AppActivationCommand, AppActivationView, AppInventory,
    AppInventoryQuery, AppInventoryResult, AppInventoryScope, chatgpt_app_url,
};

impl State {
    fn app_inventory_scope(&self) -> AppInventoryScope {
        AppInventoryScope {
            workspace: self.projects.current().to_owned(),
            thread: self
                .active_thread
                .clone()
                .filter(|id| !claude_store::is_thread(id)),
        }
    }

    pub(super) fn open_app_inventory(&mut self) {
        self.request_app_inventory(self.app_inventory_scope(), AppInventoryQuery::default());
    }

    fn request_app_inventory(&mut self, scope: AppInventoryScope, query: AppInventoryQuery) {
        if self.app_inventory_pending.is_some() || scope != self.app_inventory_scope() {
            return;
        }
        let status = match &query.activation {
            Some(AppActivationCommand::Apply { .. }) => "Updating the Codex profile…",
            Some(AppActivationCommand::Review { .. }) => "Checking the installed app…",
            None if matches!(&query.account, Some(AppAccountAction::Open { .. })) => {
                "Checking the Codex app directory…"
            }
            None => "Reading Connected Apps…",
        };
        if self.request(
            Action::AppInventory {
                scope: scope.clone(),
                query: query.clone(),
                reply: None,
            },
            status,
        ) {
            self.app_inventory_pending = Some((scope, query));
        }
    }

    pub(super) fn receive_app_inventory(
        &mut self,
        scope: AppInventoryScope,
        result: AppInventoryResult,
    ) -> Option<Dialog> {
        if self
            .app_inventory_pending
            .as_ref()
            .is_none_or(|(requested, _)| *requested != scope)
        {
            return None;
        }
        let (_, query) = self.app_inventory_pending.take()?;
        (self.app_inventory_scope() == scope).then_some(Dialog::AppInventory {
            scope,
            result,
            cursor: query.cursor,
        })
    }
}

impl Controller {
    pub(super) fn show_app_inventory(
        &self,
        scope: AppInventoryScope,
        result: AppInventoryResult,
        cursor: Option<String>,
    ) {
        if !self
            .ivars()
            .0
            .borrow()
            .as_ref()
            .is_some_and(|state| state.app_inventory_scope() == scope)
        {
            return;
        }
        let mtm = self.mtm();
        let title = if scope.thread.is_some() {
            "Connected Apps · Codex Chat"
        } else {
            "Connected Apps · Codex Profile"
        };
        let mut view = match result {
            Ok(view) => view,
            Err(error) => {
                read_alert(mtm, title, &error, false).runModal();
                self.update(|state| {
                    if state.app_inventory_scope() == scope {
                        state.status(if state.streaming() {
                            "Working…"
                        } else {
                            "Ready"
                        });
                    }
                });
                return;
            }
        };
        if let Some(activation) = view.activation.take() {
            if let Some(query) = self.show_app_activation(activation, scope.thread.is_some()) {
                self.update(|state| state.request_app_inventory(scope, query));
            } else {
                self.finish_apps_dialog(&scope);
            }
            return;
        }
        if let Some(AppAccountView::Handoff { name, url }) = &view.account {
            self.show_app_account_handoff(scope, cursor, name, url.as_deref());
            return;
        }
        let later_page = cursor.is_some();
        let text = app_inventory_text(&view, later_page);
        let alert = read_alert(mtm, title, &text, false);
        let mut choices = Vec::new();
        if view.needs_load {
            alert.addButtonWithTitle(&NSString::from_str("Load Chat Apps"));
            choices.push(AppInventoryQuery {
                load_chat: true,
                ..AppInventoryQuery::default()
            });
        } else {
            if let Some(cursor) = view.next_cursor {
                alert.addButtonWithTitle(&NSString::from_str("Next Directory Page"));
                choices.push(AppInventoryQuery {
                    cursor: Some(cursor),
                    ..AppInventoryQuery::default()
                });
            }
            if later_page {
                alert.addButtonWithTitle(&NSString::from_str("First Directory Page"));
                choices.push(AppInventoryQuery::default());
            }
        }
        let managed: Vec<_> = view
            .apps
            .iter()
            .filter_map(|app| {
                let id = app.id.as_ref().filter(|id| id.as_str() != "_default")?;
                (view.notice.is_none() && app.runtime.is_some())
                    .then_some((id.as_str(), app.name.as_str()))
            })
            .collect();
        let manage_button = if managed.is_empty() {
            None
        } else {
            alert.addButtonWithTitle(&NSString::from_str("Manage Profile App…"));
            Some(NSAlertFirstButtonReturn + 1 + choices.len() as isize)
        };
        let directory: Vec<_> = view
            .apps
            .iter()
            .filter_map(|app| {
                let id = app.id.as_deref().filter(|id| *id != "_default")?;
                (app.directory.is_some()
                    && view.notice.is_none()
                    && matches!(view.account, Some(AppAccountView::Available)))
                .then_some((id, app.name.as_str()))
            })
            .collect();
        let account_button = if directory.is_empty() {
            None
        } else {
            alert.addButtonWithTitle(&NSString::from_str("App Account Settings…"));
            Some(
                NSAlertFirstButtonReturn
                    + 1
                    + choices.len() as isize
                    + isize::from(manage_button.is_some()),
            )
        };
        let response = alert.runModal();
        let query = if Some(response) == manage_button {
            choose_app(mtm, &managed, "Manage a Codex Profile App", "Installed app").map(
                |(id, _)| AppInventoryQuery {
                    activation: Some(AppActivationCommand::Review { id }),
                    ..AppInventoryQuery::default()
                },
            )
        } else if Some(response) == account_button {
            choose_app(mtm, &directory, "Manage a ChatGPT App Account", "Directory app")
                .and_then(|(id, name)| {
                    let alert = NSAlert::new(mtm);
                    alert.setMessageText(&NSString::from_str(&format!("Open ChatGPT for {name}?")));
                    alert.setInformativeText(&NSString::from_str(&format!(
                        "{id}\n\nUse ChatGPT to connect or disconnect an account. Check that the browser is signed in to your intended ChatGPT account and workspace."
                    )));
                    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                    alert.addButtonWithTitle(&NSString::from_str("Open in Browser"));
                    (alert.runModal() == NSAlertSecondButtonReturn).then_some(AppInventoryQuery {
                        cursor,
                        account: Some(AppAccountAction::Open { id }),
                        ..AppInventoryQuery::default()
                    })
                })
        } else {
            response
                .checked_sub(NSAlertFirstButtonReturn + 1)
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| choices.into_iter().nth(index))
        };
        self.update(|state| {
            if let Some(query) = query {
                state.request_app_inventory(scope, query);
            } else if state.app_inventory_scope() == scope {
                state.status(if state.streaming() {
                    "Working…"
                } else {
                    "Ready"
                });
            }
        });
    }

    fn show_app_account_handoff(
        &self,
        scope: AppInventoryScope,
        cursor: Option<String>,
        name: &str,
        url: Option<&str>,
    ) {
        let opened = url
            .and_then(chatgpt_app_url)
            .and_then(|url| NSURL::URLWithString(&NSString::from_str(url)))
            .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url));
        let mut text = if opened {
            format!("Opened the ChatGPT page for {name}.")
        } else {
            format!("A ChatGPT app page could not be opened for {name}.")
        };
        text.push_str("\n\nIn ChatGPT, open Settings → Plugins and select the app. Use Connected accounts or Connection to manage your account. Return here to refresh the status.");
        let alert = read_alert(self.mtm(), "ChatGPT App Account", &text, false);
        alert.addButtonWithTitle(&NSString::from_str("Refresh Connected Apps"));
        if alert.runModal() == NSAlertSecondButtonReturn {
            self.update(|state| {
                state.request_app_inventory(
                    scope,
                    AppInventoryQuery {
                        cursor,
                        account: Some(AppAccountAction::Refresh),
                        ..AppInventoryQuery::default()
                    },
                )
            });
        } else {
            self.finish_apps_dialog(&scope);
        }
    }

    fn finish_apps_dialog(&self, scope: &AppInventoryScope) {
        self.update(|state| {
            if &state.app_inventory_scope() == scope {
                state.status(if state.streaming() {
                    "Working…"
                } else {
                    "Ready"
                });
            }
        });
    }

    fn show_app_activation(
        &self,
        state: AppActivationView,
        chat_scope: bool,
    ) -> Option<AppInventoryQuery> {
        let mtm = self.mtm();
        match state {
            AppActivationView::Review {
                token,
                id,
                name,
                enable,
            } => {
                let verb = if enable { "Enable" } else { "Disable" };
                let alert = NSAlert::new(mtm);
                alert.setMessageText(&NSString::from_str(&format!("{verb} {name}?")));
                alert.setInformativeText(&NSString::from_str(&format!(
                    "{id}\n\nThis changes the Codex profile. Workspace and tool policies still apply."
                )));
                alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                alert.addButtonWithTitle(&NSString::from_str(&format!("{verb} App")));
                (alert.runModal() == NSAlertSecondButtonReturn).then_some(AppInventoryQuery {
                    activation: Some(AppActivationCommand::Apply { review: token }),
                    ..AppInventoryQuery::default()
                })
            }
            AppActivationView::Applied {
                name,
                profile,
                chat,
            } => {
                let summarize = |enabled, callable| {
                    let enabled = if enabled { "Enabled" } else { "Disabled" };
                    let callable = if callable {
                        "Callable"
                    } else {
                        "Unavailable to Codex"
                    };
                    format!("{enabled} · {callable}")
                };
                let mut text = format!(
                    "{name}\nCodex profile · {}",
                    summarize(profile.enabled, profile.callable)
                );
                if chat_scope {
                    let chat = chat.map_or_else(
                        || "Runtime unavailable".into(),
                        |runtime| summarize(runtime.enabled, runtime.callable),
                    );
                    text.push_str(&format!("\nSelected chat · {chat}"));
                }
                text.push_str(
                    "\n\nNew chats use the profile setting and their workspace policies.",
                );
                let alert = read_alert(mtm, "Codex App Setting Saved", &text, false);
                alert.addButtonWithTitle(&NSString::from_str("Back to Connected Apps"));
                (alert.runModal() == NSAlertSecondButtonReturn).then(AppInventoryQuery::default)
            }
        }
    }
}

fn choose_app<'a>(
    mtm: MainThreadMarker,
    apps: &[(&str, &'a str)],
    title: &str,
    label: &str,
) -> Option<(String, &'a str)> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(0., 0., 420., 30.),
        false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str(label)));
    for (id, name) in apps {
        let text = if id == name {
            name.to_string()
        } else {
            format!("{name} · {id}")
        };
        picker.addItemWithTitle(&NSString::from_str(&text));
    }
    alert.setAccessoryView(Some(&picker));
    alert.addButtonWithTitle(&NSString::from_str("Review Change"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if alert.runModal() != NSAlertFirstButtonReturn {
        return None;
    }
    let index = usize::try_from(picker.indexOfSelectedItem()).ok()?;
    apps.get(index).map(|(id, name)| (id.to_string(), *name))
}

fn app_inventory_text(view: &AppInventory, later_page: bool) -> String {
    let mut sections = Vec::new();
    if let Some(notice) = &view.notice {
        sections.push(notice.clone());
    }
    if !view.needs_load {
        if !view.directory_available {
            sections.push("Codex did not return a usable app directory.".into());
        }
        if !view.runtime_available {
            sections.push("Codex did not return a usable installed-app snapshot.".into());
        }
        if view.next_cursor.is_some() || later_page {
            sections.push(
                "Directory results are paged. Installed app states are shown on each page.".into(),
            );
        }
        if view.apps.is_empty() && sections.is_empty() {
            sections.push("Codex reported an empty directory and installed-app snapshot.".into());
        }
    }
    for app in &view.apps {
        let directory = app.directory.as_ref().map_or_else(
            || {
                if view.directory_available {
                    "Directory · No entry on this page".into()
                } else {
                    "Directory · Unavailable".into()
                }
            },
            |reported| {
                let access = if reported.accessible {
                    "Accessible"
                } else {
                    "Inaccessible"
                };
                let setting = if reported.enabled {
                    "Enabled"
                } else {
                    "Disabled"
                };
                format!("Directory · {access} · {setting}")
            },
        );
        let runtime = app.runtime.as_ref().map_or_else(
            || {
                if view.runtime_available {
                    "Installed runtime · No entry".into()
                } else {
                    "Installed runtime · Unavailable".into()
                }
            },
            |reported| {
                let setting = if reported.enabled {
                    "Enabled"
                } else {
                    "Disabled"
                };
                let availability = if reported.callable {
                    "Callable"
                } else {
                    "Unavailable to Codex"
                };
                format!("Installed runtime · {setting} · {availability}")
            },
        );
        let mut text = format!("{}\n{directory}\n{runtime}", app.name);
        if !app.description.is_empty() {
            text.push('\n');
            text.push_str(&app.description);
        }
        sections.push(text);
    }
    sections.join("\n\n")
}
