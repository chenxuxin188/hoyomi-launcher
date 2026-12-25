//! Keeps Windows awake while a task is at work.
//!
//! Windows puts a computer to sleep once nobody has touched it for a while,
//! however much it is downloading or copying: only the keyboard and the mouse
//! count. A game left to install overnight would stop within the half hour.
//! So for as long as a task is at work Windows is asked not to. Only that:
//! the screen may still go dark, and a sleep the user asks for (the power
//! button, the lid) happens as ever.

use crate::task::Phase;
use parking_lot::Mutex;

/// Whether a task in this state is at work, and so a reason to stay awake.
/// A pause stops a download or a copy and nothing else: a task that is
/// reading files or finishing goes on doing so whatever its pause says.
pub fn at_work(phase: Phase, paused: bool) -> bool {
    match phase {
        Phase::Done | Phase::Failed | Phase::Cancelled => false,
        Phase::Downloading => !paused,
        Phase::Preparing | Phase::Scanning | Phase::Reusing | Phase::Finalizing => true,
    }
}

#[derive(Debug, PartialEq)]
enum Change {
    None,
    Taken,
    /// Windows said no, with this error.
    Refused(u32),
    GivenBack,
}

/// The request to stay awake, if it is held. It is asked about every couple
/// of seconds while a task runs, and only a change does anything.
struct Holder<R> {
    held: Option<R>,
    /// Windows said no: it is not asked again and again.
    refused: bool,
    /// The launcher is on its way out, and takes nothing any more.
    over: bool,
}

impl<R> Holder<R> {
    const fn new() -> Self {
        Self { held: None, refused: false, over: false }
    }

    fn set(&mut self, on: bool, take: impl FnOnce() -> Result<R, u32>) -> Change {
        match (on, self.held.is_some()) {
            (true, false) if !self.refused && !self.over => match take() {
                Ok(request) => {
                    self.held = Some(request);
                    Change::Taken
                }
                Err(code) => {
                    self.refused = true;
                    Change::Refused(code)
                }
            },
            (false, true) => {
                self.held = None;
                Change::GivenBack
            }
            _ => Change::None,
        }
    }
}

static HOLDER: Mutex<Holder<Request>> = Mutex::new(Holder::new());

fn record(change: Change) {
    match change {
        Change::None => {}
        Change::Taken => crate::note!("a task is at work: Windows is asked not to go to sleep"),
        Change::Refused(code) => crate::note!("Windows would not be asked to stay awake (error {})", code),
        Change::GivenBack => crate::note!("no task is at work: Windows may go to sleep again"),
    }
}

/// Says whether a task is at work now: Windows is asked to stay awake
/// while one is, and let off when none is. To be called wherever the tasks
/// are looked at anyway (the tray icon's timer, the progress line of a
/// command-line run); it costs nothing while nothing has changed.
pub fn keep(on: bool) {
    let change = HOLDER.lock().set(on, Request::take);
    record(change);
}

/// The launcher is about to exit: Windows is let off, for good.
pub fn end() {
    let change = {
        let mut holder = HOLDER.lock();
        holder.over = true;
        holder.set(false, Request::take)
    };
    if change == Change::GivenBack {
        crate::note!("the launcher is closing: Windows may go to sleep again");
    }
}

/// A power request of Windows: the system is to stay awake until it is dropped.
#[cfg(windows)]
struct Request(isize);

#[cfg(windows)]
impl Request {
    fn take() -> Result<Request, u32> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Power::{PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest};
        use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
        // What `powercfg /requests` gives as the reason.
        let mut reason: Vec<u16> = "A game is being downloaded, checked or moved".encode_utf16().chain(Some(0)).collect();
        let context = REASON_CONTEXT {
            // POWER_REQUEST_CONTEXT_VERSION.
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 { SimpleReasonString: reason.as_mut_ptr() },
        };
        unsafe {
            let handle = PowerCreateRequest(&context);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(GetLastError());
            }
            // The system, not the display: the screen turns off as it would.
            if PowerSetRequest(handle, PowerRequestSystemRequired) == 0 {
                let code = GetLastError();
                CloseHandle(handle);
                return Err(code);
            }
            Ok(Request(handle as isize))
        }
    }
}

#[cfg(windows)]
impl Drop for Request {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::Power::{PowerClearRequest, PowerRequestSystemRequired};
        unsafe {
            PowerClearRequest(self.0 as HANDLE, PowerRequestSystemRequired);
            CloseHandle(self.0 as HANDLE);
        }
    }
}

#[cfg(not(windows))]
struct Request;

#[cfg(not(windows))]
impl Request {
    fn take() -> Result<Request, u32> {
        Ok(Request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_keeps_the_computer_awake_while_it_is_at_work() {
        // Whatever it is doing, until it has ended one way or another.
        for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Downloading, Phase::Finalizing] {
            assert!(at_work(phase, false), "{:?}", phase);
        }
        for phase in [Phase::Done, Phase::Failed, Phase::Cancelled] {
            assert!(!at_work(phase, false), "{:?}", phase);
            assert!(!at_work(phase, true), "{:?}", phase);
        }
        // A paused download or copy is at rest: the computer may sleep.
        assert!(!at_work(Phase::Downloading, true));
        // A pause set while downloading stops nothing that comes after.
        for phase in [Phase::Preparing, Phase::Scanning, Phase::Reusing, Phase::Finalizing] {
            assert!(at_work(phase, true), "{:?}", phase);
        }
    }

    #[test]
    fn several_tasks_keep_it_awake_until_the_last_is_at_rest() {
        let any = |tasks: &[(Phase, bool)]| tasks.iter().any(|(phase, paused)| at_work(*phase, *paused));
        assert!(!any(&[]));
        assert!(any(&[(Phase::Downloading, true), (Phase::Scanning, false)]));
        assert!(any(&[(Phase::Done, false), (Phase::Downloading, false)]));
        assert!(!any(&[(Phase::Downloading, true), (Phase::Failed, false), (Phase::Downloading, true)]));
    }

    #[test]
    fn windows_is_asked_once_and_let_off_once() {
        let asked = std::cell::Cell::new(0);
        let take = || {
            asked.set(asked.get() + 1);
            Ok(())
        };
        let mut holder = Holder::new();
        assert_eq!(holder.set(false, take), Change::None);
        assert_eq!(holder.set(true, take), Change::Taken);
        // Asked about every two seconds for as long as the task runs.
        for _ in 0..5 {
            assert_eq!(holder.set(true, take), Change::None);
        }
        assert_eq!(asked.get(), 1);
        assert_eq!(holder.set(false, take), Change::GivenBack);
        assert_eq!(holder.set(false, take), Change::None);
        // Paused and gone on with, or another task: asked anew.
        assert_eq!(holder.set(true, take), Change::Taken);
        assert_eq!(asked.get(), 2);

        // On the way out it is given back, and not taken again by a task
        // that is still winding down.
        holder.over = true;
        assert_eq!(holder.set(false, take), Change::GivenBack);
        assert_eq!(holder.set(true, take), Change::None);
        assert_eq!(asked.get(), 2);
        assert!(holder.held.is_none());
    }

    #[test]
    fn a_refusal_is_not_asked_about_again() {
        let asked = std::cell::Cell::new(0);
        let take = || -> Result<(), u32> {
            asked.set(asked.get() + 1);
            Err(5)
        };
        let mut holder = Holder::new();
        assert_eq!(holder.set(true, take), Change::Refused(5));
        assert_eq!(holder.set(true, take), Change::None);
        assert_eq!(holder.set(false, take), Change::None);
        assert_eq!(asked.get(), 1);
    }

    /// The request itself: Windows takes it, as often as it is asked.
    #[cfg(windows)]
    #[test]
    fn windows_takes_the_request() {
        let first = Request::take().expect("the request is taken");
        drop(first);
        let again = Request::take().expect("and taken again after it was given back");
        assert_ne!(again.0, 0);
    }
}
