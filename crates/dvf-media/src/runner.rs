//! A safe child-process runner for ffmpeg and ffprobe.
//!
//! Every child is started without a console window (`CREATE_NO_WINDOW`), with stdin on the
//! null device, and is assigned to one process-wide Job Object with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so no child outlives this process. stdout is read on
//! its own thread and stderr on another, so a full pipe can never block the child. The timeout
//! and the cancel token both kill the child, and no call returns while its child still runs.

use std::ffi::OsString;
use std::io::Read;
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use dvf_model::{CancelToken, ErrorKind, MediaError};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, TerminateProcess};

/// The most stderr bytes kept for an error message (the tail of the output).
pub const STDERR_TAIL: usize = 4096;
/// How often the wait loop looks at the cancel flag and the deadline.
const POLL: Duration = Duration::from_millis(20);

/// The process-wide job handle, created once. 0 when the job could not be made.
fn job() -> HANDLE {
    static JOB: OnceLock<usize> = OnceLock::new();
    let h = *JOB.get_or_init(|| {
        // SAFETY: plain Win32 calls with valid pointers; the handle lives for the whole process.
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return 0;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            h as usize
        }
    });
    h as HANDLE
}

fn assign_to_job(child: &Child) {
    let job = job();
    if !job.is_null() {
        // SAFETY: both handles are valid for the duration of the call. A failure leaves the
        // child outside the job; the runner still kills it on every exit path.
        unsafe {
            AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE);
        }
    }
}

fn terminate(handle: &OwnedHandle) {
    // SAFETY: the handle is an owned, valid process handle. Terminating an exited process fails
    // harmlessly.
    unsafe {
        TerminateProcess(handle.as_raw_handle() as HANDLE, 1);
    }
}

/// Starts `program` with no window, stdin on the null device and piped stdout and stderr.
fn spawn(program: &Path, args: &[OsString]) -> Result<Child, MediaError> {
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| {
            MediaError::new(
                ErrorKind::Io,
                format!("cannot start {}: {e}", program.display()),
            )
        })?;
    assign_to_job(&child);
    Ok(child)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// stdout reached its end.
    Eof,
    /// The callback asked to stop.
    Stopped,
    TimedOut,
    Cancelled,
}

fn tail_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

/// Runs `program` and hands each stdout chunk to `on_chunk`, in order, on this thread.
/// When `on_chunk` returns false, the child is killed and the call returns `Ok`.
/// A non-zero exit gives an error with the stderr tail (at most 4 KiB).
pub fn run_streaming(
    program: &Path,
    args: &[OsString],
    timeout: Duration,
    cancel: &CancelToken,
    on_chunk: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<(), MediaError> {
    if cancel.is_cancelled() {
        return Err(MediaError::new(ErrorKind::Cancelled, "cancelled"));
    }
    let start = Instant::now();
    let deadline = start + timeout;
    let mut child = spawn(program, args)?;
    let killer = match child.as_handle().try_clone_to_owned() {
        Ok(h) => Arc::new(h),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(MediaError::new(
                ErrorKind::Io,
                format!("process handle: {e}"),
            ));
        }
    };
    let cancel_killer = Arc::clone(&killer);
    // Kept for the whole call: a cancel from any thread kills the child at once.
    let _cancel_guard = cancel.on_cancel(Box::new(move || terminate(&cancel_killer)));

    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let (tx, rx) = sync_channel::<Vec<u8>>(8);
    let out_thread = thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let err_thread = thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stderr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    tail.extend_from_slice(&buf[..n]);
                    if tail.len() > 2 * STDERR_TAIL {
                        tail.drain(..tail.len() - STDERR_TAIL);
                    }
                }
            }
        }
        if tail.len() > STDERR_TAIL {
            tail.drain(..tail.len() - STDERR_TAIL);
        }
        tail
    });

    let mut end = End::Eof;
    loop {
        if cancel.is_cancelled() {
            end = End::Cancelled;
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            end = End::TimedOut;
            break;
        }
        match rx.recv_timeout((deadline - now).min(POLL)) {
            Ok(chunk) => {
                if !on_chunk(&chunk) {
                    end = End::Stopped;
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    // stdout is closed: wait for the exit, still under the deadline and the cancel flag.
    let mut status = None;
    if end == End::Eof {
        loop {
            match child.try_wait() {
                Ok(Some(s)) => {
                    status = Some(s);
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
            if cancel.is_cancelled() {
                end = End::Cancelled;
                break;
            }
            if Instant::now() >= deadline {
                end = End::TimedOut;
                break;
            }
            thread::sleep(POLL.min(Duration::from_millis(5)));
        }
    }
    if status.is_none() {
        terminate(&killer);
    }
    // Unblock the reader if it waits on a full channel, then reap the child and the threads.
    drop(rx);
    let waited = child.wait();
    let _ = out_thread.join();
    let tail = err_thread.join().unwrap_or_default();
    if cancel.is_cancelled() && end != End::Stopped && status.is_none_or(|s| !s.success()) {
        end = End::Cancelled;
    }

    match end {
        End::Stopped => Ok(()),
        End::Cancelled => Err(MediaError::new(ErrorKind::Cancelled, "cancelled")),
        End::TimedOut => Err(MediaError::new(
            ErrorKind::Timeout,
            format!(
                "{} timed out after {:.1} s; {}",
                program_name(program),
                timeout.as_secs_f64(),
                tail_text(&tail)
            ),
        )),
        End::Eof => {
            let status = match status {
                Some(s) => s,
                None => waited
                    .map_err(|e| MediaError::new(ErrorKind::Io, format!("wait failed: {e}")))?,
            };
            if status.success() {
                Ok(())
            } else {
                Err(MediaError::new(
                    ErrorKind::Other,
                    format!(
                        "{} failed ({status}): {}",
                        program_name(program),
                        tail_text(&tail)
                    ),
                ))
            }
        }
    }
}

/// Runs `program` and returns its whole stdout. A non-zero exit gives an error with the stderr
/// tail (at most 4 KiB).
pub fn run_capture(
    program: &Path,
    args: &[OsString],
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::new();
    run_streaming(program, args, timeout, cancel, &mut |chunk| {
        out.extend_from_slice(chunk);
        true
    })?;
    Ok(out)
}

fn program_name(program: &Path) -> String {
    program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.display().to_string())
}

/// Builds an argument list from string slices.
pub(crate) fn os_args<I, S>(items: I) -> Vec<OsString>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    items.into_iter().map(Into::into).collect()
}
