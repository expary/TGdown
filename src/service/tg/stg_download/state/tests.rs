use super::*;
use crate::service::tg::test_fixtures::filter_task;

#[test]
fn scheduler_and_worker_admission_agree_and_only_one_worker_can_start() {
    for (status, monitor, running, pause, allowed) in [
        ("pending", false, false, false, true),
        ("pending", true, true, false, false),
        ("pending", true, false, true, false),
        ("monitoring", true, false, false, true),
        ("monitoring", false, false, false, false),
        ("monitoring", true, false, true, false),
        ("running", true, false, false, false),
        ("pausing", true, true, true, false),
        ("paused", true, false, false, false),
        ("error", true, false, false, false),
        ("completed", false, false, false, false),
        ("legacy-unknown", true, false, false, false),
    ] {
        let mut state = DownloadTaskState::new(filter_task());
        state.task.status = status.into();
        state.task.monitor = monitor;
        state.running = running;
        state.pause_requested = pause;
        assert_eq!(can_start(&state), allowed, "{status}");
        let admitted = admit(&mut state);
        assert_eq!(admitted.is_some(), allowed, "{status}");
        assert!(admit(&mut state).is_none(), "{status}");
        assert_eq!(state.running, running || allowed);
        assert_eq!(state.task.status, if allowed { "running" } else { status });
    }
}

#[test]
fn only_committed_pause_signals_the_running_cycle_and_resume_gets_a_fresh_token() {
    let mut state = DownloadTaskState::new(filter_task());
    state.task.status = "pending".into();
    let cycle = admit(&mut state).unwrap();
    let pause = pause_transition(&state, true).unwrap();
    assert_eq!(pause.task.status, "pausing");
    assert!(!cycle.cancel.is_cancelled());
    apply_control(&mut state, pause);
    assert!(cycle.cancel.is_cancelled());
    assert!(pause_transition(&state, false).is_err());
    assert!(check_delete(&state).is_err());
    let end = end_snapshot(state.snapshot(), Ok(None), false);
    apply_completion(&mut state, end, &Ok(()));
    assert_eq!(state.task.status, "paused");
    check_delete(&state).unwrap();
    let resume = pause_transition(&state, false).unwrap();
    assert!(!can_start(&state));
    apply_control(&mut state, resume);
    let next = admit(&mut state).unwrap();
    assert!(!next.cancel.is_cancelled());
    assert!(cycle.cancel.is_cancelled());
}

#[test]
fn terminal_transition_keeps_the_frozen_window_on_pause_or_failure() {
    for (monitor, pause, fail, status, cursor, frozen) in [
        (false, false, false, "completed", 25, None),
        (true, false, false, "monitoring", 25, None),
        (true, true, false, "paused", 15, Some(25)),
        (false, true, true, "error", 15, Some(25)),
        (true, false, true, "error", 15, Some(25)),
    ] {
        let mut state = DownloadTaskState::new(filter_task());
        state.task.monitor = monitor;
        state.task.status = "running".into();
        state.task.current_message_id = Some(19);
        state.pause_requested = pause;
        state.last_scanned_message_id = Some(15);
        state.pending_scan_through = Some(25);
        let outcome = if fail {
            Err(Error::Message("test".into()))
        } else {
            Ok(Some(30))
        };
        let next = end_snapshot(state.snapshot(), outcome, false);
        assert_eq!(next.task.status, status);
        assert_eq!(next.last_scanned_message_id, Some(cursor));
        assert_eq!(next.pending_scan_through, frozen);
        assert_eq!(next.task.current_message_id, None);
    }
}

#[test]
fn fairness_requires_a_frozen_drained_worker_and_preserves_the_cursor() {
    let mut state = DownloadTaskState::new(filter_task());
    state.task.status = "pending".into();
    state.last_scanned_message_id = Some(15);
    let _cycle = admit(&mut state).unwrap();
    assert!(!yield_frozen(&mut state, NextTurn::Files(4)));
    state.pending_scan_through = Some(40);
    state.active_downloads.insert(0);
    assert!(!yield_frozen(&mut state, NextTurn::Files(4)));
    state.active_downloads.clear();
    assert!(yield_frozen(&mut state, NextTurn::Files(4)));
    assert!(!state.running && can_start(&state));
    assert!(!yield_frozen(&mut state, NextTurn::Files(4)));
    let continued = admit(&mut state).unwrap();
    assert_eq!(continued.next_turn, Some(NextTurn::Files(4)));
    assert_eq!(continued.pending_scan_through, Some(40));
    assert_eq!(continued.after_message_id, Some(15));
    let pause = pause_transition(&state, true).unwrap();
    apply_control(&mut state, pause);
    assert!(!yield_frozen(&mut state, NextTurn::Files(4)));
    assert!(continued.cancel.is_cancelled());
    assert_eq!(state.task.status, "pausing");
}

#[test]
fn cancelling_the_initial_monitor_scan_does_not_invent_a_cursor() {
    let mut state = DownloadTaskState::new(filter_task());
    state.task.monitor = true;
    state.pause_requested = true;
    for cursor in [None, Some(0), Some(1234)] {
        let next = end_snapshot(state.snapshot(), Ok(cursor), true);
        assert_eq!(next.last_scanned_message_id, cursor);
        assert_eq!(next.task.status, "paused");
    }
}
