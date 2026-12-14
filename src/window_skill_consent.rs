use super::*;
use crate::engine::{
    SKILL_REVIEW_LIMIT, SkillConsentReview, SkillDisclosure, SkillMention, SkillReference,
    remember_skill_versions, remembered_skill_versions, skill_mentions,
};
use std::collections::BTreeSet;

pub(super) struct PendingSkillUse {
    request: u64,
    chat: u64,
    workspace: PathBuf,
    handoff_revision: u64,
    options: TurnOptions,
    draft: Prompt,
    how: Submit,
    mentions: Vec<SkillMention>,
    approved: Option<SkillDecision>,
}

struct SkillDecision {
    reviewed: SkillConsentReview,
    skipped: BTreeSet<SkillReference>,
    remember: BTreeSet<String>,
}

fn review_needed(review: &SkillConsentReview, remembered: &BTreeSet<String>) -> bool {
    review.disclosures.iter().any(|disclosure| {
        disclosure
            .version
            .as_ref()
            .is_none_or(|version| !remembered.contains(version))
    })
}

impl State {
    pub(super) fn stage_skill_use(&mut self, draft: &Prompt, how: Submit) -> bool {
        if self.skill_use.is_some() {
            return true;
        }
        let claude = if self.streaming() {
            self.active_thread
                .as_deref()
                .is_some_and(claude_store::is_thread)
        } else {
            self.quota_focus().0 == QuotaProvider::Claude
        };
        if claude {
            return false;
        }
        let mentions = skill_mentions(&draft.text);
        if mentions.is_empty() {
            return false;
        }
        let pending = PendingSkillUse {
            request: 0,
            chat: self.chat.id,
            workspace: self.projects.current().to_owned(),
            handoff_revision: self.handoff_revision,
            options: self.turn_options(),
            draft: draft.clone(),
            how,
            mentions,
            approved: None,
        };
        self.read_skill_use(pending);
        true
    }

    fn read_skill_use(&mut self, mut pending: PendingSkillUse) {
        let references: BTreeSet<_> = pending
            .mentions
            .iter()
            .map(|mention| mention.reference.clone())
            .collect();
        if references.len() > SKILL_REVIEW_LIMIT {
            self.status("Shorten this draft’s skill list before sending.");
            return;
        }
        self.skill_use_request = self.skill_use_request.wrapping_add(1);
        pending.request = self.skill_use_request;
        if self.request(
            Action::ReadSkillConsent {
                workspace: pending.workspace.clone(),
                references: references.into_iter().collect(),
                request: pending.request,
                reply: None,
            },
            "Checking Codex skills…",
        ) {
            self.skill_use = Some(pending);
            self.waiting = true;
        }
    }

    fn skill_draft_is_current(&self, pending: &PendingSkillUse) -> bool {
        if self.chat.id != pending.chat
            || self.projects.current() != pending.workspace
            || self.handoff_revision != pending.handoff_revision
            || self.turn_options() != pending.options
            || !self.can_send()
        {
            return false;
        }
        let draft = self.editor_prompt();
        draft.text == pending.draft.text && draft.attachments == pending.draft.attachments
    }

    fn skill_consent_file(&self) -> Option<PathBuf> {
        self.projects
            .tabs_file()
            .map(|path| path.with_extension("skill-consent.json"))
    }

    pub(super) fn skill_use_reviewed(
        &mut self,
        request: u64,
        result: Result<SkillConsentReview, String>,
    ) -> Option<Dialog> {
        let mut pending = self
            .skill_use
            .take_if(|pending| pending.request == request)?;
        self.waiting = false;
        if !self.skill_draft_is_current(&pending) {
            self.status("The draft or chat changed. Send again to review its skills.");
            return None;
        }
        let review = match result {
            Ok(review) => review,
            Err(error) => {
                self.status(&error);
                return None;
            }
        };
        if let Some(decision) = pending.approved.take()
            && decision.reviewed == review
        {
            self.dispatch_reviewed_draft(pending, decision);
            return None;
        }
        let remembered = self
            .skill_consent_file()
            .map(|path| remembered_skill_versions(&path))
            .unwrap_or_default();
        if review_needed(&review, &remembered) {
            Some(Dialog::SkillConsent {
                pending,
                review,
                remembered,
            })
        } else {
            self.dispatch_reviewed_draft(
                pending,
                SkillDecision {
                    reviewed: review,
                    skipped: BTreeSet::new(),
                    remember: BTreeSet::new(),
                },
            );
            None
        }
    }

    fn dispatch_reviewed_draft(&mut self, pending: PendingSkillUse, mut decision: SkillDecision) {
        decision.skipped.extend(decision.reviewed.unavailable);
        let mut draft = pending.draft;
        if !decision.skipped.is_empty() {
            for mention in pending.mentions.into_iter().rev() {
                if decision.skipped.contains(&mention.reference) {
                    draft.text.replace_range(mention.span, " ");
                }
            }
        }
        if draft.is_empty() {
            self.views.input.setString(&NSString::from_str(""));
            self.status("Add a message to send without the skipped skills.");
            return;
        }
        if !decision.remember.is_empty()
            && let Some(path) = self.skill_consent_file()
            && remember_skill_versions(&path, &decision.remember).is_err()
        {
            self.status(
                "Could not save the skill choice. The draft is still here. Try Send again.",
            );
            return;
        }
        self.dispatch(draft, pending.how);
    }
}

pub(super) fn skill_disclosure_alert(
    mtm: MainThreadMarker,
    disclosure: &SkillDisclosure,
    can_remember: bool,
) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!("Use {}?", disclosure.name)));
    alert.setInformativeText(&NSString::from_str(&format!(
        "This skill declares the following MCP connections.\n\n{}\n\nCodex chooses the tool arguments. They can include text from this chat and accessible project files. Existing tool approvals still apply.",
        disclosure.connections.join("\n\n"),
    )));
    alert.addButtonWithTitle(&NSString::from_str("Skip"));
    alert.addButtonWithTitle(&NSString::from_str("Allow Once"));
    alert
        .addButtonWithTitle(&NSString::from_str("Remember This Version"))
        .setEnabled(can_remember && disclosure.version.is_some());
    alert
}

impl Controller {
    pub(super) fn review_draft_skills(
        &self,
        mut pending: PendingSkillUse,
        review: SkillConsentReview,
        remembered: BTreeSet<String>,
    ) {
        let can_remember = self
            .ivars()
            .0
            .borrow()
            .as_ref()
            .and_then(State::skill_consent_file)
            .is_some();
        let mut skipped = BTreeSet::new();
        let mut remember = BTreeSet::new();
        for disclosure in &review.disclosures {
            if disclosure
                .version
                .as_ref()
                .is_some_and(|version| remembered.contains(version))
            {
                continue;
            }
            let alert = skill_disclosure_alert(self.mtm(), disclosure, can_remember);
            match alert.runModal() {
                response if response == NSAlertFirstButtonReturn => {
                    skipped.extend(disclosure.references.iter().cloned());
                }
                response if response == NSAlertSecondButtonReturn => {}
                response if response == NSAlertThirdButtonReturn && can_remember => {
                    let Some(version) = &disclosure.version else {
                        return;
                    };
                    remember.insert(version.clone());
                }
                _ => return,
            }
        }
        self.update(|state| {
            if state.skill_draft_is_current(&pending) {
                pending.approved = Some(SkillDecision {
                    reviewed: review,
                    skipped,
                    remember,
                });
                state.read_skill_use(pending);
            }
        });
    }
}
