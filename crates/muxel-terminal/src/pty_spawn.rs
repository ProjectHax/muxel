//! Opening a terminal and starting a program on it, again if macOS took that
//! terminal away.

use anyhow::Result;
use portable_pty::{Child, CommandBuilder, PtyPair};

/// Each needs another program to exit at the wrong moment, so a few are plenty.
const MAX_REOPENS: usize = 3;

/// Open a terminal with `open`.
///
/// When a program that owns a terminal exits, macOS closes its files, which frees
/// the terminal's number, and only then revokes every terminal with that number.
/// One opened in between is revoked too. Its two ends are opened one after the
/// other, and when it goes between them, the second fails with `ENXIO`. So does
/// every try when there are no terminals left, and then the last error is returned.
pub(crate) fn open_pty(open: impl Fn() -> Result<PtyPair>) -> Result<PtyPair> {
    for _ in 0..MAX_REOPENS {
        match open() {
            Err(error) if went_while_opening(&error) => {
                log::warn!("a new terminal went away while it was opened; reopening");
            }
            opened => return opened,
        }
    }
    open()
}

/// Start `builder` on `pair`, and return the terminal it runs on: `pair`, or a new
/// one from `reopen`.
///
/// A terminal can be revoked after it was opened too (see [`open_pty`]), and
/// claiming it in the child fails with `EBADF`. The program hasn't started by then,
/// so nothing runs twice.
pub(crate) fn spawn_on_pty(
    mut pair: PtyPair,
    builder: CommandBuilder,
    reopen: impl Fn() -> Result<PtyPair>,
) -> Result<(PtyPair, Box<dyn Child + Send + Sync>)> {
    for _ in 0..MAX_REOPENS {
        match pair.slave.spawn_command(builder.clone()) {
            Err(error) if was_revoked(&error) => {
                log::warn!("a new terminal was revoked before its program started; reopening");
                pair = reopen()?;
            }
            child => return Ok((pair, child?)),
        }
    }
    let child = pair.slave.spawn_command(builder)?;
    Ok((pair, child))
}

#[cfg(unix)]
fn errno(error: &anyhow::Error) -> Option<i32> {
    error.downcast_ref::<std::io::Error>()?.raw_os_error()
}

#[cfg(unix)]
fn went_while_opening(error: &anyhow::Error) -> bool {
    errno(error) == Some(libc::ENXIO)
}

#[cfg(unix)]
fn was_revoked(error: &anyhow::Error) -> bool {
    errno(error) == Some(libc::EBADF)
}

#[cfg(not(unix))]
fn went_while_opening(_error: &anyhow::Error) -> bool {
    false
}

#[cfg(not(unix))]
fn was_revoked(_error: &anyhow::Error) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::{MAX_REOPENS, open_pty, spawn_on_pty};
    use anyhow::Context as _;
    use portable_pty::{
        Child, CommandBuilder, PtyPair, PtySize, SlavePty, native_pty_system as native,
    };
    use std::cell::Cell;
    use std::io;

    /// A terminal whose program can't start, for the reason in `errno`.
    struct Failing {
        errno: i32,
    }

    impl SlavePty for Failing {
        fn spawn_command(&self, _: CommandBuilder) -> anyhow::Result<Box<dyn Child + Send + Sync>> {
            Err(io::Error::from_raw_os_error(self.errno).into())
        }
    }

    fn open() -> PtyPair {
        open_pty(|| native().openpty(PtySize::default())).unwrap()
    }

    /// What opening a terminal returns when it fails with `errno`.
    fn cannot_open(errno: i32) -> anyhow::Result<PtyPair> {
        Err(io::Error::from_raw_os_error(errno)).context("open pty")
    }

    #[test]
    fn a_terminal_that_goes_while_it_is_opened_is_replaced() {
        let tries = Cell::new(0);
        let opened = open_pty(|| {
            tries.set(tries.get() + 1);
            if tries.get() == 1 {
                return cannot_open(libc::ENXIO);
            }
            Ok(open())
        });
        assert!(opened.is_ok());
        assert_eq!(tries.get(), 2);
    }

    #[test]
    fn opening_gives_up_after_a_few_tries_and_at_once_for_any_other_reason() {
        for (errno, expected) in [(libc::ENXIO, MAX_REOPENS + 1), (libc::EMFILE, 1)] {
            let tries = Cell::new(0);
            let opened = open_pty(|| {
                tries.set(tries.get() + 1);
                cannot_open(errno)
            });
            assert_eq!(super::errno(&opened.err().unwrap()), Some(errno));
            assert_eq!(tries.get(), expected);
        }
    }

    fn failing(errno: i32) -> PtyPair {
        PtyPair {
            slave: Box::new(Failing { errno }),
            master: open().master,
        }
    }

    #[test]
    fn a_revoked_terminal_is_replaced_and_the_program_starts_on_the_new_one() {
        let opened = Cell::new(0);
        let (pair, mut child) = spawn_on_pty(
            failing(libc::EBADF),
            CommandBuilder::new("/bin/cat"),
            || {
                opened.set(opened.get() + 1);
                Ok(open())
            },
        )
        .unwrap();
        assert_eq!(opened.get(), 1);
        // The program is on the terminal that came back, which hangs up when dropped.
        assert_eq!(
            pair.master.process_group_leader(),
            child.process_id().map(|pid| pid as i32)
        );
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_terminal_that_is_always_revoked_ends_in_the_error() {
        let opened = Cell::new(0);
        let result = spawn_on_pty(
            failing(libc::EBADF),
            CommandBuilder::new("/bin/cat"),
            || {
                opened.set(opened.get() + 1);
                Ok(failing(libc::EBADF))
            },
        );
        assert!(result.is_err());
        assert_eq!(opened.get(), MAX_REOPENS);
    }

    #[test]
    fn any_other_failure_is_not_retried() {
        let result = spawn_on_pty(
            failing(libc::ENOENT),
            CommandBuilder::new("/bin/cat"),
            || panic!("opened another terminal"),
        );
        assert!(result.is_err());
    }
}
