//! A command that this program runs beside its own work.

use std::process::{Child, Command, ExitCode, ExitStatus};
use std::thread;
use std::time::Duration;

use crate::{Told, told};

/// How often a command that outlives the work beside it is looked at.
const WARD_LOOK: Duration = Duration::from_millis(100);

/// A command this program runs and whose end ends what this program does: a game, as a
/// rule.
pub struct Ward {
    child: Child,
    ended: Option<ExitStatus>,
    /// How many of the signals this program was sent have been dealt with.
    seen: u32,
}

impl Ward {
    /// Start `command` with this program's input and output, and with `set` added to what
    /// it finds in its environment.
    pub fn start(command: &[String], set: &[(String, String)]) -> Result<Ward, String> {
        let Some((program, arguments)) = command.split_first() else {
            return Err("-- is followed by the command to run".to_string());
        };
        let child = Command::new(program)
            .args(arguments)
            .envs(set.iter().map(|(name, value)| (name, value)))
            .spawn()
            .map_err(|e| format!("cannot start {program}: {e}"))?;
        Ok(Ward { child, ended: None, seen: told().count })
    }

    /// Whether it has ended.
    pub fn has_ended(&mut self) -> bool {
        if self.ended.is_none() {
            // A failure to ask is not an end: the command is waited for until it says so.
            self.ended = self.child.try_wait().ok().flatten();
        }
        self.ended.is_some()
    }

    /// Pass on a signal this program was sent to stop it, as one that only looks after the
    /// command should. What the kernel told every program of the terminal itself is not
    /// said twice.
    fn pass_on(&mut self, told: Told) {
        if told.count == self.seen {
            return;
        }
        self.seen = told.count;
        if !told.by_kernel && !self.has_ended() {
            // SAFETY: the command has not been waited for, so the number is still its own.
            unsafe { libc::kill(self.child.id() as libc::pid_t, told.signal) };
        }
    }

    /// Wait for it to end, passing on what this program is told meanwhile. Gives what it
    /// ended with, in the way a shell does.
    pub fn see_out(mut self, told: impl Fn() -> Told) -> ExitCode {
        loop {
            if self.has_ended() {
                break;
            }
            self.pass_on(told());
            thread::sleep(WARD_LOOK);
        }
        let Some(status) = self.ended else {
            return ExitCode::FAILURE;
        };
        match (status.code(), std::os::unix::process::ExitStatusExt::signal(&status)) {
            (Some(code), _) => ExitCode::from(code as u8),
            // Ended by a signal: 128 and its number, as shells say it.
            (None, Some(signal)) => ExitCode::from((128 + signal) as u8),
            (None, None) => ExitCode::FAILURE,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    use super::*;

    fn shell(script: &str) -> Ward {
        Ward::start(&["sh".to_string(), "-c".to_string(), script.to_string()], &[]).unwrap()
    }

    /// Nothing was told.
    fn quiet() -> Told {
        Told { count: 0, signal: 0, by_kernel: false }
    }

    #[test]
    fn a_command_ends_with_what_it_ended_with() {
        assert_eq!(shell("exit 7").see_out(quiet), ExitCode::from(7));
        assert_eq!(shell("exit 0").see_out(quiet), ExitCode::SUCCESS);
        // Ended by a signal: 128 and its number.
        assert_eq!(shell("kill -TERM $$").see_out(quiet), ExitCode::from(128 + 15));
    }

    #[test]
    fn a_command_that_cannot_start_says_so_before_anything_else() {
        let error = Ward::start(&["/nowhere/at/all".to_string()], &[]).map(|_| ()).unwrap_err();
        assert!(error.contains("cannot start /nowhere/at/all"), "{error}");
        assert!(Ward::start(&[], &[]).is_err());
    }

    #[test]
    fn a_command_finds_what_was_added_to_its_environment() {
        let set = [("PAD_HAPTICS_TEST_WORD".to_string(), "seven".to_string())];
        let script = "test \"$PAD_HAPTICS_TEST_WORD\" = seven && test -n \"$PATH\"";
        let ward = Ward::start(&["sh".to_string(), "-c".to_string(), script.to_string()], &set).unwrap();
        assert_eq!(ward.see_out(quiet), ExitCode::SUCCESS, "it has the new word and kept the old ones");
    }

    #[test]
    fn a_signal_from_a_program_is_passed_on_and_one_from_the_terminal_is_not() {
        // It says when it is ready, so the signal does not arrive before its trap is set.
        let script = "trap 'exit 9' TERM; echo ready; while :; do sleep 0.02; done";
        let ready = |ward: &mut Ward| {
            let mut out = ward.child.stdout.take().unwrap();
            let mut line = [0u8; 6];
            out.read_exact(&mut line).unwrap();
        };
        let start = || {
            let mut command = Command::new("sh");
            command.args(["-c", script]).stdout(Stdio::piped());
            let mut ward = Ward { child: command.spawn().unwrap(), ended: None, seen: 0 };
            ready(&mut ward);
            ward
        };

        let mut ward = start();
        // The terminal has told it already, so it is not told again.
        ward.pass_on(Told { count: 1, signal: libc::SIGTERM, by_kernel: true });
        thread::sleep(Duration::from_millis(150));
        assert!(!ward.has_ended());
        // The same signal is not passed on twice.
        ward.pass_on(Told { count: 1, signal: libc::SIGTERM, by_kernel: false });
        thread::sleep(Duration::from_millis(150));
        assert!(!ward.has_ended());
        // One that a program sent to this one alone is.
        ward.pass_on(Told { count: 2, signal: libc::SIGTERM, by_kernel: false });
        assert_eq!(ward.see_out(quiet), ExitCode::from(9));

        // And while it is waited for, what arrives is passed on as well.
        let ward = start();
        let later = Instant::now() + Duration::from_millis(250);
        let code = ward.see_out(|| {
            if Instant::now() < later {
                quiet()
            } else {
                Told { count: 1, signal: libc::SIGTERM, by_kernel: false }
            }
        });
        assert_eq!(code, ExitCode::from(9));
    }
}
