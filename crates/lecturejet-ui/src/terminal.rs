use std::io::{self, IsTerminal, Write};

pub fn terminals_usable() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

pub(crate) fn stderr_is_terminal() -> bool {
    io::stderr().is_terminal()
}

#[derive(Debug)]
pub struct TerminalGuard {
    _private: (),
}

impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        if !terminals_usable() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "stdin and stderr must be terminals",
            ));
        }
        let mut stderr = io::stderr().lock();
        crossterm::execute!(stderr, crossterm::cursor::Hide).map_err(io::Error::other)?;
        Ok(Self { _private: () })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stderr = io::stderr().lock();
        let _ = crossterm::execute!(stderr, crossterm::cursor::Show);
        let _ = stderr.flush();
    }
}

pub(crate) struct RawModeGuard;

impl RawModeGuard {
    pub(crate) fn enter() -> io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}
