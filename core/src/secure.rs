//! Noise XX encrypted transport.
//!
//! Handshake messages and every encrypted record are sent as `[u16 BE length][bytes]`.
//! A protocol frame (`protocol::encode_frame`) is split into records of at most
//! `MAX_PLAIN` bytes because a Noise message is limited to 65535 bytes.

use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use snow::{Builder, StatelessTransportState};
use tokio::io::{split, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};

use crate::{
    identity::NOISE_PARAMS,
    protocol::{decode_frame, encode_frame, Packet},
};

const MAX_NOISE_MSG: usize = 65535;
const TAG_LEN: usize = 16;
const MAX_PLAIN: usize = MAX_NOISE_MSG - TAG_LEN;

/// The peer's authenticated static public key.
pub type RemoteKey = [u8; 32];

async fn send_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &[u8]) -> Result<()> {
    w.write_all(&(msg.len() as u16).to_be_bytes()).await?;
    w.write_all(msg).await?;
    w.flush().await?;
    Ok(())
}

async fn recv_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let mut len = [0u8; 2];
    r.read_exact(&mut len).await?;
    let mut msg = vec![0u8; u16::from_be_bytes(len) as usize];
    r.read_exact(&mut msg).await?;
    Ok(msg)
}

/// Run the Noise XX handshake. The dialing side must pass `initiator = true`.
pub async fn handshake<S>(
    stream: S,
    private_key: &[u8; 32],
    initiator: bool,
) -> Result<(SecureReader<ReadHalf<S>>, SecureWriter<WriteHalf<S>>, RemoteKey)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let builder = Builder::new(NOISE_PARAMS.parse()?).local_private_key(private_key);
    let mut hs = if initiator { builder.build_initiator()? } else { builder.build_responder()? };
    let (mut rd, mut wr) = split(stream);
    let mut buf = vec![0u8; MAX_NOISE_MSG];

    while !hs.is_handshake_finished() {
        if hs.is_my_turn() {
            let n = hs.write_message(&[], &mut buf)?;
            send_msg(&mut wr, &buf[..n]).await?;
        } else {
            let msg = recv_msg(&mut rd).await?;
            hs.read_message(&msg, &mut buf)?;
        }
    }

    let remote: RemoteKey = hs
        .get_remote_static()
        .context("peer sent no static key")?
        .try_into()
        .map_err(|_| anyhow!("bad key length"))?;
    let state = Arc::new(hs.into_stateless_transport_mode()?);
    Ok((
        SecureReader { r: rd, state: state.clone(), nonce: 0, buf: Vec::new() },
        SecureWriter { w: wr, state, nonce: 0 },
        remote,
    ))
}

pub struct SecureWriter<W> {
    w: W,
    state: Arc<StatelessTransportState>,
    nonce: u64,
}

impl<W: AsyncWrite + Unpin> SecureWriter<W> {
    pub async fn write_packet(&mut self, packet: &Packet) -> Result<()> {
        let frame = encode_frame(packet)?;
        let mut out = Vec::with_capacity(frame.len() + 64);
        let mut enc = vec![0u8; MAX_NOISE_MSG];
        for chunk in frame.chunks(MAX_PLAIN) {
            let n = self.state.write_message(self.nonce, chunk, &mut enc)?;
            self.nonce += 1;
            out.extend_from_slice(&(n as u16).to_be_bytes());
            out.extend_from_slice(&enc[..n]);
        }
        self.w.write_all(&out).await?;
        self.w.flush().await?;
        Ok(())
    }
}

pub struct SecureReader<R> {
    r: R,
    state: Arc<StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> SecureReader<R> {
    /// Not cancel-safe: only drop/abort the whole reader task.
    pub async fn read_packet(&mut self) -> Result<Packet> {
        loop {
            if let Some((packet, used)) = decode_frame(&self.buf)? {
                self.buf.drain(..used);
                return Ok(packet);
            }
            let ct = recv_msg(&mut self.r).await?;
            let mut pt = vec![0u8; ct.len()];
            let n = self.state.read_message(self.nonce, &ct, &mut pt)?;
            self.nonce += 1;
            self.buf.extend_from_slice(&pt[..n]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{duplex, DuplexStream};
    use uuid::Uuid;

    fn keys() -> ([u8; 32], [u8; 32]) {
        let kp = Builder::new(NOISE_PARAMS.parse().unwrap()).generate_keypair().unwrap();
        (kp.private.try_into().unwrap(), kp.public.try_into().unwrap())
    }

    fn text(s: &str) -> Packet {
        Packet::Text { id: Uuid::new_v4(), group: None, text: s.into() }
    }

    type Side = (SecureReader<ReadHalf<DuplexStream>>, SecureWriter<WriteHalf<DuplexStream>>, RemoteKey);

    async fn connect(s1: DuplexStream, s2: DuplexStream, pa: [u8; 32], pb: [u8; 32]) -> (Side, Side) {
        let (a, b) = tokio::join!(handshake(s1, &pa, true), handshake(s2, &pb, false));
        (a.unwrap(), b.unwrap())
    }

    #[tokio::test]
    async fn encrypted_echo_and_remote_keys() {
        let ((a_priv, a_pub), (b_priv, b_pub)) = (keys(), keys());
        let (s1, s2) = duplex(1 << 20);
        let ((mut ar, mut aw, a_remote), (mut br, mut bw, b_remote)) =
            connect(s1, s2, a_priv, b_priv).await;
        assert_eq!(a_remote, b_pub);
        assert_eq!(b_remote, a_pub);

        let p = text("hello 👋");
        aw.write_packet(&p).await.unwrap();
        let got = br.read_packet().await.unwrap();
        assert_eq!(got, p);
        bw.write_packet(&got).await.unwrap();
        assert_eq!(ar.read_packet().await.unwrap(), p);
    }

    #[tokio::test]
    async fn large_packet_spans_many_records() {
        let ((a_priv, _), (b_priv, _)) = (keys(), keys());
        let (s1, s2) = duplex(1 << 20);
        let ((_ar, mut aw, _), (mut br, _bw, _)) = connect(s1, s2, a_priv, b_priv).await;
        let big = Packet::FileChunk { id: Uuid::new_v4(), seq: 1, data: vec![5; 600_000] };
        let (w, r) = tokio::join!(aw.write_packet(&big), br.read_packet());
        w.unwrap();
        assert_eq!(r.unwrap(), big);
    }

    #[tokio::test]
    async fn wire_bytes_hide_plaintext() {
        let ((a_priv, _), (b_priv, _)) = (keys(), keys());
        let (a_end, a_proxy) = duplex(1 << 20);
        let (b_proxy, b_end) = duplex(1 << 20);
        let seen = Arc::new(Mutex::new(Vec::<u8>::new()));

        // Man in the middle that records everything A sends to B.
        let (mut apr, mut apw) = split(a_proxy);
        let (mut bpr, mut bpw) = split(b_proxy);
        let rec = seen.clone();
        tokio::spawn(async move {
            let mut b = [0u8; 4096];
            while let Ok(n) = apr.read(&mut b).await {
                if n == 0 {
                    break;
                }
                rec.lock().unwrap().extend_from_slice(&b[..n]);
                if bpw.write_all(&b[..n]).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut bpr, &mut apw).await;
        });

        let ((_ar, mut aw, _), (mut br, _bw, _)) = connect(a_end, b_end, a_priv, b_priv).await;
        let secret = "super-secret-plaintext-marker";
        aw.write_packet(&text(secret)).await.unwrap();
        assert!(matches!(br.read_packet().await.unwrap(), Packet::Text { .. }));

        let wire = seen.lock().unwrap().clone();
        assert!(wire.len() > secret.len());
        assert!(!wire.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
}
