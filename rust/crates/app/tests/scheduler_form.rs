//! The Scheduler dialog's form (`SchedulerModal.tsx`) and the countdown overlay's texts
//! (`CountdownOverlay.tsx`), without a window.

use serde_json::json;
use turbodl_app::ui::countdown;
use turbodl_app::ui::scheduler::{AFTER_ALL, SchedulerForm, normalize_time};
use turbodl_core::model::{AfterAllAction, CountdownState};
use turbodl_core::settings::{AfterAll, SchedulerSettings};

fn settings(enabled: bool, stop: Option<&str>, after_all: AfterAll) -> SchedulerSettings {
    SchedulerSettings {
        enabled,
        start_time: "02:00".into(),
        stop_time: stop.map(str::to_string),
        after_all,
    }
}

#[test]
fn the_after_all_choices_are_those_of_the_tsx() {
    let labels: Vec<(AfterAll, &str)> = AFTER_ALL.to_vec();
    assert_eq!(
        labels,
        [
            (AfterAll::None, "Do nothing"),
            (AfterAll::Sleep, "Put the computer to sleep"),
            (AfterAll::Shutdown, "Shut down the computer"),
            (AfterAll::Quit, "Quit TurboDL"),
        ]
    );
}

#[test]
fn the_form_opens_with_the_settings_and_a_07_00_stop_time_when_there_is_none() {
    let form = SchedulerForm::new(&settings(false, None, AfterAll::Sleep));
    assert!(!form.enabled);
    assert_eq!(form.start, "02:00");
    assert!(!form.use_stop);
    assert_eq!(form.stop, "07:00");
    assert_eq!(form.after_all, AfterAll::Sleep);
    // `disabled={!enabled}`, `disabled={!enabled || !useStop}`
    assert!(!form.start_enabled());
    assert!(!form.stop_enabled());

    let form = SchedulerForm::new(&settings(true, Some("06:30"), AfterAll::None));
    assert!(form.enabled && form.use_stop);
    assert_eq!(form.stop, "06:30");
    assert!(form.start_enabled() && form.stop_enabled());
}

#[test]
fn save_sends_the_whole_scheduler_once() {
    let mut form = SchedulerForm::new(&settings(false, None, AfterAll::None));
    form.enabled = true;
    form.start = "23:15".into();
    form.after_all = AfterAll::Quit;
    assert!(form.can_save());
    assert_eq!(
        form.save(),
        Some(json!({ "scheduler": {
            "enabled": true, "startTime": "23:15", "stopTime": null, "afterAll": "quit"
        } }))
    );
    assert!(form.is_saving());
    assert!(!form.can_save());
    assert_eq!(form.save(), None, "one save at a time");
    form.finish();
    assert!(form.can_save());

    form.use_stop = true;
    form.stop = "6:05".into();
    form.after_all = AfterAll::Shutdown;
    assert_eq!(
        form.save(),
        Some(json!({ "scheduler": {
            "enabled": true, "startTime": "23:15", "stopTime": "06:05", "afterAll": "shutdown"
        } }))
    );
}

#[test]
fn a_time_that_is_not_a_time_holds_save() {
    let mut form = SchedulerForm::new(&settings(true, None, AfterAll::None));
    form.start = "25:00".into();
    assert!(!form.start_valid());
    assert!(!form.can_save());
    assert_eq!(form.save(), None);
    form.start = " 9:30 ".into();
    assert!(form.can_save());

    // the stop time counts only when it is used
    form.stop = "later".into();
    assert!(form.can_save());
    form.use_stop = true;
    assert!(!form.stop_valid());
    assert!(!form.can_save());
}

#[test]
fn only_the_enabled_fields_are_checked() {
    // switched off with an unreadable start time (a field the dialog shows disabled): Save works
    // and keeps the saved time instead of holding without a reason
    let mut form = SchedulerForm::new(&settings(true, Some("06:30"), AfterAll::None));
    form.start = "later".into();
    form.stop = "sooner".into();
    assert!(!form.can_save(), "on: both fields count");
    form.enabled = false;
    assert!(form.can_save());
    assert_eq!(
        form.save(),
        Some(json!({ "scheduler": {
            "enabled": false, "startTime": "02:00", "stopTime": "06:30", "afterAll": "none"
        } }))
    );
    form.finish();

    // on, the stop time unused: it is not checked either
    form.enabled = true;
    form.start = "03:00".into();
    form.use_stop = false;
    assert!(form.can_save());
    assert_eq!(
        form.save(),
        Some(json!({ "scheduler": {
            "enabled": true, "startTime": "03:00", "stopTime": null, "afterAll": "none"
        } }))
    );
}

#[test]
fn times_are_read_as_a_time_input_holds_them() {
    for (text, time) in [
        ("02:00", "02:00"),
        ("2:00", "02:00"),
        (" 23:59 ", "23:59"),
        ("0:00", "00:00"),
    ] {
        assert_eq!(normalize_time(text).as_deref(), Some(time), "{text:?}");
    }
    for bad in [
        "", "24:00", "12:60", "12:5", "123:00", "12-30", "ab:cd", "+1:00", "1:2:3",
    ] {
        assert_eq!(normalize_time(bad), None, "{bad:?}");
    }
}

#[test]
fn the_countdown_says_what_happens_and_when() {
    for (action, text) in [
        (AfterAllAction::Shutdown, "The computer will shut down"),
        (AfterAllAction::Sleep, "The computer will go to sleep"),
        (AfterAllAction::Quit, "TurboDL will quit"),
    ] {
        assert_eq!(countdown::action_text(action), text);
    }
    assert_eq!(countdown::TITLE, "Scheduled downloads finished");
    assert_eq!(
        countdown::text(CountdownState {
            action: AfterAllAction::Quit,
            seconds_left: 42,
        }),
        "TurboDL will quit in 42 seconds"
    );
}
