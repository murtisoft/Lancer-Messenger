//! Three-engine group call flow over loopback: join, leave, and the participant list. No audio
//! handles are set, so only the signaling runs (the mixing is covered by the audio tests).

use super::*;

/// Next group call event, skipping everything else (presence, group notes, ...).
async fn next_gc(rx: &mut mpsc::Receiver<Event>) -> Event {
    loop {
        match next(rx).await {
            e @ (Event::GroupCallStarted { .. } | Event::GroupCallPeerJoined { .. } | Event::GroupCallPeerLeft { .. } | Event::GroupCallEnded { .. }) => return e,
            _ => continue,
        }
    }
}

async fn expect_started(rx: &mut mpsc::Receiver<Event>, group: Uuid) {
    match next_gc(rx).await {
        Event::GroupCallStarted { group: g } => assert_eq!(g, group),
        e => panic!("unexpected {e:?}"),
    }
}

async fn expect_joined(rx: &mut mpsc::Receiver<Event>, group: Uuid, who: &UserId) {
    match next_gc(rx).await {
        Event::GroupCallPeerJoined { group: g, peer } => assert_eq!((g, &peer), (group, who)),
        e => panic!("unexpected {e:?}"),
    }
}

async fn expect_left(rx: &mut mpsc::Receiver<Event>, group: Uuid, who: &UserId) {
    match next_gc(rx).await {
        Event::GroupCallPeerLeft { group: g, peer } => assert_eq!((g, &peer), (group, who)),
        e => panic!("unexpected {e:?}"),
    }
}

async fn expect_ended(rx: &mut mpsc::Receiver<Event>, group: Uuid) {
    match next_gc(rx).await {
        Event::GroupCallEnded { group: g } => assert_eq!(g, group),
        e => panic!("unexpected {e:?}"),
    }
}

fn sorted(mut v: Vec<UserId>) -> Vec<UserId> {
    v.sort();
    v
}

#[tokio::test]
async fn three_members_join_and_leave_one_by_one() {
    let [(a, mut ra), (b, mut rb), (c, mut rc)] = trio().await;
    let g = a.create_group_chat("crew".into(), vec![uid("bob"), uid("cy")]).await.unwrap().id;
    for rx in [&mut rb, &mut rc] {
        loop {
            if let Event::GroupChatCreated(_) = next(rx).await {
                break;
            }
        }
    }
    assert_eq!(a.group_call_id(), None);
    assert!(a.group_call_participants().is_empty());

    // amy starts the call, alone
    a.join_group_call(g).await.unwrap();
    expect_started(&mut ra, g).await;
    assert_eq!(a.group_call_id(), Some(g));
    assert_eq!(a.group_call_participants(), vec![uid("amy")]);

    // bob joins: both see each other; cy is not in the call and sees nothing
    b.join_group_call(g).await.unwrap();
    expect_started(&mut rb, g).await;
    expect_joined(&mut ra, g, &uid("bob")).await;
    expect_joined(&mut rb, g, &uid("amy")).await;

    // cy joins: everyone sees everyone
    c.join_group_call(g).await.unwrap();
    expect_started(&mut rc, g).await;
    expect_joined(&mut ra, g, &uid("cy")).await;
    expect_joined(&mut rb, g, &uid("cy")).await;
    let _ = next_gc(&mut rc).await; // Here from amy and bob (any order)
    let _ = next_gc(&mut rc).await;
    let all = sorted(vec![uid("amy"), uid("bob"), uid("cy")]);
    for e in [&a, &b, &c] {
        assert_eq!(sorted(e.group_call_participants()), all);
    }

    // cy leaves: the others see it, cy's call ends
    c.leave_group_call().await;
    expect_ended(&mut rc, g).await;
    expect_left(&mut ra, g, &uid("cy")).await;
    expect_left(&mut rb, g, &uid("cy")).await;
    assert_eq!(c.group_call_id(), None);
    assert_eq!(sorted(a.group_call_participants()), sorted(vec![uid("amy"), uid("bob")]));

    // amy leaves, then bob: the call is over for each
    a.leave_group_call().await;
    expect_ended(&mut ra, g).await;
    expect_left(&mut rb, g, &uid("amy")).await;
    b.leave_group_call().await;
    expect_ended(&mut rb, g).await;
    assert_eq!((a.group_call_id(), b.group_call_id()), (None, None));
}

#[tokio::test]
async fn joining_twice_or_an_unknown_group_fails_and_leaving_idle_is_harmless() {
    let [(a, mut ra), (_b, mut rb), (_c, _rc)] = trio().await;
    let g = a.create_group_chat("crew".into(), vec![uid("bob"), uid("cy")]).await.unwrap().id;
    loop {
        if let Event::GroupChatCreated(_) = next(&mut rb).await {
            break;
        }
    }
    assert!(a.join_group_call(Uuid::new_v4()).await.is_err(), "unknown group");
    a.leave_group_call().await; // not in a call: nothing happens
    a.join_group_call(g).await.unwrap();
    expect_started(&mut ra, g).await;
    assert!(a.join_group_call(g).await.is_err(), "already in a group call");
    assert!(a.start_call(&uid("bob"), false).await.is_err(), "no 1:1 call during a group call");
}

#[tokio::test]
async fn a_signal_from_a_non_member_is_ignored() {
    let [(a, mut ra), (_b, mut rb), (c, _rc)] = trio().await;
    // amy and bob share a group; cy is not in it
    let g = a.create_group_chat("duo".into(), vec![uid("bob")]).await.unwrap().id;
    loop {
        if let Event::GroupChatCreated(_) = next(&mut rb).await {
            break;
        }
    }
    a.join_group_call(g).await.unwrap();
    expect_started(&mut ra, g).await;
    c.network().send(&uid("amy"), Packet::GroupCall { group: g, signal: crate::protocol::GroupCallSignal::Join }).await.unwrap();
    expect_no_event(&mut ra).await;
    assert_eq!(a.group_call_participants(), vec![uid("amy")]);
}

#[tokio::test]
async fn no_group_call_during_a_1_to_1_call() {
    let [(a, _ra), (_b, mut rb), (_c, _rc)] = trio().await;
    let g = a.create_group_chat("crew".into(), vec![uid("bob"), uid("cy")]).await.unwrap().id;
    loop {
        if let Event::GroupChatCreated(_) = next(&mut rb).await {
            break;
        }
    }
    a.start_call(&uid("cy"), false).await.unwrap();
    assert!(a.join_group_call(g).await.is_err(), "no group call while a 1:1 call rings");
    assert_eq!(a.group_call_id(), None);
    assert!(matches!(a.call_state(), crate::call::CallState::RingingOut { .. }), "the 1:1 call is untouched");
}
