//! Terminal input health and redrawing.

use super::*;

#[cfg(unix)]
#[test]
fn tty_hangup_debounces_master_close_and_preserves_input() {
    let pair = nix::pty::openpty(None, None).unwrap();
    let mut watch = TtyHangupWatch {
        tty: Some(Arc::new(pair.slave)),
        consecutive_hangups: 0,
    };
    nix::unistd::write(&pair.master, b"x\n").unwrap();
    for _ in 0..TTY_HANGUP_CONSECUTIVE_LIMIT {
        assert!(!watch.poll_hangup());
    }
    let mut input = [0; 2];
    let tty = watch.tty.as_deref().unwrap();
    assert_eq!(nix::unistd::read(tty, &mut input).unwrap(), 2);
    assert_eq!(&input, b"x\n");
    drop(pair.master);
    for _ in 1..TTY_HANGUP_CONSECUTIVE_LIMIT {
        assert!(!watch.poll_hangup());
    }
    assert!(watch.poll_hangup());
}

#[test]
fn terminal_input_health_tolerates_normal_empty_polls() {
    let mut health = TerminalInputHealth::default();

    // Healthy idle polls: full-length waits that slept (cpu ≈ 0).
    for _ in 0..100 {
        assert!(!health.record_poll(false, EVENT_POLL_TIMEOUT, Duration::ZERO));
    }
}

#[test]
fn terminal_input_health_detects_repeated_fast_empty_polls() {
    let mut health = TerminalInputHealth::default();

    for _ in 0..TERMINAL_FAST_EMPTY_POLL_LIMIT.saturating_sub(1) {
        assert!(!health.record_poll(false, Duration::ZERO, Duration::ZERO));
    }

    assert!(health.record_poll(false, Duration::ZERO, Duration::ZERO));
}

#[test]
fn terminal_input_health_resets_after_real_event() {
    let mut health = TerminalInputHealth::default();

    for _ in 0..TERMINAL_FAST_EMPTY_POLL_LIMIT.saturating_sub(1) {
        assert!(!health.record_poll(false, Duration::ZERO, Duration::ZERO));
    }
    assert!(!health.record_poll(true, Duration::ZERO, Duration::ZERO));

    for _ in 0..TERMINAL_FAST_EMPTY_POLL_LIMIT.saturating_sub(1) {
        assert!(!health.record_poll(false, Duration::ZERO, Duration::ZERO));
    }
}

#[test]
fn terminal_input_health_detects_busy_spin_polls() {
    let mut health = TerminalInputHealth::default();

    // The dead-tty EOF spin: full-length empty polls whose CPU time tracks
    // wall time (crossterm hot-loops on a permanently-readable fd).
    for _ in 0..TERMINAL_BUSY_EMPTY_POLL_LIMIT.saturating_sub(1) {
        assert!(!health.record_poll(false, EVENT_POLL_TIMEOUT, EVENT_POLL_TIMEOUT));
    }

    assert!(health.record_poll(false, EVENT_POLL_TIMEOUT, EVENT_POLL_TIMEOUT));
}

#[test]
fn terminal_input_health_busy_spin_needs_dominant_cpu_share() {
    let mut health = TerminalInputHealth::default();

    // Half the wait on-CPU (scheduler noise, heavy frame) is below the 75%
    // spin threshold and must never accumulate toward an exit.
    for _ in 0..100 {
        assert!(!health.record_poll(false, EVENT_POLL_TIMEOUT, EVENT_POLL_TIMEOUT / 2));
    }
}

#[test]
fn terminal_input_health_busy_spin_resets_after_real_event() {
    let mut health = TerminalInputHealth::default();

    for _ in 0..TERMINAL_BUSY_EMPTY_POLL_LIMIT.saturating_sub(1) {
        assert!(!health.record_poll(false, EVENT_POLL_TIMEOUT, EVENT_POLL_TIMEOUT));
    }
    assert!(!health.record_poll(true, EVENT_POLL_TIMEOUT, EVENT_POLL_TIMEOUT));

    for _ in 0..TERMINAL_BUSY_EMPTY_POLL_LIMIT.saturating_sub(1) {
        assert!(!health.record_poll(false, EVENT_POLL_TIMEOUT, EVENT_POLL_TIMEOUT));
    }
}

#[test]
fn resize_event_requests_immediate_redraw() {
    assert!(terminal_event_requests_immediate_redraw(&Event::Resize(
        120, 40
    )));
    assert!(!terminal_event_requests_immediate_redraw(
        &Event::FocusGained
    ));
}

#[test]
fn pointer_motion_is_dropped_before_it_can_request_redraw() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })
    };

    // Bare motion floods events under all-motion capture and renders nothing;
    // it must not raise the refresh rate above the constant redraw cadence.
    assert!(terminal_event_is_pointer_motion(&mouse(
        MouseEventKind::Moved
    )));

    // State-changing pointer events keep their immediate redraw.
    assert!(!terminal_event_is_pointer_motion(&mouse(
        MouseEventKind::Down(MouseButton::Left)
    )));
    assert!(!terminal_event_is_pointer_motion(&mouse(
        MouseEventKind::Drag(MouseButton::Left)
    )));
    assert!(!terminal_event_is_pointer_motion(&mouse(
        MouseEventKind::ScrollDown
    )));
    assert!(!terminal_event_is_pointer_motion(&Event::Resize(120, 40)));
}

#[test]
fn redraw_interval_slows_down_idle_frames() {
    // "Active" is now any task in flight — the main agent, a background task, a
    // detached subagent, or a terminal (see `any_task_active`). At rest the
    // cadence drops to the 1s idle interval; with any work running it stays at
    // the 10 FPS active interval so on-screen spinners/timers animate smoothly.
    assert_eq!(redraw_interval(false), IDLE_REDRAW_INTERVAL);
    assert_eq!(redraw_interval(true), ACTIVE_REDRAW_INTERVAL);
}

#[test]
fn should_draw_frame_honors_requests_and_deadline() {
    let now = Instant::now();
    let later = now + Duration::from_secs(1);

    assert!(should_draw_frame(true, now, later));
    assert!(!should_draw_frame(false, now, later));
    assert!(should_draw_frame(false, later, later));
}

#[test]
fn hidden_subagent_activity_does_not_bypass_redraw_throttle() {
    assert!(!subagent_event_requests_redraw(
        crate::subagent::SubagentEvent::Activity,
        false,
    ));
    assert!(subagent_event_requests_redraw(
        crate::subagent::SubagentEvent::Activity,
        true,
    ));
    assert!(subagent_event_requests_redraw(
        crate::subagent::SubagentEvent::Finished,
        false,
    ));
}
