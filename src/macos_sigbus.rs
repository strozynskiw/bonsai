//! A forced unmount can take the executable's code pages away on macOS.
//! Rust's stack overflow handler normally restores SIG_DFL itself on an
//! unrelated SIGBUS. If the handler's own page is gone, fetching it faults
//! again before it can do that. Each running thread can spin in the kernel.

use std::io;
use std::ptr;

use anyhow::Context;
use nix::libc;

/// Let the kernel reset SIGBUS on entry, preserving Rust's first diagnostic
/// and making a second fault fatal even when no Bonsai code can run.
/// Called once at startup, before spawning any workers.
///
/// # Errors
/// Returns an error if macOS cannot read or update the signal disposition.
#[allow(
    unsafe_code,
    reason = "sigaction is the only way to update the existing handler's flags"
)]
pub(crate) fn guard_executable_faults() -> anyhow::Result<()> {
    let bus = disposition(libc::SIGBUS).context("reading SIGBUS disposition")?;
    let segv = disposition(libc::SIGSEGV).context("reading SIGSEGV disposition")?;
    let Some(bus) = one_shot_action(bus, segv) else {
        return Ok(());
    };
    // SAFETY: Reinstall the action returned by macOS, with its handler,
    // calling convention and mask intact. No previous action is requested.
    if unsafe { libc::sigaction(libc::SIGBUS, &bus, ptr::null_mut()) } == -1 {
        return Err(io::Error::last_os_error()).context("setting one-shot SIGBUS handler");
    }
    Ok(())
}

fn one_shot_action(mut bus: libc::sigaction, segv: libc::sigaction) -> Option<libc::sigaction> {
    // Rust installs the same alternate-stack handler for both faults. Leave
    // inherited dispositions and unrelated signal handlers alone.
    let rust_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    if matches!(bus.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN)
        || bus.sa_sigaction != segv.sa_sigaction
        || bus.sa_flags & rust_flags != rust_flags
    {
        return None;
    }
    bus.sa_flags |= libc::SA_RESETHAND;
    Some(bus)
}

#[allow(unsafe_code, reason = "nix has no read-only sigaction query")]
fn disposition(signal: libc::c_int) -> io::Result<libc::sigaction> {
    let mut action = libc::sigaction {
        sa_sigaction: libc::SIG_DFL,
        sa_flags: 0,
        sa_mask: 0,
    };
    // SAFETY: A null new action only queries the disposition. The output
    // points to a writable sigaction for the entire call.
    if unsafe { libc::sigaction(signal, ptr::null(), &mut action) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_fault_keeps_the_rust_handler_and_resets_it_on_entry() -> anyhow::Result<()> {
        // Darwin can omit SA_RESETHAND when reading back a disposition.
        // Inspect the action we pass in, without mutating the test process.
        let before = disposition(libc::SIGBUS)?;
        let segv = disposition(libc::SIGSEGV)?;
        let after = one_shot_action(before, segv).context("expected Rust's stack handler")?;
        assert_eq!(after.sa_flags, before.sa_flags | libc::SA_RESETHAND);
        assert_eq!(after.sa_sigaction, before.sa_sigaction);
        assert_eq!(after.sa_mask, before.sa_mask);
        Ok(())
    }

    #[test]
    fn leaves_other_dispositions_alone() -> io::Result<()> {
        let mut bus = disposition(libc::SIGBUS)?;
        let segv = disposition(libc::SIGSEGV)?;
        bus.sa_flags &= !libc::SA_ONSTACK;
        assert!(one_shot_action(bus, segv).is_none());
        bus = segv;
        bus.sa_sigaction = libc::SIG_IGN;
        assert!(one_shot_action(bus, bus).is_none());
        bus.sa_sigaction = libc::SIG_DFL;
        assert!(one_shot_action(bus, bus).is_none());
        Ok(())
    }
}
