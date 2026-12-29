//! Group mesh check, pure logic. Groups and group calls are a full mesh: every member must reach
//! every other member. Given which ordered pairs connected in a probe, `decide` picks the largest
//! set of members that can all talk to each other. Nothing here touches the network.

use std::collections::HashSet;

use crate::identity::UserId;

/// A member that was left out, and the kept members it cannot reach (empty: it did not answer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    pub who: UserId,
    pub cannot_reach: Vec<UserId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    /// Creator first, then the kept members in pick order.
    pub keep: Vec<UserId>,
    /// Left-out members in pick order.
    pub dropped: Vec<Dropped>,
}

/// Grow `chosen` with `cands` (in pick order, each fine with all of `chosen`) and leave the largest set in
/// `best`. Earlier picks are tried first and only a larger set replaces `best`, so they win ties. Branches
/// that cannot beat `best` are cut: fast when almost everyone reaches everyone, whatever the group size.
fn largest(fine: &impl Fn(usize, usize) -> bool, chosen: &mut Vec<usize>, cands: &[usize], best: &mut Vec<usize>) {
    if cands.is_empty() && chosen.len() > best.len() {
        best.clone_from(chosen);
    }
    for (k, &c) in cands.iter().enumerate() {
        if chosen.len() + cands.len() - k <= best.len() {
            return;
        }
        let next: Vec<usize> = cands[k + 1..].iter().copied().filter(|&x| fine(c, x)).collect();
        chosen.push(c);
        largest(fine, chosen, &next, best);
        chosen.pop();
    }
}

/// `ok` holds ordered pairs `(from, to)` that connected. A pair is fine if it connected in either
/// direction. `keep` is the largest set in which every pair is fine; the creator is always in it;
/// ties go to the members picked earlier.
pub fn decide(creator: &UserId, picked: &[UserId], ok: &HashSet<(UserId, UserId)>) -> Decision {
    let mut all: Vec<UserId> = vec![creator.clone()];
    for p in picked {
        if !all.contains(p) {
            all.push(p.clone());
        }
    }
    let n = all.len();
    let fine = |a: usize, b: usize| {
        ok.contains(&(all[a].clone(), all[b].clone())) || ok.contains(&(all[b].clone(), all[a].clone()))
    };
    let mut kept_idx: Vec<usize> = Vec::new();
    let others: Vec<usize> = (1..n).filter(|&i| fine(0, i)).collect();
    largest(&fine, &mut vec![0], &others, &mut kept_idx);
    let keep = kept_idx.iter().map(|&i| all[i].clone()).collect();
    let dropped = (0..n)
        .filter(|i| !kept_idx.contains(i))
        .map(|i| Dropped {
            who: all[i].clone(),
            cannot_reach: kept_idx
                .iter()
                .filter(|&&k| !fine(i, k))
                .map(|&k| all[k].clone())
                .collect(),
        })
        .collect();
    Decision { keep, dropped }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: &str) -> UserId {
        UserId(format!("{n}@t"))
    }

    fn pairs(list: &[(&str, &str)]) -> HashSet<(UserId, UserId)> {
        list.iter().map(|(a, b)| (u(a), u(b))).collect()
    }

    fn drop_of(who: &str, cannot: &[&str]) -> Dropped {
        Dropped { who: u(who), cannot_reach: cannot.iter().map(|c| u(c)).collect() }
    }

    #[test]
    fn full_mesh_keeps_everyone() {
        let ok = pairs(&[("c", "a"), ("c", "b"), ("a", "b")]);
        let d = decide(&u("c"), &[u("a"), u("b")], &ok);
        assert_eq!(d.keep, vec![u("c"), u("a"), u("b")]);
        assert!(d.dropped.is_empty());
    }

    #[test]
    fn one_broken_pair_drops_the_later_pick() {
        let ok = pairs(&[("c", "a"), ("c", "b")]);
        let d = decide(&u("c"), &[u("a"), u("b")], &ok);
        assert_eq!(d.keep, vec![u("c"), u("a")]);
        assert_eq!(d.dropped, vec![drop_of("b", &["a"])]);
    }

    #[test]
    fn two_broken_pairs_keep_the_largest_set() {
        // a-b and b-d are broken: {c, a, d} beats {c, b}.
        let ok = pairs(&[("c", "a"), ("c", "b"), ("c", "d"), ("a", "d")]);
        let d = decide(&u("c"), &[u("a"), u("b"), u("d")], &ok);
        assert_eq!(d.keep, vec![u("c"), u("a"), u("d")]);
        assert_eq!(d.dropped, vec![drop_of("b", &["a", "d"])]);
    }

    #[test]
    fn creator_is_always_kept() {
        let ok = pairs(&[("a", "b")]);
        let d = decide(&u("c"), &[u("a"), u("b")], &ok);
        assert_eq!(d.keep, vec![u("c")]);
        assert_eq!(d.dropped, vec![drop_of("a", &["c"]), drop_of("b", &["c"])]);
    }

    #[test]
    fn ties_go_to_the_earlier_pick() {
        let ok = pairs(&[("c", "a"), ("c", "b"), ("c", "d")]);
        let d = decide(&u("c"), &[u("a"), u("b"), u("d")], &ok);
        assert_eq!(d.keep, vec![u("c"), u("a")]);
        assert_eq!(d.dropped, vec![drop_of("b", &["a"]), drop_of("d", &["a"])]);
    }

    #[test]
    fn one_direction_is_enough() {
        let ok = pairs(&[("a", "c")]);
        let d = decide(&u("c"), &[u("a")], &ok);
        assert_eq!(d.keep, vec![u("c"), u("a")]);
        assert!(d.dropped.is_empty());
    }

    #[test]
    fn nobody_picked_leaves_only_the_creator() {
        let d = decide(&u("c"), &[], &HashSet::new());
        assert_eq!(d.keep, vec![u("c")]);
        assert!(d.dropped.is_empty());
    }
}
