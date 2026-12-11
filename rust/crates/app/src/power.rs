//! Putting the machine to sleep or shutting it down (the scheduler's after-all actions).
//! Port of `apps/desktop/src/main/power.ts`.
//!
//! The command runs through a `PowerRunner`. Tests and dev runs use `RecordingPowerRunner`:
//! nothing outside `SystemPowerRunner` ever touches the machine, and no test constructs that
//! with a real action.

use std::process::{Command, Stdio};
use std::sync::Mutex;

use turbodl_core::model::AfterAllAction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Sleep,
    Shutdown,
}

impl PowerAction {
    /// The power action behind an after-all action; `Quit` is the app's own business.
    pub fn from_after_all(action: AfterAllAction) -> Option<Self> {
        match action {
            AfterAllAction::Sleep => Some(Self::Sleep),
            AfterAllAction::Shutdown => Some(Self::Shutdown),
            AfterAllAction::Quit => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    /// Linux and the other Unixes.
    Other,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerCommand {
    pub program: &'static str,
    pub args: Vec<&'static str>,
}

fn command(program: &'static str, args: &[&'static str]) -> PowerCommand {
    PowerCommand {
        program,
        args: args.to_vec(),
    }
}

pub fn power_command(action: PowerAction, platform: Platform) -> PowerCommand {
    match (platform, action) {
        (Platform::Windows, PowerAction::Shutdown) => command("shutdown", &["/s", "/t", "0"]),
        (Platform::Windows, PowerAction::Sleep) => {
            command("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"])
        }
        (Platform::MacOs, PowerAction::Shutdown) => command(
            "osascript",
            &["-e", "tell application \"System Events\" to shut down"],
        ),
        (Platform::MacOs, PowerAction::Sleep) => command("pmset", &["sleepnow"]),
        (Platform::Other, PowerAction::Shutdown) => command("systemctl", &["poweroff"]),
        (Platform::Other, PowerAction::Sleep) => command("systemctl", &["suspend"]),
    }
}

/// Carries out a power action.
pub trait PowerRunner: Send + Sync {
    fn run(&self, action: PowerAction);
}

/// Runs the platform's real command, detached and without a window. It really sleeps or shuts
/// the machine down: only the app's own wiring builds it.
pub struct SystemPowerRunner;

impl PowerRunner for SystemPowerRunner {
    fn run(&self, action: PowerAction) {
        let PowerCommand { program, args } = power_command(action, Platform::current());
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }
        // a command that can't start is ignored, like the TS runner
        let _ = command.spawn();
    }
}

/// Remembers the actions it was asked for and does nothing else.
#[derive(Default)]
pub struct RecordingPowerRunner {
    actions: Mutex<Vec<PowerAction>>,
}

impl RecordingPowerRunner {
    pub fn actions(&self) -> Vec<PowerAction> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl PowerRunner for RecordingPowerRunner {
    fn run(&self, action: PowerAction) {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_windows_commands() {
        assert_eq!(
            power_command(PowerAction::Shutdown, Platform::Windows),
            command("shutdown", &["/s", "/t", "0"])
        );
        assert_eq!(
            power_command(PowerAction::Sleep, Platform::Windows),
            command("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"])
        );
    }

    #[test]
    fn knows_macos_commands() {
        assert_eq!(
            power_command(PowerAction::Shutdown, Platform::MacOs),
            command(
                "osascript",
                &["-e", "tell application \"System Events\" to shut down"]
            )
        );
        assert_eq!(
            power_command(PowerAction::Sleep, Platform::MacOs),
            command("pmset", &["sleepnow"])
        );
    }

    #[test]
    fn knows_linux_commands() {
        assert_eq!(
            power_command(PowerAction::Shutdown, Platform::Other),
            command("systemctl", &["poweroff"])
        );
        assert_eq!(
            power_command(PowerAction::Sleep, Platform::Other),
            command("systemctl", &["suspend"])
        );
    }

    #[test]
    fn quit_is_not_a_power_action() {
        assert_eq!(PowerAction::from_after_all(AfterAllAction::Quit), None);
        assert_eq!(
            PowerAction::from_after_all(AfterAllAction::Sleep),
            Some(PowerAction::Sleep)
        );
        assert_eq!(
            PowerAction::from_after_all(AfterAllAction::Shutdown),
            Some(PowerAction::Shutdown)
        );
    }

    #[test]
    fn the_recording_runner_only_records() {
        let runner = RecordingPowerRunner::default();
        runner.run(PowerAction::Shutdown);
        runner.run(PowerAction::Sleep);
        assert_eq!(
            runner.actions(),
            vec![PowerAction::Shutdown, PowerAction::Sleep]
        );
    }
}
