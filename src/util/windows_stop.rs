//! Requests from Windows to end the program, which Unix sends as signals.

use std::io;

use tokio::signal::windows::{
    CtrlBreak, CtrlClose, CtrlLogoff, CtrlShutdown, ctrl_break, ctrl_close, ctrl_logoff,
    ctrl_shutdown,
};

/// Waits for a closed console window, Ctrl+Break, signing out or shutdown.
/// Windows ends the program a few seconds after most of these.
#[derive(Debug)]
pub(crate) struct StopRequests {
    interrupt: CtrlBreak,
    close: CtrlClose,
    logoff: CtrlLogoff,
    shutdown: CtrlShutdown,
}

impl StopRequests {
    /// Start listening. Requests from now on are kept until [`Self::recv`].
    ///
    /// # Errors
    ///
    /// Fails if Windows refuses the handler.
    pub(crate) fn listen() -> io::Result<Self> {
        Ok(Self {
            interrupt: ctrl_break()?,
            close: ctrl_close()?,
            logoff: ctrl_logoff()?,
            shutdown: ctrl_shutdown()?,
        })
    }

    /// Wait for the next request.
    pub(crate) async fn recv(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.close.recv() => {}
            _ = self.logoff.recv() => {}
            _ = self.shutdown.recv() => {}
        }
    }
}
