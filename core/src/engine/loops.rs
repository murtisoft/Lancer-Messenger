//! Background loops of the engine: resending, call timeouts and discovery (with redialing).

use super::*;

/// Re-send messages whose ack is overdue (covers messages lost in a connection hiccup).
pub(super) async fn retry_loop(inner: Arc<Inner>, retry_after: Duration) {
    let mut tick = interval((retry_after / 2).max(Duration::from_millis(50)));
    loop {
        tick.tick().await;
        let due = inner.outbox.lock().unwrap().due(Instant::now(), retry_after);
        for p in due {
            if !inner.net.is_connected(&p.to) {
                continue;
            }
            // the first successful send must also tell the UI `Sent`
            let was_sent = inner.outbox.lock().unwrap().was_sent(&p.to, &p.id);
            if was_sent {
                deliver(&inner, &p).await;
            } else {
                deliver_reporting(&inner, &p, false).await;
            }
        }
    }
}

/// Once a second: end calls nobody answered (the ring timeout must not wait for the retry interval).
pub(super) async fn call_tick_loop(inner: Arc<Inner>) {
    let mut tick = interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        calls::tick(&inner).await;
    }
}

/// A dropped connection to a peer that is still announcing itself gets re-dialed.
pub(super) fn redial_if_announced(inner: &Arc<Inner>, id: UserId) {
    let addrs = inner.discovered.lock().unwrap().get(&id).cloned();
    if let Some(addrs) = addrs {
        let net = inner.net.clone();
        let delay = REDIAL_DELAY + dial_delay(&inner.my_id, &id);
        tokio::spawn(async move {
            sleep(delay).await;
            if !net.is_connected(&id) {
                let _ = net.connect_any(&addrs).await;
            }
        });
    }
}

pub(super) async fn discovery_loop(inner: Arc<Inner>, mut rx: mpsc::Receiver<DiscoveryEvent>) {
    while let Some(ev) = rx.recv().await {
        match ev {
            DiscoveryEvent::PeerFound(info) => {
                let addrs: Vec<SocketAddr> = info.addrs.iter().map(|ip| SocketAddr::new(*ip, info.tcp_port)).collect();
                inner.discovered.lock().unwrap().insert(info.id.clone(), addrs.clone());
                if !inner.net.is_connected(&info.id) {
                    let net = inner.net.clone();
                    let delay = dial_delay(&inner.my_id, &info.id);
                    tokio::spawn(async move {
                        sleep(delay).await;
                        if net.is_connected(&info.id) {
                            return;
                        }
                        if let Err(e) = net.connect_any(&addrs).await {
                            tracing::debug!("dial {addrs:?} failed: {e:#}");
                        }
                    });
                }
            }
            DiscoveryEvent::PeerLost(id) => {
                inner.discovered.lock().unwrap().remove(&id);
            }
        }
    }
}
