//! Group mesh check in the engine: test whether we can reach some peers, and answer a `MeshProbe`.
//! The pure decision of who stays in a group is in `crate::mesh`.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{timeout, timeout_at, Instant},
};
use uuid::Uuid;

use super::{Engine, Inner};
use crate::{
    group_chats::GroupChat,
    identity::UserId,
    mesh::{decide, Dropped},
    protocol::Packet,
};

/// How long one peer gets to be reached.
pub(super) const REACH_TIMEOUT: Duration = Duration::from_secs(5);

/// Can we reach `member`? Connected counts. Otherwise dial its announced addresses; reached only if the
/// peer that answered really is `member` (a reused IP can hold someone else).
async fn reach(inner: &Arc<Inner>, member: UserId) -> bool {
    if inner.net.is_connected(&member) {
        return true;
    }
    let Some(addrs) = inner.discovered.lock().unwrap().get(&member).cloned() else { return false };
    matches!(timeout(REACH_TIMEOUT, inner.net.connect_any(&addrs)).await, Ok(Ok(got)) if got == member)
}

/// Test all `members` (ourselves skipped) in parallel; the answer keeps the order of `members`.
pub(super) async fn test_peers(inner: &Arc<Inner>, members: &[UserId]) -> Vec<(UserId, bool)> {
    let mut tests = JoinSet::new();
    let mut order = Vec::new();
    for m in members {
        if *m == inner.my_id || order.contains(m) {
            continue;
        }
        order.push(m.clone());
        let (inner, m) = (inner.clone(), m.clone());
        tests.spawn(async move {
            let ok = reach(&inner, m.clone()).await;
            (m, ok)
        });
    }
    let mut done = Vec::new();
    while let Some(Ok(r)) = tests.join_next().await {
        done.push(r);
    }
    order
        .into_iter()
        .map(|m| {
            let ok = done.iter().any(|(d, ok)| *d == m && *ok);
            (m, ok)
        })
        .collect()
}

/// A `MeshProbe` from `from`: test the listed peers in the background (the dispatch must not wait for
/// the dials) and send back a `MeshReport`.
pub(super) fn handle_probe(inner: &Arc<Inner>, from: UserId, id: Uuid, members: Vec<UserId>) {
    let inner = inner.clone();
    tokio::spawn(async move {
        let reached = test_peers(&inner, &members).await;
        let _ = inner.net.send(&from, Packet::MeshReport { id, reached }).await;
    });
}

/// How long the creator waits for the members' reports.
const REPORT_TIMEOUT: Duration = Duration::from_secs(6);

/// Reports arriving for one running check: (who answered, what it reached).
pub(super) type Reports = mpsc::UnboundedSender<(UserId, Vec<(UserId, bool)>)>;

/// A `MeshReport` from `from`: hand it to the check that waits for `id` (stray ones are dropped).
pub(super) fn handle_report(inner: &Arc<Inner>, from: UserId, id: Uuid, reached: Vec<(UserId, bool)>) {
    if let Some(tx) = inner.mesh_waits.lock().unwrap().get(&id) {
        let _ = tx.send((from, reached));
    }
}

/// Result of creating or extending a group chat with a connection check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    /// The group chat; `None` when nobody but us was left, so none was made.
    pub group: Option<GroupChat>,
    /// Members left out, in pick order. Empty `cannot_reach` = it did not answer.
    pub dropped: Vec<Dropped>,
}

struct Outcome {
    keep: Vec<UserId>,
    dropped: Vec<Dropped>,
}

impl Engine {
    /// Like `create_group_chat`, but first tests that the picked members can reach each other and leaves out
    /// those that cannot (see `crate::mesh`). Takes about 6 s at worst.
    pub async fn create_group_chat_checked(&self, name: String, picked: Vec<UserId>) -> Result<Checked> {
        let picked = candidates(&self.inner, picked, &[]);
        let out = check(&self.inner, &picked, &[]).await;
        if out.keep.is_empty() {
            return Ok(Checked { group: None, dropped: out.dropped });
        }
        let group = self.create_group_chat(name, out.keep).await?;
        Ok(Checked { group: Some(group), dropped: out.dropped })
    }

    /// Like `add_group_chat_members`, but the new members are tested against the connected existing members and
    /// each other. Existing members are never dropped.
    pub async fn add_group_chat_members_checked(&self, id: Uuid, new: Vec<UserId>) -> Result<Checked> {
        let g = self.inner.groups.lock().unwrap().get(&id).context("no such group chat")?;
        let existing: Vec<UserId> =
            g.members.iter().filter(|m| **m != self.inner.my_id && self.inner.net.is_connected(m)).cloned().collect();
        let new = candidates(&self.inner, new, &g.members);
        let out = check(&self.inner, &new, &existing).await;
        let group = self.add_group_chat_members(id, out.keep).await?;
        Ok(Checked { group: Some(group), dropped: out.dropped })
    }
}

/// `picked` without duplicates, ourselves and `skip`.
fn candidates(inner: &Inner, picked: Vec<UserId>, skip: &[UserId]) -> Vec<UserId> {
    let mut out: Vec<UserId> = Vec::new();
    for p in picked {
        if p != inner.my_id && !skip.contains(&p) && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Probe `cands` (connected members that support it), test them ourselves, and decide who stays.
/// `existing` = connected members already in the group: a candidate must reach them too.
async fn check(inner: &Arc<Inner>, cands: &[UserId], existing: &[UserId]) -> Outcome {
    let me = inner.my_id.clone();
    let mut tested: Vec<UserId> = cands.to_vec();
    tested.extend(existing.iter().filter(|e| !cands.contains(e)).cloned());

    let id = Uuid::new_v4();
    let (tx, mut rx) = mpsc::unbounded_channel();
    inner.mesh_waits.lock().unwrap().insert(id, tx);
    let mut expected: HashSet<UserId> = HashSet::new();
    for c in cands {
        let probe = Packet::MeshProbe { id, members: tested.clone() };
        if inner.net.send(c, probe).await.is_ok() {
            expected.insert(c.clone());
        }
    }
    let (own, reports) = tokio::join!(test_peers(inner, &tested), async {
        let mut got = Vec::new();
        let end = Instant::now() + REPORT_TIMEOUT;
        while !expected.is_empty() {
            match timeout_at(end, rx.recv()).await {
                Ok(Some((from, reached))) => {
                    if expected.remove(&from) {
                        got.push((from, reached));
                    }
                }
                _ => break,
            }
        }
        got
    });
    inner.mesh_waits.lock().unwrap().remove(&id);

    let mut ok: HashSet<(UserId, UserId)> = HashSet::new();
    for (m, reached) in own {
        if reached {
            ok.insert((me.clone(), m));
        }
    }
    for (from, reached) in &reports {
        for (m, r) in reached {
            if *r {
                ok.insert((from.clone(), m.clone()));
            }
        }
    }
    let fine = |a: &UserId, b: &UserId| ok.contains(&(a.clone(), b.clone())) || ok.contains(&(b.clone(), a.clone()));

    // answered: who sent a report. A candidate that must reach the existing members is out if it cannot.
    let answered: Vec<UserId> = cands.iter().filter(|c| reports.iter().any(|(f, _)| f == *c)).cloned().collect();
    let mut cut: HashMap<UserId, Vec<UserId>> = HashMap::new();
    let mut rest = Vec::new();
    for c in answered {
        let cannot: Vec<UserId> = existing.iter().filter(|e| !fine(&c, e)).cloned().collect();
        if cannot.is_empty() {
            rest.push(c);
        } else {
            cut.insert(c, cannot);
        }
    }
    let decision = decide(&me, &rest, &ok);
    for d in decision.dropped {
        cut.insert(d.who, d.cannot_reach);
    }
    let keep: Vec<UserId> = decision.keep.into_iter().filter(|k| *k != me).collect();
    let dropped = cands
        .iter()
        .filter(|c| !keep.contains(c))
        .map(|c| Dropped { who: c.clone(), cannot_reach: cut.remove(c).unwrap_or_default() })
        .collect();
    Outcome { keep, dropped }
}
