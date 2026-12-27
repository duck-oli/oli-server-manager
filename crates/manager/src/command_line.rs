//! What is typed into the console of one server: the text, the command that has
//! no answer yet, why the last one was refused and those of before. Kept by the
//! model and not by a page, so that it is there again after going elsewhere, and
//! nowhere else: not on disk and not in the log.

/// As many commands as can be called back.
const KEPT: usize = 100;

#[derive(Default)]
pub(crate) struct CommandLine {
    text: String,
    /// Counts the changes of `text` that were not typed, so that a field knows
    /// when to take it over.
    revision: u64,
    refusal: Option<String>,
    /// `Some` while a command has no answer; `true` once that takes long.
    waiting: Option<bool>,
    /// How many were sent.
    sent: u64,
    /// The commands that were accepted, oldest first.
    history: Vec<String>,
    /// Which of them is in the field.
    recalled: Option<usize>,
    /// What was typed before the first of them was called back.
    draft: String,
}

impl CommandLine {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    pub(crate) fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }

    pub(crate) fn takes_long(&self) -> bool {
        self.waiting == Some(true)
    }

    /// The user changed what is in the field.
    pub(crate) fn typed(&mut self, text: String) {
        if self.is_waiting() {
            return;
        }
        self.text = text;
        self.recalled = None;
        self.refusal = None;
    }

    /// Takes the text to be sent, without a leading `/`, with the number of this
    /// sending. Nothing while the last one has no answer, or if it is blank.
    pub(crate) fn send(&mut self) -> Option<(String, u64)> {
        let command = self.text.strip_prefix('/').unwrap_or(&self.text);
        if self.is_waiting() || command.trim().is_empty() {
            return None;
        }
        let command = command.to_string();
        self.refusal = None;
        self.waiting = Some(false);
        self.sent += 1;
        Some((command, self.sent))
    }

    /// A moment has passed since sending `number`. Whether it is still waited for.
    pub(crate) fn still_waits(&mut self, number: u64) -> bool {
        let waits = number == self.sent && self.is_waiting();
        if waits {
            self.waiting = Some(true);
        }
        waits
    }

    /// The run the command was for is over, so its answer says nothing: the
    /// field is the user's again, with the text in it.
    pub(crate) fn given_back(&mut self) {
        self.waiting = None;
    }

    /// The command was accepted, or refused for this reason.
    pub(crate) fn answered(&mut self, answer: Result<(), String>) {
        self.waiting = None;
        match answer {
            Ok(()) => {
                let typed = std::mem::take(&mut self.text);
                if self.history.last() != Some(&typed) {
                    self.history.push(typed);
                }
                if self.history.len() > KEPT {
                    self.history.remove(0);
                }
                self.stop_recall();
                self.revision += 1;
            }
            Err(why) => self.refusal = Some(why),
        }
    }

    /// Puts the command before or after the one in the field there.
    pub(crate) fn recall(&mut self, older: bool) {
        let Some(newest) = self.history.len().checked_sub(1) else {
            return;
        };
        if self.is_waiting() {
            return;
        }
        let at = match self.recalled {
            None if older => {
                self.draft = std::mem::take(&mut self.text);
                Some(newest)
            }
            None => return,
            Some(at) if older => Some(at.saturating_sub(1)),
            Some(at) if at < newest => Some(at + 1),
            Some(_) => None,
        };
        self.recalled = at;
        self.text = match at {
            Some(at) => self.history[at].clone(),
            None => std::mem::take(&mut self.draft),
        };
        self.refusal = None;
        self.revision += 1;
    }

    /// The next step back starts from the newest again.
    pub(crate) fn stop_recall(&mut self) {
        self.recalled = None;
        self.draft.clear();
    }

    /// What was said of a command belongs to the run it was said in.
    pub(crate) fn forget_refusal(&mut self) {
        self.refusal = None;
    }
}
