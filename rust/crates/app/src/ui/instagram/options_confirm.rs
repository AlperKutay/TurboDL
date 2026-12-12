//! A profile backup's confirmation with the choice of what it saves (`ProfileView.tsx`'s `OptionsConfirm`), starting
//! from what the last backup chose. Start remembers the whole choice and waits for the backup to start (or say why it
//! can't), staying open meanwhile.

use std::sync::Arc;

use eframe::egui;
use serde_json::json;
use turbodl_core::instagram::backups::{BackupPlan, StartResult};
use turbodl_core::instagram::options::{
    ProfileSaveOptions, effective_save_options, save_options_problem,
};

use super::backup::{self, Confirm, ConfirmAction, start_error};
use super::save_options::{self, SIGNED_OUT_PACE};
use crate::core::{AppCore, Reply};

/// The backup the confirmation starts.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Starts {
    /// "Back up this profile": the ticked parts, as one profile job.
    Profile { username: String },
    /// The Highlights tab's: every highlight, of the kinds ticked.
    Highlights { username: String },
}

/// What the confirmation asked of its screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionsEvent {
    /// Closed: cancelled, or the backup started.
    Closed,
    /// Its "Sign in" (Tagged needs a session).
    SignIn,
}

/// Why a backup can't start with `options`: the Highlights tab's (`kinds_only`) saves highlights alone, so only the
/// kinds can be wrong; a profile's saves what is ticked, tagged posts only with a session.
pub fn options_problem(
    options: &ProfileSaveOptions,
    signed_in: bool,
    kinds_only: bool,
) -> Option<&'static str> {
    if kinds_only {
        save_options_problem(&ProfileSaveOptions {
            posts: false,
            highlights: true,
            tagged: false,
            ..*options
        })
    } else {
        save_options_problem(&effective_save_options(options, signed_in))
    }
}

/// The dialog's state.
pub struct OptionsConfirm {
    title: String,
    folder: String,
    place: Option<String>,
    unit: &'static str,
    plan: BackupPlan,
    note: Option<&'static str>,
    starts: Starts,
    /// Whether Instagram's session was there when it was asked for.
    signed_in: bool,
    pub options: ProfileSaveOptions,
    starting: Option<Reply<StartResult>>,
    error: Option<String>,
}

impl OptionsConfirm {
    /// "Back up this profile"'s: `limited`, seen signed out, says how slow that is.
    pub fn profile(
        username: &str,
        plan: BackupPlan,
        signed_in: bool,
        limited: bool,
        initial: ProfileSaveOptions,
    ) -> Self {
        let folder = format!("Instagram › {username}");
        Self {
            title: format!("Back up @{username}"),
            place: Some(format!(
                "Every photo and video goes into {folder} (highlights and tagged posts into folders of their \
                 own). A later backup saves only what is new — and what you tick later is fetched for older \
                 posts too."
            )),
            folder,
            unit: "posts",
            plan,
            note: limited.then_some(SIGNED_OUT_PACE),
            starts: Starts::Profile {
                username: username.to_string(),
            },
            signed_in,
            options: initial,
            starting: None,
            error: None,
        }
    }

    /// The Highlights tab's: the kinds only.
    pub fn highlights(
        username: &str,
        plan: BackupPlan,
        signed_in: bool,
        initial: ProfileSaveOptions,
    ) -> Self {
        Self {
            title: format!("Back up @{username}'s highlights"),
            folder: format!("Instagram › {username} · Highlights"),
            place: None,
            unit: "highlights",
            plan,
            note: None,
            starts: Starts::Highlights {
                username: username.to_string(),
            },
            signed_in,
            options: initial,
            starting: None,
            error: None,
        }
    }

    fn kinds_only(&self) -> bool {
        matches!(self.starts, Starts::Highlights { .. })
    }

    /// Why Start is off with what is ticked now.
    pub fn problem(&self) -> Option<&'static str> {
        options_problem(&self.options, self.signed_in, self.kinds_only())
    }

    /// Start: the choice remembered (the whole of it: the settings take it as it is), then the backup asked to start.
    fn start(&mut self, core: &Arc<AppCore>) {
        if self.starting.is_some() {
            return;
        }
        self.error = None;
        let options = self.options;
        drop(core.spawn(move |c| async move {
            c.update_settings(json!({ "instagramSave": options })).await;
        }));
        let signed_in = self.signed_in;
        self.starting = Some(match self.starts.clone() {
            Starts::Profile { username } => core.spawn(move |c| async move {
                let options = effective_save_options(&options, signed_in);
                c.start_profile_backup(&username, options).await
            }),
            Starts::Highlights { username } => core.spawn(move |c| async move {
                c.start_highlights_backup(&username, options.photos, options.videos)
                    .await
            }),
        });
    }

    /// Draws the dialog; `signing_in`: a sign-in is going on, its link waits.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        core: &Arc<AppCore>,
        signing_in: bool,
    ) -> Option<OptionsEvent> {
        if let Some(answer) = self.starting.as_mut().and_then(Reply::try_take) {
            self.starting = None;
            match start_error(answer) {
                Ok(()) => return Some(OptionsEvent::Closed),
                Err(error) => self.error = Some(error),
            }
        }
        let problem = self.problem();
        let kinds_only = self.kinds_only();
        let mut answer = save_options::Answer::default();
        let action = {
            let confirm = Confirm {
                title: &self.title,
                folder: &self.folder,
                place: self.place.as_deref(),
                unit: self.unit,
                plan: &self.plan,
                note: self.note,
                start_blocked: problem,
                starting: self.starting.is_some(),
                error: self.error.as_deref(),
            };
            let (options, signed_in) = (&mut self.options, self.signed_in);
            backup::confirm_with(ctx, &confirm, |ui| {
                answer = save_options::show(ui, options, signed_in, kinds_only, signing_in);
            })
        };
        if answer.changed {
            self.error = None;
        }
        match action {
            Some(ConfirmAction::Start) => self.start(core),
            Some(ConfirmAction::Close) => return Some(OptionsEvent::Closed),
            None => {}
        }
        answer.sign_in.then_some(OptionsEvent::SignIn)
    }
}
