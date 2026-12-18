//! Two- and three-engine call flows over loopback. No audio handles are set, so the calls only
//! signal (the voice session itself is covered by the audio tests).

use super::*;
use crate::call::{CallState, EndReason};

/// Next call event, skipping presence, delivery noise and the call-log lines (`Event::CallEvent`).
async fn next_call(rx: &mut mpsc::Receiver<Event>) -> Event {
    loop {
        match next_non_presence(rx).await {
            Event::CallEvent { .. } => continue,
            e => return e,
        }
    }
}

async fn expect_incoming(rx: &mut mpsc::Receiver<Event>, from: &UserId, call_id: Uuid) {
    match next_call(rx).await {
        Event::CallIncoming { from: f, call_id: id, video } => {
            assert_eq!((&f, id, video), (from, call_id, false));
        }
        e => panic!("unexpected {e:?}"),
    }
}

async fn expect_started(rx: &mut mpsc::Receiver<Event>, peer: &UserId) {
    match next_call(rx).await {
        Event::CallStarted { peer: p, .. } => assert_eq!(&p, peer),
        e => panic!("unexpected {e:?}"),
    }
}

async fn expect_ended(rx: &mut mpsc::Receiver<Event>, peer: &UserId, want: EndReason) {
    match next_call(rx).await {
        Event::CallEnded { peer: p, reason, .. } => assert_eq!((&p, reason), (peer, want)),
        e => panic!("unexpected {e:?}"),
    }
}

#[tokio::test]
async fn call_rings_is_accepted_and_hung_up() {
    let ((a, mut ra), (b, mut rb)) = linked_pair().await;
    let call_id = a.start_call(&uid("bob"), false).await.unwrap();
    expect_incoming(&mut rb, &uid("amy"), call_id).await;
    assert!(matches!(a.call_state(), CallState::RingingOut { .. }));
    assert!(matches!(b.call_state(), CallState::RingingIn { .. }));

    b.accept_call().await;
    expect_started(&mut rb, &uid("amy")).await;
    expect_started(&mut ra, &uid("bob")).await;
    assert!(matches!(a.call_state(), CallState::Active { .. }));
    assert!(matches!(b.call_state(), CallState::Active { .. }));

    // mute / deafen / level without audio devices are harmless
    a.set_call_muted(true);
    a.set_call_deafened(true);
    assert_eq!(a.call_mic_level(), 0.0);

    // a mic test silences the mic until it stops; the user's own mute choice survives it
    a.set_call_muted(false);
    assert!(!a.call_mic_silenced());
    a.set_mic_test(true);
    assert!(a.call_mic_silenced());
    a.set_mic_test(false);
    assert!(!a.call_mic_silenced());
    a.set_call_muted(true);
    a.set_mic_test(true);
    a.set_mic_test(false);
    assert!(a.call_mic_silenced(), "still muted by the user");

    a.hangup().await;
    expect_ended(&mut ra, &uid("bob"), EndReason::LocalHangup).await;
    expect_ended(&mut rb, &uid("amy"), EndReason::RemoteHangup).await;
    assert_eq!(a.call_state(), CallState::Idle);
    assert_eq!(b.call_state(), CallState::Idle);
}

#[tokio::test]
async fn declined_call_ends_on_both_sides() {
    let ((a, mut ra), (b, mut rb)) = linked_pair().await;
    let call_id = a.start_call(&uid("bob"), false).await.unwrap();
    expect_incoming(&mut rb, &uid("amy"), call_id).await;
    b.reject_call().await;
    expect_ended(&mut rb, &uid("amy"), EndReason::Declined).await;
    expect_ended(&mut ra, &uid("bob"), EndReason::Rejected).await;
    assert_eq!((a.call_state(), b.call_state()), (CallState::Idle, CallState::Idle));
}

#[tokio::test]
async fn cancelling_while_it_rings_is_a_missed_call() {
    let ((a, mut ra), (b, mut rb)) = linked_pair().await;
    let call_id = a.start_call(&uid("bob"), false).await.unwrap();
    expect_incoming(&mut rb, &uid("amy"), call_id).await;
    a.hangup().await;
    expect_ended(&mut ra, &uid("bob"), EndReason::LocalHangup).await;
    expect_ended(&mut rb, &uid("amy"), EndReason::RemoteHangup).await;
    assert_eq!((a.call_state(), b.call_state()), (CallState::Idle, CallState::Idle));
}

#[tokio::test]
async fn cannot_call_twice_or_call_someone_offline() {
    let ((a, _ra), (_b, _rb)) = linked_pair().await;
    assert!(a.start_call(&uid("zed"), false).await.is_err(), "not connected");
    a.start_call(&uid("bob"), false).await.unwrap();
    assert!(a.start_call(&uid("bob"), false).await.is_err(), "already in a call");
    assert!(matches!(a.call_state(), CallState::RingingOut { .. }));
}

#[tokio::test]
async fn a_third_caller_is_told_busy_and_the_call_goes_on() {
    let [(a, mut ra), (b, mut rb), (c, mut rc)] = trio().await;
    let call_id = a.start_call(&uid("bob"), false).await.unwrap();
    expect_incoming(&mut rb, &uid("amy"), call_id).await;
    b.accept_call().await;
    expect_started(&mut rb, &uid("amy")).await;
    expect_started(&mut ra, &uid("bob")).await;

    c.start_call(&uid("bob"), false).await.unwrap();
    expect_ended(&mut rc, &uid("bob"), EndReason::Rejected).await;
    assert_eq!(c.call_state(), CallState::Idle);
    assert!(matches!(b.call_state(), CallState::Active { call_id: id, .. } if id == call_id));
    assert!(matches!(a.call_state(), CallState::Active { .. }));
}
