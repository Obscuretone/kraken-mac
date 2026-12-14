use super::*;
use dispatch2::{DispatchQoS, GlobalQueueIdentifier};
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(super) struct HistoryFind {
    query: String,
    index: usize,
    work: FindWork,
}

enum FindWork {
    Scan(Receiver<Option<(usize, Option<usize>)>>),
    Load(String),
}

impl HistoryFind {
    pub(super) fn scan(&mut self, transcript: &Transcript) {
        self.work = scan(transcript, self.query.clone());
    }

    pub(super) fn waits_for(&self, thread: &str) -> bool {
        matches!(&self.work, FindWork::Load(target) if target == thread)
    }

    pub(super) fn loading(&self) -> bool {
        matches!(self.work, FindWork::Load(_))
    }

    pub(super) fn waiting_for_codex(&self) -> bool {
        matches!(&self.work, FindWork::Load(thread) if !claude_store::is_thread(thread))
    }
}

fn scan(transcript: &Transcript, query: String) -> FindWork {
    let transcript = transcript.clone();
    let (send, receive) = mpsc::channel();
    DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
        DispatchQoS::UserInitiated,
    ))
    .exec_async(move || {
        let page = objc2::rc::autoreleasepool(|_| {
            let query = NSString::from_str(&query);
            crate::transcript::find_display_page(&transcript, |text| {
                match_range(&NSString::from_str(text), &query).length > 0
            })
        });
        let _ = send.send(page);
    });
    FindWork::Scan(receive)
}

fn match_range(text: &NSString, query: &NSString) -> NSRange {
    text.rangeOfString_options(query, NSStringCompareOptions::CaseInsensitiveSearch)
}

impl State {
    pub(super) fn find_transcript(&mut self, query: String) {
        if query.trim().is_empty() || self.waiting {
            return;
        }
        self.history_find = None;
        let range = match_range(&self.views.transcript.string(), &NSString::from_str(&query));
        if range.length > 0 {
            self.select_transcript_match(range);
            return;
        }
        self.status("Searching this chat…");
        let work = scan(&self.transcript, query.clone());
        self.history_find = Some(HistoryFind {
            query,
            index: 0,
            work,
        });
    }

    pub(super) fn poll_history_find(&mut self) {
        let Some(mut find) = self.history_find.take() else {
            return;
        };
        if self.waiting || find.loading() {
            self.history_find = Some(find);
            return;
        }
        let FindWork::Scan(result) = &find.work else {
            unreachable!()
        };
        match result.try_recv() {
            Ok(page) => {
                if let Some((page, group)) = page
                    && let Some(history) = self.loaded_history(find.index)
                {
                    if let Some(group) = group {
                        history.expand_tool_group(group);
                    }
                    if page < history.display_page_count() {
                        let text = crate::transcript::render_page(history, page).text;
                        let range =
                            match_range(&NSString::from_str(&text), &NSString::from_str(&find.query));
                        if range.length > 0 {
                            self.display_page
                                .set((page + 1 < history.display_page_count()).then_some(page));
                            self.scroll_older_page = None;
                            self.history_index = find.index;
                            self.show_text(TranscriptPosition::Start);
                            self.select_transcript_match(range);
                            return;
                        }
                    }
                }
                find.index += 1;
                if let Some(history) = self.loaded_history(find.index) {
                    find.scan(history);
                } else if let Some((thread, action)) = self.earlier_history_request(find.index - 1)
                {
                    self.waiting = self.request(action, "Searching earlier messages…");
                    if !self.waiting {
                        return;
                    }
                    find.work = FindWork::Load(thread);
                } else {
                    self.status("No match in this chat");
                    return;
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.status("Couldn’t finish searching this chat");
                return;
            }
        }
        self.history_find = Some(find);
    }

    fn select_transcript_match(&self, range: NSRange) {
        let view = &self.views.transcript;
        view.setSelectedRange(range);
        view.scrollRangeToVisible(range);
        self.presentation_window().makeFirstResponder(Some(&**view));
        self.status("Match in transcript");
    }
}
