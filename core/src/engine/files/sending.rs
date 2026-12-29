//! Sending: the queue of accepted transfers waiting for a send slot, and streaming a file out.

use super::*;

/// Outgoing transfers streaming at the same time; accepted ones beyond that wait for a free slot.
pub(super) const MAX_RUNNING_SENDS: usize = 8;

/// Which waiting send starts next: nothing if `limit` are running, else the one accepted first.
/// Items are `(key, running, queued position)`; a position means "accepted, waiting". Pure.
pub(super) fn next_queued<K: Clone>(items: &[(K, bool, Option<u64>)], limit: usize) -> Option<K> {
    if items.iter().filter(|i| i.1).count() >= limit {
        return None;
    }
    items.iter().filter_map(|(k, _, q)| q.map(|q| (q, k))).min_by_key(|(q, _)| *q).map(|(_, k)| k.clone())
}

/// How many waiting sends were accepted before the one at position `mine`. Pure.
pub(super) fn queue_ahead(queued: impl Iterator<Item = Option<u64>>, mine: u64) -> u32 {
    queued.flatten().filter(|q| *q < mine).count() as u32
}

/// Start waiting sends while slots are free. Call after anything that may have freed one.
pub(super) fn pump(inner: &Arc<Inner>, files: &mut Files) {
    loop {
        let items: Vec<(Key, bool, Option<u64>)> = files.out.iter().map(|(k, o)| (k.clone(), o.task.is_some(), o.queued)).collect();
        let Some(key) = next_queued(&items, MAX_RUNNING_SENDS) else { return };
        let Some(o) = files.out.get_mut(&key) else { return };
        o.queued = None;
        let path = o.path.clone();
        o.task = Some(tokio::spawn(send_loop(inner.clone(), key, path)).abort_handle());
    }
}

/// Stream the file to the peer, then report the outcome.
async fn send_loop(inner: Arc<Inner>, key: Key, path: PathBuf) {
    let result = send_data(&inner, &key, &path).await;
    let (peer, id) = key.clone();
    let event = match result {
        Ok(()) => {
            let grouped = {
                let mut files = inner.files.lock().unwrap();
                files.out.remove(&key);
                let grouped = files.grouped.remove(&key);
                pump(&inner, &mut files);
                grouped
            };
            notify(&inner, NotifyEvent::FileComplete { peer: peer.clone() });
            if grouped.is_none() {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                save_file_line(&inner, peer.clone(), id, path.clone(), size, false, None);
            }
            Event::FileCompleted { peer, id, incoming: false, path }
        }
        Err(e) => {
            // Already removed means it was cancelled; the canceller reports it.
            let removed = {
                let mut files = inner.files.lock().unwrap();
                files.out.remove(&key).map(|o| (o.ended(), files.grouped.remove(&key)))
            };
            let Some((ended, grouped)) = removed else { return };
            save_ended(&inner, &key, grouped, ended, format!("Failed: {e:#}"));
            pump(&inner, &mut inner.files.lock().unwrap());
            let _ = inner.net.send(&peer, Packet::FileCancel { id }).await;
            crate::debuglog::warn(format!("file send failed ({peer}): {e:#}"));
            notify(&inner, NotifyEvent::FileFailed { peer: peer.clone() });
            Event::FileFailed { peer, id, incoming: false, reason: format!("{e:#}") }
        }
    };
    let _ = inner.events.send(event).await;
}

async fn send_data(inner: &Arc<Inner>, key: &Key, path: &Path) -> Result<()> {
    let mut file = tokio::fs::File::open(path).await.with_context(|| format!("cannot open {}", path.display()))?;
    let (peer, id) = key.clone();
    loop {
        let mut buf = vec![0u8; FILE_CHUNK_SIZE];
        let mut n = 0;
        while n < buf.len() {
            let read = file.read(&mut buf[n..]).await?;
            if read == 0 {
                break;
            }
            n += read;
        }
        if n == 0 {
            break;
        }
        buf.truncate(n);
        let (packet, progress) = {
            let mut files = inner.files.lock().unwrap();
            let o = files.out.get_mut(key).context("cancelled")?;
            let packet = o.xfer.chunk(buf)?;
            let (done, total) = o.xfer.progress();
            (packet, pct_changed(&mut o.last_pct, done, total).then_some((done, total)))
        };
        inner.net.send(&peer, packet).await?;
        if let Some((done, total)) = progress {
            let _ = inner.events.send(Event::FileProgress { peer: peer.clone(), id, done, total, incoming: false }).await;
        }
    }
    let packet = {
        let mut files = inner.files.lock().unwrap();
        files.out.get_mut(key).context("cancelled")?.xfer.finish()?
    };
    inner.net.send(&peer, packet).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(key, running, queue position)`
    type Item = (u32, bool, Option<u64>);

    #[test]
    fn nothing_waiting_means_nothing_to_start() {
        assert_eq!(next_queued::<u32>(&[], 8), None);
        let items: Vec<Item> = vec![(1, true, None), (2, true, None)];
        assert_eq!(next_queued(&items, 8), None);
    }

    #[test]
    fn free_slots_go_to_the_longest_waiting_send() {
        let items: Vec<Item> = vec![(1, true, None), (2, false, Some(7)), (3, false, Some(4)), (4, false, Some(9))];
        assert_eq!(next_queued(&items, 8), Some(3));
    }

    #[test]
    fn a_waiting_receiver_is_told_how_many_are_ahead() {
        let queued = [Some(1), None, Some(5), Some(3)];
        assert_eq!(queue_ahead(queued.into_iter(), 1), 0, "next in line");
        assert_eq!(queue_ahead(queued.into_iter(), 4), 2);
        assert_eq!(queue_ahead(queued.into_iter(), 6), 3, "running sends (None) do not count");
    }

    #[test]
    fn a_full_house_waits_and_a_finished_send_frees_a_slot() {
        let mut items: Vec<Item> = (0..8).map(|k| (k, true, None)).collect();
        items.push((100, false, Some(1)));
        items.push((101, false, Some(2)));
        assert_eq!(next_queued(&items, MAX_RUNNING_SENDS), None, "8 are running");
        items.remove(3); // one failed or finished: its entry is gone
        assert_eq!(next_queued(&items, MAX_RUNNING_SENDS), Some(100), "first accepted, first served");
        items.iter_mut().find(|i| i.0 == 100).unwrap().1 = true; // it started
        items.iter_mut().find(|i| i.0 == 100).unwrap().2 = None;
        assert_eq!(next_queued(&items, MAX_RUNNING_SENDS), None, "full again");
    }
}
