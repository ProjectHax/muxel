//! Starting a program on a new terminal, again if macOS took that terminal away.

use anyhow::Result;
use portable_pty::{Child, CommandBuilder, PtyPair};

/// Each needs another program to exit at the wrong moment, so a few are plenty.
const MAX_REOPENS: usize = 3;

/// Start `builder` on `pair`, and return the terminal it runs on: `pair`, or a new
/// one from `reopen`.
///
/// When a program that owns a terminal exits, macOS closes its files, which frees
/// the terminal's number, and only then revokes every terminal with that number.
/// One opened in between is revoked too, and claiming it in the child fails with
/// `EBADF`. The program hasn't started by then, so nothing runs twice.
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
fn was_revoked(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error)
        == Some(libc::EBADF)
}

#[cfg(not(unix))]
fn was_revoked(_error: &anyhow::Error) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::{MAX_REOPENS, spawn_on_pty};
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
        native().openpty(PtySize::default()).unwrap()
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
