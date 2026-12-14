use super::*;
use crate::engine::{
    McpLoginCommand, McpLoginReply, McpLoginResult, McpLoginScope, McpLoginServer, McpLoginStatus,
};
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct WindowMcpLogin {
    inventory: Option<McpLoginScope>,
    attempt: Option<Attempt>,
    timer: Option<Retained<NSTimer>>,
}

struct Attempt {
    scope: McpLoginScope,
    request: String,
    next_poll: Option<Instant>,
    expires: Instant,
}

impl State {
    fn mcp_login_scope(&self) -> McpLoginScope {
        McpLoginScope {
            workspace: self.projects.current().to_owned(),
            thread: self
                .active_thread
                .clone()
                .filter(|id| !claude_store::is_thread(id)),
        }
    }

    pub(super) fn open_mcp_inventory(&mut self) {
        self.request_mcp_inventory(McpLoginCommand::Inventory);
    }

    fn request_mcp_inventory(&mut self, command: McpLoginCommand) {
        if !self.connected || self.waiting {
            return;
        }
        let scope = self.mcp_login_scope();
        if self.request(
            Action::McpLogin {
                scope: scope.clone(),
                command,
                reply: None,
            },
            "Reading Codex MCP servers…",
        ) {
            self.mcp_oauth.inventory = Some(scope);
            self.waiting = true;
        }
    }

    fn mcp_login_begin(&mut self, scope: McpLoginScope, server: McpLoginServer) {
        if !self.connected || self.mcp_oauth.attempt.is_some() || self.mcp_login_scope() != scope {
            return;
        }
        let request = NSUUID::UUID().UUIDString().to_string();
        let command = McpLoginCommand::Begin {
            request: request.clone(),
            server,
        };
        if self.request(
            Action::McpLogin {
                scope: scope.clone(),
                command,
                reply: None,
            },
            "Preparing MCP sign-in…",
        ) {
            self.mcp_oauth.attempt = Some(Attempt {
                scope,
                request,
                next_poll: None,
                expires: Instant::now() + Duration::from_secs(24),
            });
        }
    }

    pub(super) fn forget_mcp_login(&mut self) {
        if let Some(timer) = self.mcp_oauth.timer.take() {
            timer.invalidate();
        }
        if let Some(attempt) = self.mcp_oauth.attempt.take()
            && let Some(engine) = &self.engine
        {
            let _ = engine.send(Action::McpLogin {
                scope: attempt.scope,
                command: McpLoginCommand::Forget {
                    request: attempt.request,
                },
                reply: None,
            });
        }
    }

    pub(super) fn arm_mcp_login_timer(&mut self, controller: &Controller) {
        if self.mcp_oauth.attempt.is_none() {
            if let Some(timer) = self.mcp_oauth.timer.take() {
                timer.invalidate();
            }
        } else if self.mcp_oauth.timer.is_none() {
            self.mcp_oauth.timer = Some(unsafe {
                let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                    1.0,
                    controller,
                    sel!(windowTimerFired:),
                    None,
                    true,
                );
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
                timer
            });
        }
    }

    pub(super) fn clear_mcp_login(&mut self) {
        self.mcp_oauth.inventory = None;
        self.forget_mcp_login();
    }

    pub(super) fn poll_mcp_login(&mut self) {
        let Some(attempt) = &self.mcp_oauth.attempt else {
            return;
        };
        if !self.connected || self.mcp_login_scope() != attempt.scope {
            self.forget_mcp_login();
            return;
        }
        let now = Instant::now();
        if attempt.expires <= now {
            self.forget_mcp_login();
            self.status("MCP sign-in expired. Reopen MCP Servers to try again.");
            return;
        }
        if attempt.next_poll.is_none_or(|next| now < next) {
            return;
        }
        let scope = attempt.scope.clone();
        let command = McpLoginCommand::Status {
            request: attempt.request.clone(),
        };
        if self.engine.as_ref().is_some_and(|engine| {
            engine
                .send(Action::McpLogin {
                    scope,
                    command,
                    reply: None,
                })
                .is_ok()
        }) && let Some(attempt) = &mut self.mcp_oauth.attempt
        {
            attempt.next_poll = None;
        }
    }

    pub(super) fn mcp_login_update(
        &mut self,
        scope: McpLoginScope,
        command: McpLoginCommand,
        result: McpLoginResult,
    ) -> Option<Dialog> {
        if matches!(command, McpLoginCommand::Forget { .. }) {
            return None;
        }
        if matches!(
            command,
            McpLoginCommand::Inventory | McpLoginCommand::LoadConnections
        ) {
            if self.mcp_oauth.inventory.as_ref() != Some(&scope) {
                return None;
            }
            self.mcp_oauth.inventory = None;
            self.waiting = false;
            if scope != self.mcp_login_scope() {
                return None;
            }
            return match result {
                Ok(McpLoginReply::Inventory {
                    text,
                    servers,
                    needs_load,
                }) => Some(Dialog::McpInventory {
                    scope,
                    text,
                    servers,
                    needs_load,
                }),
                Err(error) => {
                    self.status(&error);
                    None
                }
                _ => None,
            };
        }
        let request = match command {
            McpLoginCommand::Begin { request, .. } | McpLoginCommand::Status { request } => request,
            _ => return None,
        };
        if self.mcp_login_scope() != scope {
            return None;
        }
        let attempt = self
            .mcp_oauth
            .attempt
            .as_mut()
            .filter(|attempt| attempt.request == request && attempt.scope == scope)?;
        match result {
            Ok(McpLoginReply::Started { url }) => {
                let opened = url.is_valid()
                    && NSURL::URLWithString(&NSString::from_str(url.as_str()))
                        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url));
                if opened {
                    self.status("Complete MCP sign-in in your browser.");
                    let now = Instant::now();
                    if let Some(attempt) = &mut self.mcp_oauth.attempt {
                        attempt.next_poll = Some(now + Duration::from_secs(1));
                        attempt.expires = now + Duration::from_secs(92);
                    }
                } else {
                    self.forget_mcp_login();
                    self.status("Could not open a browser for MCP sign-in.");
                }
            }
            Ok(McpLoginReply::Status {
                status: McpLoginStatus::Waiting,
            }) => {
                attempt.next_poll = Some(Instant::now() + Duration::from_secs(1));
            }
            Ok(McpLoginReply::Status {
                status: McpLoginStatus::Authorized,
            }) => {
                self.mcp_oauth.attempt = None;
                self.status("MCP sign-in completed.");
                self.open_mcp_inventory();
            }
            Ok(McpLoginReply::Status { status }) => {
                self.mcp_oauth.attempt = None;
                self.status(if status == McpLoginStatus::Expired {
                    "MCP sign-in expired."
                } else {
                    "MCP sign-in did not complete."
                });
            }
            Err(error) => {
                self.forget_mcp_login();
                self.status(&error);
            }
            _ => {}
        }
        None
    }
}

impl Controller {
    pub(super) fn show_mcp_inventory(
        &self,
        scope: McpLoginScope,
        text: &str,
        servers: Vec<McpLoginServer>,
        needs_load: bool,
    ) {
        let active = {
            let data = self.ivars().0.borrow();
            let Some(state) = data
                .as_ref()
                .filter(|state| state.mcp_login_scope() == scope)
            else {
                return;
            };
            state.mcp_oauth.attempt.is_some()
        };
        let alert = read_alert(self.mtm(), "Codex MCP Servers", text, false);
        if needs_load {
            alert.addButtonWithTitle(&NSString::from_str("Load Connections"));
        } else if scope.thread.is_none() {
            alert.setInformativeText(&NSString::from_str(
                "Open a Codex chat to sign in to a configured server.",
            ));
        } else if active {
            alert.setInformativeText(&NSString::from_str(
                "Complete sign-in in your browser or stop waiting here.",
            ));
            alert.addButtonWithTitle(&NSString::from_str("Stop Waiting"));
        } else if let [server] = servers.as_slice() {
            alert.setInformativeText(&NSString::from_str(&format!(
                "{} requires sign-in.",
                server.name
            )));
            alert.addButtonWithTitle(&NSString::from_str("Sign In…"));
        } else if !servers.is_empty() {
            alert.addButtonWithTitle(&NSString::from_str("Sign In…"));
        }
        if alert.runModal() != NSAlertSecondButtonReturn {
            return;
        }
        if needs_load {
            self.update(|state| {
                if state.mcp_login_scope() == scope {
                    state.request_mcp_inventory(McpLoginCommand::LoadConnections);
                }
            });
        } else if active {
            self.update(|state| {
                if state.mcp_login_scope() == scope {
                    state.forget_mcp_login();
                    state.status("Stopped waiting for MCP sign-in. You can close the browser tab.");
                }
            });
        } else if let Some(server) = choose_server(self.mtm(), servers) {
            self.update(|state| {
                state.mcp_login_begin(scope, server);
                state.arm_mcp_login_timer(self);
            });
        }
    }
}

fn choose_server(
    mtm: MainThreadMarker,
    mut servers: Vec<McpLoginServer>,
) -> Option<McpLoginServer> {
    if servers.len() <= 1 {
        return servers.pop();
    }
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Sign In to an MCP Server"));
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(0., 0., 290., 30.),
        false,
    );
    picker.setAccessibilityLabel(Some(&NSString::from_str("MCP server")));
    for server in &servers {
        picker.addItemWithTitle(&NSString::from_str(&server.name));
    }
    alert.setAccessoryView(Some(&picker));
    alert.addButtonWithTitle(&NSString::from_str("Sign In"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    if alert.runModal() != NSAlertFirstButtonReturn {
        return None;
    }
    servers
        .into_iter()
        .nth(usize::try_from(picker.indexOfSelectedItem()).ok()?)
}
