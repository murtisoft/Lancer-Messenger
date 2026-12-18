//! Video during a call, two engines over loopback: the on/off toggle reaches the peer, and a picture
//! put into one engine's `video_source()` shows up in the other's `remote_video()`. No camera and no
//! audio: the pictures are made in the test.

use std::time::Duration;

use super::*;
use crate::{call::CallState, video::frame::Frame};

/// The next event matching `pred` (everything else is skipped).
async fn wait_for(rx: &mut mpsc::Receiver<Event>, pred: fn(&Event) -> bool) -> Event {
    loop {
        let e = next(rx).await;
        if pred(&e) {
            return e;
        }
    }
}

fn is_started(e: &Event) -> bool {
    matches!(e, Event::CallStarted { .. })
}
fn is_peer_video(e: &Event) -> bool {
    matches!(e, Event::CallPeerVideo { .. })
}
fn is_ended(e: &Event) -> bool {
    matches!(e, Event::CallEnded { .. })
}

/// amy rings bob with video, bob answers; both sides are in the active call.
async fn active_video_call() -> ((Engine, mpsc::Receiver<Event>), (Engine, mpsc::Receiver<Event>), Uuid) {
    let ((a, mut ra), (b, mut rb)) = linked_pair().await;
    let id = a.start_call(&uid("bob"), true).await.unwrap();
    match wait_for(&mut rb, |e| matches!(e, Event::CallIncoming { .. })).await {
        Event::CallIncoming { video, .. } => assert!(video, "the ring carries the video flag"),
        e => panic!("unexpected {e:?}"),
    }
    let _ = b.accept_call().await;
    wait_for(&mut ra, is_started).await;
    wait_for(&mut rb, is_started).await;
    assert!(matches!(a.call_state(), CallState::Active { .. }));
    ((a, ra), (b, rb), id)
}

#[tokio::test]
async fn video_toggles_reach_the_peer_and_end_with_the_call() {
    let ((a, mut ra), (b, mut rb), id) = active_video_call().await;
    assert_eq!(a.call_video(), (true, false), "the caller rang with video");
    assert_eq!(b.call_video(), (false, true));

    // bob turns his video on
    b.set_call_video(true).await;
    match wait_for(&mut ra, is_peer_video).await {
        Event::CallPeerVideo { peer, call_id, on } => assert_eq!((peer, call_id, on), (uid("bob"), id, true)),
        e => panic!("unexpected {e:?}"),
    }
    assert_eq!((a.call_video(), b.call_video()), ((true, true), (true, true)));

    // amy turns hers off
    a.set_call_video(false).await;
    match wait_for(&mut rb, is_peer_video).await {
        Event::CallPeerVideo { peer, on, .. } => assert_eq!((peer, on), (uid("amy"), false)),
        e => panic!("unexpected {e:?}"),
    }
    assert_eq!((a.call_video(), b.call_video()), ((false, true), (true, false)));

    // the same state again says nothing
    a.set_call_video(false).await;
    expect_no_event(&mut rb).await;

    a.hangup().await;
    wait_for(&mut ra, is_ended).await;
    wait_for(&mut rb, is_ended).await;
    assert_eq!((a.call_video(), b.call_video()), ((false, false), (false, false)));

    // no call: nothing happens, nobody is told
    b.set_call_video(true).await;
    assert_eq!(b.call_video(), (false, false));
    expect_no_event(&mut ra).await;
}

#[tokio::test]
async fn a_picture_travels_from_one_engine_to_the_other_and_clears_when_video_goes_off() {
    let ((a, _ra), (b, mut rb), _id) = active_video_call().await;
    // amy rang with video, so her video is already on: no toggle to wait for
    a.video_source().put(Frame::solid(160, 120, [0, 200, 0]).unwrap());
    let mut got = None;
    for _ in 0..200 {
        if let Some((_, f)) = b.remote_video().latest() {
            got = Some(f);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let f = got.expect("no picture arrived within 4 s");
    // calls are 1280x720 (16:9): the 4:3 test picture arrives letterboxed, its middle still in the middle
    assert_eq!((f.width(), f.height()), (1280, 720));
    assert!(f.pixel(640, 360).unwrap()[1] > 150, "still green after encoding");
    assert!(b.video_stats().is_some_and(|s| s.frames_received >= 1));
    assert!(a.video_stats().is_some_and(|s| s.frames_sent >= 1));

    // video off: the sender stops and the receiver's last picture goes away
    a.set_call_video(false).await;
    match wait_for(&mut rb, is_peer_video).await {
        Event::CallPeerVideo { on, .. } => assert!(!on),
        e => panic!("unexpected {e:?}"),
    }
    assert!(b.remote_video().latest().is_none(), "no frozen picture after the peer's video went off");
}
