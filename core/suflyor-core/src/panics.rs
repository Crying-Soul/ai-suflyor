//! A panic anywhere in the core ends the process, so the UI restarts it (and reopens the call).
//! Without this a panicking audio or STT thread dies alone and the core runs on deaf.
//! Panics the core expects and recovers from go through [`tolerate`].

use std::cell::Cell;
use std::panic::{self, UnwindSafe};

thread_local! {
    static TOLERATED: Cell<bool> = const { Cell::new(false) };
}

/// Exit code of a panic; the UI logs it with the panic message from stderr.
pub const EXIT_CODE: i32 = 101;

/// Installs the hook: the default report on stderr, then exit unless inside [`tolerate`].
pub fn exit_on_panic() {
    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        report(info);
        if !TOLERATED.get() {
            crate::call::flush_timeout(std::time::Duration::from_millis(300));
            std::process::exit(EXIT_CODE);
        }
    }));
}

/// `catch_unwind` for code known to panic on bad input (a third-party parser): the core goes on.
pub fn tolerate<R>(f: impl FnOnce() -> R + UnwindSafe) -> std::thread::Result<R> {
    let was = TOLERATED.replace(true);
    let r = panic::catch_unwind(f);
    TOLERATED.set(was);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const CHILD: &str = "SUFLYOR_PANIC_CHILD";

    /// Runs `case` in a fresh copy of this test binary: the hook ends that process, not the test run.
    fn child(case: &str) -> i32 {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "panics::tests::child_entry", "--nocapture", "--test-threads=1"])
            .env(CHILD, case)
            .output()
            .unwrap();
        out.status.code().unwrap_or(-1)
    }

    #[test]
    fn child_entry() {
        let Ok(case) = std::env::var(CHILD) else { return };
        exit_on_panic();
        match case.as_str() {
            "thread" => {
                let _ = std::thread::spawn(|| panic!("worker died")).join();
            }
            "tolerated" => assert!(tolerate(|| panic!("bad pdf")).is_err()),
            _ => unreachable!(),
        }
        std::process::exit(0);
    }

    #[test]
    fn a_thread_panic_ends_the_process_and_a_tolerated_one_does_not() {
        assert_eq!(child("thread"), EXIT_CODE);
        assert_eq!(child("tolerated"), 0);
    }
}
