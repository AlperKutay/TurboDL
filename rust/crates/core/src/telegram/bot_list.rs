//! The profile list in the chat (TS `bot.ts:179-230`): the bot follows one list message, which shows the app's single
//! list (whoever started it) and its buttons. The app's list hooks only forward to the bot's events task; a new list
//! message retires the old one; a closed list's message says so.

use std::sync::atomic::Ordering;

use super::bot::{BotEvent, Inner, TelegramBot, lock};
use super::bot_owner::is_active;
use super::outbox::SendOpts;
use super::state::ListMessage;
use super::texts::{LIST_CLOSED, MAX_TEXT, clip, list_keyboard, list_text};
use crate::instagram::profile_list::{ListState, ProfileListView};

impl TelegramBot {
    /// The profile list changed (the app's list hook; any thread): the list message the bot follows shows it, and
    /// the state file keeps whether it goes on by itself, for the notice after a restart. A closed list's message
    /// says so and is forgotten. Ignored once the bot stopped (the app's quit stops the list after the bot) and
    /// before it has recovered (the state may be another bot's; recovery catches up).
    pub fn list_changed(&self, list: Option<ProfileListView>) {
        let inner = &self.inner;
        if inner.is_stopped() || !inner.resumed.load(Ordering::SeqCst) {
            return;
        }
        let _ = inner.events.send(BotEvent::ListChanged(list));
    }

    /// Something to tell the chat about the list (it finished, or stopped by itself; the app's notify hook, any
    /// thread): a new message, so the phone notifies.
    pub fn list_notice(&self, text: &str) {
        let inner = &self.inner;
        if inner.is_stopped() {
            return;
        }
        // the bound chat is read on the bot's side, not on the app's thread
        let _ = inner.events.send(BotEvent::ListNotice(text.to_string()));
    }
}

impl Inner {
    /// The list message the bot follows from now on.
    pub(super) fn list_opened(&self, chat_id: i64, message_id: i64, active: bool) {
        let _list = lock(&self.list_section);
        let old = self.state().list;
        // the message followed until now would keep buttons that act on whatever list is there from now on
        if let Some(old) = old
            && (old.chat_id != chat_id || old.message_id != message_id)
        {
            self.retire_list(&old);
        }
        *lock(&self.list_last) = self.app.list();
        self.state().list = Some(ListMessage {
            chat_id,
            message_id,
            active,
        });
        self.save_state();
    }

    pub(super) fn on_list_changed(&self, list: Option<ProfileListView>) {
        let _list = lock(&self.list_section);
        if self.is_stopped() {
            return;
        }
        let Some(followed) = self.state().list else {
            return;
        };
        let Some(list) = list else {
            self.list_closed(&followed);
            return;
        };
        let last_finished = lock(&self.list_last)
            .as_ref()
            .is_some_and(|last| last.state == ListState::Finished);
        if last_finished && list.state != ListState::Finished {
            // a new list took the finished one's place: the message keeps the finished list's last words, without
            // the Close button, which would now close the new list
            self.retire_list(&followed);
            self.forget_list();
            return;
        }
        let active = is_active(Some(&list));
        let changed = {
            let mut state = self.state();
            match state.list.as_mut() {
                Some(l) if l.active != active => {
                    l.active = active;
                    true
                }
                _ => false,
            }
        };
        if changed {
            // on disk at once: a crash before the debounced save would lose the restart notice, or send a false one
            self.save_state();
            self.persist_now();
        }
        drop(self.edit(
            followed.chat_id,
            followed.message_id,
            list_text(&list, self.clock.now()),
            Some(list_keyboard(&list)),
            false,
        ));
        *lock(&self.list_last) = Some(list);
    }

    pub(super) fn on_list_notice(&self, text: &str) {
        if self.is_stopped() {
            return;
        }
        let Some(chat_id) = self.host.chat_id().and_then(|c| i64::try_from(c).ok()) else {
            return;
        };
        drop(self.send(chat_id, clip(text, MAX_TEXT), SendOpts::default()));
    }

    /// The bot no longer follows a list message.
    pub(super) fn forget_list(&self) {
        self.state().list = None;
        *lock(&self.list_last) = None;
        self.save_state();
    }

    /// A list message the bot stops following keeps its last words, without buttons that would act on another list.
    pub(super) fn retire_list(&self, followed: &ListMessage) {
        let list = lock(&self.list_last).clone().or_else(|| self.app.list());
        if let Some(list) = list {
            drop(self.edit(
                followed.chat_id,
                followed.message_id,
                list_text(&list, self.clock.now()),
                None,
                true,
            ));
        }
    }

    /// The list is gone: its message says so, without buttons that could only fail, and is forgotten.
    pub(super) fn list_closed(&self, followed: &ListMessage) {
        self.forget_list();
        drop(self.edit(
            followed.chat_id,
            followed.message_id,
            LIST_CLOSED,
            None,
            true,
        ));
    }
}
