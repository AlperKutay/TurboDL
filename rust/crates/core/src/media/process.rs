//! Starting the external tools (yt-dlp, ffmpeg, Deno) so that their whole process tree can be
//! killed (TS `killTree`) and none of it outlives TurboDL.
//!
//! Windows: the tool goes into its own Job Object with `KILL_ON_JOB_CLOSE`; killing terminates the
//! job, and when TurboDL exits or crashes the system closes the job handle, which kills the tree
//! too. A process the tool starts in the instant between its spawn and the job assignment is not
//! in the job (yt-dlp's own child starts only after it unpacks itself). If the job can't be set
//! up, killing falls back to `taskkill /T /F` like the TS app.
//!
//! Unix: the tool leads its own process group, and killing signals the whole group. This covers
//! pause, cancel, a dropped task and a normal quit; it does not cover TurboDL itself being killed
//! with SIGKILL or crashing on a signal (no Unix equivalent of a job handle), nor a grandchild
//! that moves itself to another process group. The group is signalled once: by the first kill,
//! or when the tool is dropped without one (which catches leftovers of a finished tool).

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

/// How long a tool's output is still read, or the tool waited for, once it is gone or killed.
pub(crate) const DRAIN_WAIT: Duration = Duration::from_secs(5);

/// The reader's result, or `T::default()` when it doesn't finish within `DRAIN_WAIT` (then it is
/// stopped: a grandchild that holds the pipe open must not keep it reading).
pub(crate) async fn join_reader<T: Default>(task: JoinHandle<T>) -> T {
    let abort = task.abort_handle();
    match tokio::time::timeout(DRAIN_WAIT, task).await {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => T::default(),
        Err(_) => {
            abort.abort();
            T::default()
        }
    }
}

/// Reads `reader` to its end (or first error) and keeps the last `max` bytes.
pub(crate) async fn read_tail(reader: Option<impl AsyncRead + Unpin>, max: usize) -> Vec<u8> {
    let mut tail = Vec::new();
    let Some(mut reader) = reader else {
        return tail;
    };
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => return tail,
            Ok(n) => {
                tail.extend_from_slice(&buf[..n]);
                if tail.len() > max {
                    tail.drain(..tail.len() - max);
                }
            }
        }
    }
}

/// A running tool with its stdout and stderr piped (stdin is closed). Dropping it kills the tree.
pub struct ToolProcess {
    pub child: Child,
    tree: tree::Tree,
}

impl ToolProcess {
    /// Kills the tool and every process it started. Safe to call more than once.
    pub fn kill_tree(&mut self) {
        self.tree.kill(&mut self.child);
        let _ = self.child.start_kill();
    }
}

impl Drop for ToolProcess {
    fn drop(&mut self) {
        self.kill_tree();
    }
}

/// Starts `file` with `args`, the current environment plus `env`, and `cwd` as its working
/// directory when given. No console window opens on Windows.
pub fn spawn_tool<I, S>(
    file: &Path,
    args: I,
    env: &[(&str, &str)],
    cwd: Option<&Path>,
) -> io::Result<ToolProcess>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    spawn(file, args, env, cwd, false)
}

/// As `spawn_tool`, and on Linux the tool also gets SIGKILL when TurboDL dies, however it dies
/// (`PR_SET_PDEATHSIG`). The signal comes when the thread that started the tool ends: start it from
/// a runtime worker or the main thread, never from a short-lived thread.
pub fn spawn_tool_tied<I, S>(
    file: &Path,
    args: I,
    env: &[(&str, &str)],
    cwd: Option<&Path>,
) -> io::Result<ToolProcess>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    spawn(file, args, env, cwd, true)
}

fn spawn<I, S>(
    file: &Path,
    args: I,
    env: &[(&str, &str)],
    cwd: Option<&Path>,
    tied: bool,
) -> io::Result<ToolProcess>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new(file);
    #[cfg(target_os = "linux")]
    if tied {
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = tied;
    cmd.args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd.spawn()?;
    let tree = tree::Tree::attach(&child);
    Ok(ToolProcess { child, tree })
}

#[cfg(windows)]
mod tree {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    use tokio::process::Child;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    pub(super) struct Tree {
        /// `None`: the job could not be set up; `taskkill` is used instead.
        job: Option<OwnedHandle>,
    }

    impl Tree {
        pub(super) fn attach(child: &Child) -> Self {
            Self {
                job: child.raw_handle().and_then(job_with),
            }
        }

        pub(super) fn kill(&mut self, child: &mut Child) {
            if let Some(job) = &self.job {
                // SAFETY: `job` is a job handle this struct owns.
                unsafe { TerminateJobObject(job.as_raw_handle() as HANDLE, 1) };
                return;
            }
            // Only while the tool runs: `child` holds its handle, so the pid is still its own.
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            let Some(pid) = child.id() else { return };
            // Waited for: taskkill walks the tree from the tool, so the tool must still be
            // alive when it runs (the caller kills the tool itself right after).
            let _ = std::process::Command::new("taskkill")
                .args(["/pid", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }

    /// A new job that kills its processes when its last handle closes, with `process` in it.
    fn job_with(process: RawHandle) -> Option<OwnedHandle> {
        // SAFETY: plain Win32 calls; the job handle is owned by the returned `OwnedHandle` (closed
        // on every early return), and `process` stays valid while the caller holds the child.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return None;
            }
            let job = OwnedHandle::from_raw_handle(raw as RawHandle);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 || AssignProcessToJobObject(raw, process as HANDLE) == 0 {
                return None;
            }
            Some(job)
        }
    }
}

#[cfg(unix)]
mod tree {
    use tokio::process::Child;

    pub(super) struct Tree {
        /// The tool's process group (its own pid).
        group: Option<i32>,
    }

    impl Tree {
        pub(super) fn attach(child: &Child) -> Self {
            Self {
                group: child.id().and_then(|pid| i32::try_from(pid).ok()),
            }
        }

        /// Signals the group once: later calls (e.g. the drop after a pause) do nothing, so a
        /// group id the system may have handed out again is never signalled.
        pub(super) fn kill(&mut self, _child: &mut Child) {
            if let Some(group) = self.group.take().filter(|g| *g > 0) {
                // SAFETY: sends a signal; a group that is already gone only yields ESRCH.
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
        }
    }
}
