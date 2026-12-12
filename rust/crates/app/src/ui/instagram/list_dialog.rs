//! "Back up a list" (`ProfileListDialog.tsx`; `.list-file`, `.list-names`, `.list-invalid`, `.list-wait` in
//! `styles.css`): a .txt of profiles (the system's open dialog, then the app reads it), what each backup saves and the
//! random wait between profiles, starting from what the last list or backup chose. Start waits for the list to start
//! (or say why it can't), staying open meanwhile.
//!
//! The form ([`ListForm`]) is UI-free; [`ListDialog`] draws it and runs its commands through `AppCore::spawn`.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use eframe::egui::{self, Label, RichText, vec2};
use turbodl_core::instagram::json::Json;
use turbodl_core::instagram::options::{ProfileSaveOptions, effective_save_options};
use turbodl_core::instagram::profile_list::{ListWait, wait_problem};
use turbodl_core::jobs::profile_lists::ListStart;

use super::save_options::{self, SIGNED_OUT_PACE};
use super::state::profile_list::{
    ListStartInput, file_summary, invalid_lines, list_start_problem, list_too_many, names_preview,
    wait_number, while_busy,
};
use crate::core::{AppCore, Reply};
use crate::instagram::view::ProfileListText;
use crate::ui::fonts;
use crate::ui::modals::{self, ButtonKind, button, input};
use crate::ui::theme::{BODY_SIZE, palette_of};

pub const TITLE: &str = "Back up a list";
/// `<Modal width={540}>`.
pub const WIDTH: f32 = 540.0;
const ONE_PER_LINE: &str = "One profile per line: a link, @name or name.";

/// Shows the system's open dialog for a list's .txt and waits for it (`None`: cancelled). Injected so tests never
/// open one.
pub type FilePicker = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// The system's open dialog, filtered to text files (TS `pickProfileListFile`).
pub fn system_file_picker() -> FilePicker {
    Arc::new(|| {
        let dialog = rfd::AsyncFileDialog::new().add_filter("Text files", &["txt"]);
        pollster::block_on(dialog.pick_file()).map(|f| f.path().to_path_buf())
    })
}

/// The dialog's form: what it shows and what Start sends.
#[derive(Debug, Clone)]
pub struct ListForm {
    /// The chosen .txt, read.
    pub file: Option<ProfileListText>,
    /// Why the chosen file couldn't be read.
    pub read_error: Option<String>,
    pub options: ProfileSaveOptions,
    /// The waits as typed.
    pub min: String,
    pub max: String,
    /// Whether Instagram's session is there (it was when the dialog opened, or a sign-in from it brought one).
    pub signed_in: bool,
    /// Why the list couldn't start (or the sign-in couldn't open).
    pub error: Option<String>,
}

impl ListForm {
    /// The form as the dialog opens: the last list's wait and the last choice of what to save.
    pub fn new(options: ProfileSaveOptions, wait: ListWait, signed_in: bool) -> Self {
        Self {
            file: None,
            read_error: None,
            options,
            min: wait.min.to_string(),
            max: wait.max.to_string(),
            signed_in,
            error: None,
        }
    }

    fn wait(&self) -> (f64, f64) {
        (wait_number(&self.min), wait_number(&self.max))
    }

    /// What is wrong with the wait as typed.
    pub fn wait_problem(&self) -> Option<&'static str> {
        let (min, max) = self.wait();
        wait_problem(&Json::Number(min), &Json::Number(max))
    }

    /// Why Start is off.
    pub fn problem(&self) -> Option<String> {
        list_start_problem(&ListStartInput {
            file: self.file.as_ref().map(|f| &f.list),
            wait: self.wait(),
            options: self.options,
            signed_in: self.signed_in,
        })
    }

    /// The file the app read, or why it couldn't.
    pub fn read(&mut self, answer: Result<ProfileListText, String>) {
        self.error = None;
        match answer {
            Ok(file) => {
                self.file = Some(file);
                self.read_error = None;
            }
            Err(err) => {
                self.file = None;
                self.read_error = Some(err);
            }
        }
    }

    /// What Start sends: what the dialog shows ticked (Tagged off while signed out); `None` while Start is off.
    pub fn start(&self) -> Option<ListStart> {
        if self.problem().is_some() {
            return None;
        }
        let file = self.file.as_ref()?;
        let (min, max) = self.wait();
        Some(ListStart {
            name: file.name.clone(),
            usernames: file.list.usernames.clone(),
            options: effective_save_options(&self.options, self.signed_in),
            // whole minutes from 0 to 1440: the problem above says so otherwise
            wait: ListWait {
                min: min as u32,
                max: max as u32,
            },
        })
    }
}

/// The dialog: its form and the commands it waits for.
pub struct ListDialog {
    pub form: ListForm,
    picker: FilePicker,
    pick: Option<mpsc::Receiver<Option<PathBuf>>>,
    reading: Option<Reply<Result<ProfileListText, String>>>,
    signing_in: Option<Reply<Result<bool, String>>>,
    starting: Option<Reply<Result<(), String>>>,
}

impl ListDialog {
    pub fn new(form: ListForm, picker: FilePicker) -> Self {
        Self {
            form,
            picker,
            pick: None,
            reading: None,
            signing_in: None,
            starting: None,
        }
    }

    fn starting(&self) -> bool {
        self.starting.is_some()
    }

    /// Takes the answers that came; true once the list started.
    fn poll(&mut self, core: &Arc<AppCore>) -> bool {
        if let Some(rx) = &self.pick {
            let answer = match rx.try_recv() {
                Ok(path) => Some(path),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(None),
            };
            if let Some(path) = answer {
                self.pick = None;
                if let Some(path) = path {
                    self.reading =
                        Some(core.spawn(move |c| async move { c.read_profile_list(&path).await }));
                }
            }
        }
        if let Some(answer) = self.reading.as_mut().and_then(Reply::try_take) {
            self.reading = None;
            self.form.read(answer);
        }
        if let Some(answer) = self.signing_in.as_mut().and_then(Reply::try_take) {
            self.signing_in = None;
            match answer {
                Ok(true) => self.form.signed_in = true,
                // TS: nothing is said when the window closed without a session
                Ok(false) => {}
                // Rust only: why the sign-in couldn't open (no browser, say)
                Err(err) => self.form.error = Some(err),
            }
        }
        if let Some(answer) = self.starting.as_mut().and_then(Reply::try_take) {
            self.starting = None;
            match answer {
                Ok(()) => return true,
                Err(err) => self.form.error = Some(err),
            }
        }
        false
    }

    /// The system's open dialog, on a thread of its own; repaints the window when it answers.
    fn choose(&mut self, ctx: &egui::Context) {
        if self.pick.is_some() || self.reading.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (picker, ctx) = (self.picker.clone(), ctx.clone());
        let viewport = ctx.viewport_id();
        std::thread::spawn(move || {
            let _ = tx.send(picker());
            ctx.request_repaint_of(viewport);
        });
        self.pick = Some(rx);
    }

    fn start(&mut self, core: &Arc<AppCore>) {
        let Some(list) = self.form.start() else {
            return;
        };
        if self.starting() {
            return;
        }
        self.form.error = None;
        self.starting =
            Some(core.spawn(move |c| async move {
                while_busy(|_| {}, c.start_profile_list(list)).await
            }));
    }

    /// Draws the dialog; true once it is to close (Cancel, or the list started).
    pub fn show(&mut self, ctx: &egui::Context, core: &Arc<AppCore>) -> bool {
        if self.poll(core) {
            return true;
        }
        let starting = self.starting();
        let signing_in = self.signing_in.is_some();
        let problem = self.form.problem();
        let shown = modals::show_sized(
            ctx,
            TITLE,
            WIDTH,
            &mut self.form,
            |ui, form| body(ui, form, starting, signing_in),
            |ui, _| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let label = if starting { "Starting…" } else { "Start" };
                let start = ui.scope(|ui| {
                    button(
                        ui,
                        label,
                        ButtonKind::Primary,
                        !starting && problem.is_none(),
                    )
                });
                // TS `title={problem}`: why Start is off, on hover
                if let Some(problem) = &problem {
                    let id = ui.make_persistent_id("list-start-problem");
                    ui.interact(start.response.rect, id, egui::Sense::hover())
                        .on_hover_text(problem);
                }
                if start.inner {
                    return Some(DialogAction::Start);
                }
                button(ui, "Cancel", ButtonKind::Plain, !starting).then_some(DialogAction::Close)
            },
        );
        match shown.action {
            Some(DialogAction::Choose) => self.choose(ctx),
            Some(DialogAction::SignIn) if !signing_in => {
                self.signing_in =
                    Some(core.spawn(|c| async move { c.instagram_sign_in(None).await }));
            }
            Some(DialogAction::Start) => self.start(core),
            Some(DialogAction::Close) => return true,
            _ => {}
        }
        shown.close && !starting
    }
}

/// What a click in the dialog asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogAction {
    Choose,
    SignIn,
    Start,
    Close,
}

fn body(
    ui: &mut egui::Ui,
    form: &mut ListForm,
    starting: bool,
    signing_in: bool,
) -> Option<DialogAction> {
    let p = palette_of(ui);
    let mut action = None;
    // .list-file
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
        if button(ui, "Choose a .txt file…", ButtonKind::Plain, !starting) {
            action = Some(DialogAction::Choose);
        }
        match &form.file {
            Some(file) => {
                ui.label(
                    RichText::new(file_summary(&file.name, &file.list))
                        .font(fonts::bold(BODY_SIZE))
                        .color(p.text),
                );
            }
            None => {
                ui.label(RichText::new(ONE_PER_LINE).color(p.muted));
            }
        }
    });
    ui.add_space(8.0);
    let error = |ui: &mut egui::Ui, text: &str| modals::error_text(ui, text);
    if let Some(read_error) = &form.read_error {
        error(ui, read_error);
    }
    if let Some(file) = &form.file {
        if file.list.too_many {
            error(ui, &list_too_many());
        }
        if !file.list.usernames.is_empty() {
            ui.add(
                Label::new(RichText::new(names_preview(&file.list.usernames)).color(p.muted))
                    .wrap(),
            );
            ui.add_space(8.0);
        }
        // .list-invalid: muted, 12px, as a list
        for line in invalid_lines(&file.list) {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(18.0);
                ui.add(
                    Label::new(RichText::new(format!("• {line}")).size(12.0).color(p.muted)).wrap(),
                );
            });
        }
    }
    let answer = save_options::show(ui, &mut form.options, form.signed_in, false, signing_in);
    if answer.changed {
        form.error = None;
    }
    if answer.sign_in {
        action = Some(DialogAction::SignIn);
    }
    // .list-wait
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new("Wait between profiles: at least").color(p.text));
        input(ui, &mut form.min, "", 64.0, "At least");
        ui.label(RichText::new("and at most").color(p.text));
        input(ui, &mut form.max, "", 64.0, "At most");
        ui.label(RichText::new("minutes, picked at random.").color(p.text));
    });
    ui.add_space(8.0);
    let wait_wrong = form.wait_problem();
    if let Some(wrong) = wait_wrong {
        error(ui, wrong);
    }
    if !form.signed_in {
        ui.add(Label::new(RichText::new(SIGNED_OUT_PACE).color(p.text)).wrap());
        ui.add_space(8.0);
    }
    // what else stops it: what is ticked (the wait's and the file's own say so above)
    if let Some(file) = &form.file
        && !file.list.too_many
        && wait_wrong.is_none()
        && let Some(problem) = form.problem()
    {
        error(ui, &problem);
    }
    if let Some(err) = &form.error {
        error(ui, err);
    }
    action
}
