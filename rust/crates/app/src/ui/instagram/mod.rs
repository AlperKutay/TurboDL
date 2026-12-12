//! The Instagram screens: the picker window, Saved, and Profiles (a profile's screen, the profile list), with the
//! state they draw from and the pictures they show.

pub mod backup;
pub mod grid;
pub mod list_dialog;
pub mod list_panel;
pub mod options_confirm;
pub mod picker;
pub mod pictures;
pub mod post_grid;
pub mod profile_highlights;
pub mod profile_posts;
pub mod profile_view;
pub mod profiles_view;
pub mod save_options;
pub mod saved_view;
pub mod screens;
pub mod state;

/// What the picker, Saved and the backup panel say when a sign-in brought no session.
pub const NOT_SIGNED_IN: &str = "Not signed in to Instagram.";
/// Under the picker's items and in the grids' pick bar.
pub const PICK_HINT: &str = "Click to pick · hold to see it large";
