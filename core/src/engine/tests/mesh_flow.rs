//! Group mesh check over loopback engines: a member that never reports is left out as "did not answer",
//! and a dial that reaches somebody other than the intended peer does not count.

use super::*;
use crate::mesh::Dropped;

#[tokio::test]
async fn member_that_does_not_answer_is_left_out() {
    let ((a, _ra), (_b, _rb)) = linked_pair().await;
    let c = a.create_group_chat_checked("crew".into(), vec![uid("bob"), uid("ghost")]).await.unwrap();
    let g = c.group.expect("bob stays");
    assert!(g.members.contains(&uid("bob")) && !g.members.contains(&uid("ghost")));
    assert_eq!(c.dropped, vec![Dropped { who: uid("ghost"), cannot_reach: vec![] }]);
}

#[tokio::test]
async fn connection_to_the_wrong_peer_does_not_count() {
    let (a, _ra) = engine("amy", None).await;
    let (b, _rb) = engine("bob", None).await;
    // cy's announced address is really bob's host (a reused IP): the dial answers as bob, not as cy.
    a.inner.discovered.lock().unwrap().insert(uid("cy"), vec![b.network().local_addr()]);
    let c = a.create_group_chat_checked("crew".into(), vec![uid("cy")]).await.unwrap();
    assert!(c.group.is_none());
    assert_eq!(c.dropped, vec![Dropped { who: uid("cy"), cannot_reach: vec![] }]);
}
