//! What the last run left open, taken up once per bot (TS `bot.ts:340-403`): the jobs it followed (followed again
//! while the app has them; after an app restart, their last words and a notice that says whether to send them again)
//! and the list message (re-attached, or closed).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::bot::{Inner, lock};
use super::bot_owner::is_active;
use super::outbox::SendOpts;
use super::state::OpenJob;
use super::texts::{
    RESTARTED_LINK, RESTARTED_PROFILE, RESTARTED_UNSTARTED, job_restarted_text, list_keyboard,
    list_restarted_text, list_text,
};
use crate::instagram::profile_list::ListState;

impl Inner {
    /// Once per bot, after the state is known to be this bot's: the jobs and the list message the last run left
    /// open. A job the app still has is followed again; one it lost to a restart gets its last words and a notice;
    /// anything for a chat that is no longer bound is dropped. The state is on disk at once afterwards, so a crash
    /// right after doesn't repeat the notices.
    pub(super) fn resume(self: &Arc<Self>) {
        // a list change that comes meanwhile waits until the list message is re-attached
        let _list = lock(&self.list_section);
        if self.resumed.swap(true, Ordering::SeqCst) {
            return;
        }
        let chat_id = self.host.chat_id().and_then(|c| i64::try_from(c).ok());
        // the jobs followed again come back through `job_opened`
        let open = std::mem::take(&mut self.state().jobs);
        for entry in open {
            if Some(entry.chat_id) != chat_id {
                continue;
            }
            if entry.ended {
                // its last words were on their way when the bot stopped: never "unfinished", never a second
                // summary; but the final edit may not have gone out, so the message loses its Stop button
                drop(self.edit(
                    entry.chat_id,
                    entry.message_id,
                    job_restarted_text(&entry.label),
                    None,
                    true,
                ));
                continue;
            }
            match self.app.job(&entry.job_id) {
                Some(job) => self.jobs.follow(
                    self,
                    entry.chat_id,
                    job,
                    entry.label,
                    Some(entry.message_id),
                    entry.started,
                ),
                // within one app run a job the app has let go of ended long ago: nothing to say
                None if self.after_app_start => self.restarted(&entry),
                None => {}
            }
        }
        self.resume_list(chat_id);
        self.save_state();
        self.persist_now();
    }

    /// A job the restart ended (a backup, or a link that hadn't got under way) or took out of the bot's hands (a
    /// download that goes on in the app).
    fn restarted(&self, entry: &OpenJob) {
        drop(self.edit(
            entry.chat_id,
            entry.message_id,
            job_restarted_text(&entry.label),
            None,
            true,
        ));
        // a download that started must not be sent again: it would make a second, numbered copy next to the
        // resumed one. One still queued or resolving left nothing in the app to resume.
        let notice = if entry.kind == "instagramProfile" {
            RESTARTED_PROFILE
        } else if entry.started {
            RESTARTED_LINK
        } else {
            RESTARTED_UNSTARTED
        };
        drop(self.send(
            entry.chat_id,
            notice,
            SendOpts {
                keyboard: None,
                reply_to: Some(entry.message_id),
            },
        ));
    }

    /// Re-attaches the list message to the app's list; one that went on by itself before the restart gets a notice.
    /// A list the app no longer has is closed: its message says so, so no dead buttons are left.
    fn resume_list(&self, chat_id: Option<i64>) {
        let Some(followed) = self.state().list else {
            return;
        };
        if Some(followed.chat_id) != chat_id {
            self.state().list = None;
            return;
        }
        let Some(list) = self.app.list() else {
            self.list_closed(&followed);
            return;
        };
        let was_active = followed.active;
        if let Some(l) = self.state().list.as_mut() {
            l.active = is_active(Some(&list));
        }
        *lock(&self.list_last) = Some(list.clone());
        let keyboard = list_keyboard(&list);
        drop(self.edit(
            followed.chat_id,
            followed.message_id,
            list_text(&list, self.clock.now()),
            Some(keyboard.clone()),
            false,
        ));
        // the app stops a running list when it starts; it goes on only when the owner says so
        if self.after_app_start && was_active && list.state == ListState::Stopped {
            drop(self.send(
                followed.chat_id,
                list_restarted_text(&list),
                SendOpts {
                    keyboard: Some(keyboard),
                    reply_to: Some(followed.message_id),
                },
            ));
        }
    }
}
