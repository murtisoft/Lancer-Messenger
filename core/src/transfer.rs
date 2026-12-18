//! File-transfer protocol logic (no I/O): two small state machines that turn the wire packets
//! `FileOffer / FileResponse / FileChunk / FileDone` into rules.
//!
//! ```text
//! sender                                receiver
//!   offer()      --FileOffer-------->   IncomingTransfer::new  (size limit, safe name)
//!                <--FileResponse----    accept() / reject()
//!   on_response()
//!   chunk()*     --FileChunk(seq)--->   on_chunk()  (in order, never more than `size`)
//!   finish()     --FileDone--------->   on_done()   (all bytes there, sha256 matches)
//! ```
//!
//! The caller (engine, step 6.2) moves packets, reads/writes the disk and reports progress. A
//! machine that hits an error becomes `Failed` for good: the caller should discard the partial file.

use std::{fmt, fs::File, io::Read, path::Path};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::{Packet, FILE_CHUNK_SIZE};

/// Largest file we will accept by default (4 GiB).
pub const DEFAULT_MAX_FILE_SIZE: u64 = 4 * 1024 * 1024 * 1024;
/// Longest received file name in bytes (file systems allow 255; `.part` and ` (n)` get added).
const MAX_NAME_BYTES: usize = 200;
/// An extension longer than this (with its dot, in bytes) is not kept apart when cutting a long name.
const MAX_EXT_BYTES: usize = 20;

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Size and sha256 of a file, read in pieces (works for files larger than memory).
/// Fails for directories and unreadable files.
pub fn hash_file(path: &Path) -> std::io::Result<(u64, [u8; 32])> {
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, hasher.finalize().into()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferError {
    /// Offered file is bigger than we allow.
    TooLarge { size: u64, max: u64 },
    /// Call made in a state where it makes no sense (e.g. chunk before accept).
    WrongState(&'static str),
    /// Chunk number was not the expected next one.
    OutOfOrder { expected: u32, got: u32 },
    /// More data than the offer announced.
    TooMuch,
    /// Chunk is empty or larger than `FILE_CHUNK_SIZE`.
    BadChunkSize(usize),
    /// `FileDone` arrived (or `finish` was called) before all bytes were transferred.
    Incomplete { have: u64, want: u64 },
    /// All bytes arrived but the sha256 differs from the offer.
    HashMismatch,
}

impl fmt::Display for TransferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransferError::TooLarge { size, max } => write!(f, "file too large: {size} bytes (limit {max})"),
            TransferError::WrongState(what) => write!(f, "not allowed now: {what}"),
            TransferError::OutOfOrder { expected, got } => write!(f, "chunk {got} arrived, expected {expected}"),
            TransferError::TooMuch => write!(f, "more data than announced"),
            TransferError::BadChunkSize(n) => write!(f, "bad chunk size: {n} bytes"),
            TransferError::Incomplete { have, want } => write!(f, "incomplete: {have} of {want} bytes"),
            TransferError::HashMismatch => write!(f, "checksum mismatch"),
        }
    }
}

impl std::error::Error for TransferError {}

/// Turn a name received from a peer into a safe single file name: no directories, no characters
/// Windows or Unix reject, no device names, never empty, bounded length.
pub fn sanitize_file_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    // also drops invisible format characters: bidi overrides and zero-width ones fake extensions (`fdp.exe`)
    let hidden = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
    let cleaned: String = base.chars().filter(|c| !c.is_control() && !hidden(*c) && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')).collect();
    let cleaned = cleaned.trim_matches(|c: char| c == ' ' || c == '.');
    let cleaned = if cleaned.len() > MAX_NAME_BYTES {
        // cut the stem (at a character boundary), keep a normal extension
        let (stem, ext) = match cleaned.rfind('.') {
            Some(i) if i > 0 && cleaned.len() - i <= MAX_EXT_BYTES => cleaned.split_at(i),
            _ => (cleaned, ""),
        };
        let mut end = MAX_NAME_BYTES - ext.len();
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}{ext}", stem[..end].trim_end_matches(|c: char| c == ' ' || c == '.'))
    } else {
        cleaned.to_string()
    };
    if cleaned.is_empty() {
        return "file".to_string();
    }
    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------- sender

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutState {
    Offered,
    Sending,
    Finished,
    Rejected,
    Failed,
}

/// Sending side of one transfer.
#[derive(Debug)]
pub struct OutgoingTransfer {
    id: Uuid,
    name: String,
    size: u64,
    sha256: [u8; 32],
    state: OutState,
    next_seq: u32,
    sent: u64,
}

impl OutgoingTransfer {
    /// `size` and `sha256` describe the whole file (the caller hashes it before offering).
    pub fn new(id: Uuid, name: String, size: u64, sha256: [u8; 32]) -> Self {
        OutgoingTransfer { id, name, size, sha256, state: OutState::Offered, next_seq: 0, sent: 0 }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn offer(&self) -> Packet {
        Packet::FileOffer { id: self.id, name: self.name.clone(), size: self.size, sha256: self.sha256 }
    }

    /// The peer answered the offer. Accepted: chunks may flow. Rejected: the transfer is over.
    pub fn on_response(&mut self, accept: bool) -> Result<(), TransferError> {
        if self.state != OutState::Offered {
            return self.fail(TransferError::WrongState("unexpected FileResponse"));
        }
        self.state = if accept { OutState::Sending } else { OutState::Rejected };
        Ok(())
    }

    /// Wrap the next piece of the file (1..=FILE_CHUNK_SIZE bytes) in a numbered packet.
    pub fn chunk(&mut self, data: Vec<u8>) -> Result<Packet, TransferError> {
        if self.state != OutState::Sending {
            return Err(TransferError::WrongState("chunk outside of sending"));
        }
        if data.is_empty() || data.len() > FILE_CHUNK_SIZE {
            return self.fail(TransferError::BadChunkSize(data.len()));
        }
        if self.sent + data.len() as u64 > self.size {
            return self.fail(TransferError::TooMuch);
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.sent += data.len() as u64;
        Ok(Packet::FileChunk { id: self.id, seq, data })
    }

    /// All bytes handed to `chunk`: produce `FileDone`.
    pub fn finish(&mut self) -> Result<Packet, TransferError> {
        if self.state != OutState::Sending {
            return Err(TransferError::WrongState("finish outside of sending"));
        }
        if self.sent != self.size {
            return self.fail(TransferError::Incomplete { have: self.sent, want: self.size });
        }
        self.state = OutState::Finished;
        Ok(Packet::FileDone { id: self.id })
    }

    /// Give up (user cancelled, disk error, peer vanished).
    pub fn cancel(&mut self) {
        if !matches!(self.state, OutState::Finished | OutState::Rejected) {
            self.state = OutState::Failed;
        }
    }

    pub fn is_rejected(&self) -> bool {
        self.state == OutState::Rejected
    }
    pub fn is_finished(&self) -> bool {
        self.state == OutState::Finished
    }
    pub fn is_failed(&self) -> bool {
        self.state == OutState::Failed
    }
    /// (bytes handed out so far, total)
    pub fn progress(&self) -> (u64, u64) {
        (self.sent, self.size)
    }

    fn fail<T>(&mut self, e: TransferError) -> Result<T, TransferError> {
        self.state = OutState::Failed;
        Err(e)
    }
}

// -------------------------------------------------------------- receiver

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InState {
    Offered,
    Receiving,
    Complete,
    Rejected,
    Failed,
}

/// Receiving side of one transfer.
pub struct IncomingTransfer {
    id: Uuid,
    name: String,
    size: u64,
    expected: [u8; 32],
    state: InState,
    next_seq: u32,
    received: u64,
    hasher: Sha256,
}

impl IncomingTransfer {
    /// Handle a `FileOffer`. Fails at once if the file exceeds `max_size`; the name is sanitized.
    pub fn new(id: Uuid, name: &str, size: u64, sha256: [u8; 32], max_size: u64) -> Result<Self, TransferError> {
        if size > max_size {
            return Err(TransferError::TooLarge { size, max: max_size });
        }
        Ok(IncomingTransfer {
            id,
            name: sanitize_file_name(name),
            size,
            expected: sha256,
            state: InState::Offered,
            next_seq: 0,
            received: 0,
            hasher: Sha256::new(),
        })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }
    /// Safe file name to save under.
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn size(&self) -> u64 {
        self.size
    }

    /// User said yes: the packet to send back. Chunks are accepted from now on.
    pub fn accept(&mut self) -> Result<Packet, TransferError> {
        if self.state != InState::Offered {
            return Err(TransferError::WrongState("accept"));
        }
        self.state = InState::Receiving;
        Ok(Packet::FileResponse { id: self.id, accept: true })
    }

    /// User said no.
    pub fn reject(&mut self) -> Result<Packet, TransferError> {
        if self.state != InState::Offered {
            return Err(TransferError::WrongState("reject"));
        }
        self.state = InState::Rejected;
        Ok(Packet::FileResponse { id: self.id, accept: false })
    }

    /// Validate one chunk. `Ok` means: write `data` to the file now. Any error ends the transfer.
    pub fn on_chunk(&mut self, seq: u32, data: &[u8]) -> Result<(), TransferError> {
        if self.state != InState::Receiving {
            return Err(TransferError::WrongState("chunk before accept or after the end"));
        }
        if seq != self.next_seq {
            return self.fail(TransferError::OutOfOrder { expected: self.next_seq, got: seq });
        }
        if data.is_empty() || data.len() > FILE_CHUNK_SIZE {
            return self.fail(TransferError::BadChunkSize(data.len()));
        }
        if self.received + data.len() as u64 > self.size {
            return self.fail(TransferError::TooMuch);
        }
        self.hasher.update(data);
        self.received += data.len() as u64;
        self.next_seq += 1;
        Ok(())
    }

    /// `FileDone` arrived: everything must be here and match the offered checksum.
    pub fn on_done(&mut self) -> Result<(), TransferError> {
        if self.state != InState::Receiving {
            return Err(TransferError::WrongState("done before accept or after the end"));
        }
        if self.received != self.size {
            return self.fail(TransferError::Incomplete { have: self.received, want: self.size });
        }
        let got: [u8; 32] = self.hasher.clone().finalize().into();
        if got != self.expected {
            return self.fail(TransferError::HashMismatch);
        }
        self.state = InState::Complete;
        Ok(())
    }

    /// Give up (user cancelled, disk full, peer vanished).
    pub fn cancel(&mut self) {
        if self.state != InState::Complete {
            self.state = InState::Failed;
        }
    }

    pub fn is_complete(&self) -> bool {
        self.state == InState::Complete
    }
    pub fn is_failed(&self) -> bool {
        self.state == InState::Failed
    }
    /// (bytes received so far, total)
    pub fn progress(&self) -> (u64, u64) {
        (self.received, self.size)
    }

    fn fail<T>(&mut self, e: TransferError) -> Result<T, TransferError> {
        self.state = InState::Failed;
        Err(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{decode_frame, encode_frame};

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    /// Send a packet through the real wire encoding.
    fn wire(p: Packet) -> Packet {
        let frame = encode_frame(&p).unwrap();
        decode_frame(&frame).unwrap().unwrap().0
    }

    fn pair(bytes: &[u8]) -> (OutgoingTransfer, IncomingTransfer) {
        let id = Uuid::new_v4();
        let out = OutgoingTransfer::new(id, "photo.jpg".into(), bytes.len() as u64, sha256(bytes));
        let Packet::FileOffer { id, name, size, sha256 } = wire(out.offer()) else { panic!("not an offer") };
        let inc = IncomingTransfer::new(id, &name, size, sha256, DEFAULT_MAX_FILE_SIZE).unwrap();
        (out, inc)
    }

    fn accepted(bytes: &[u8]) -> (OutgoingTransfer, IncomingTransfer) {
        let (mut out, mut inc) = pair(bytes);
        let Packet::FileResponse { accept, .. } = wire(inc.accept().unwrap()) else { panic!() };
        out.on_response(accept).unwrap();
        (out, inc)
    }

    #[test]
    fn full_transfer_over_the_wire() {
        let bytes = data(3 * FILE_CHUNK_SIZE + 123); // not a multiple of the chunk size
        let (mut out, mut inc) = accepted(&bytes);
        let mut stored = Vec::new();
        for piece in bytes.chunks(FILE_CHUNK_SIZE) {
            let Packet::FileChunk { seq, data, .. } = wire(out.chunk(piece.to_vec()).unwrap()) else { panic!() };
            inc.on_chunk(seq, &data).unwrap();
            stored.extend_from_slice(&data);
        }
        assert!(matches!(wire(out.finish().unwrap()), Packet::FileDone { .. }));
        inc.on_done().unwrap();
        assert!(out.is_finished() && inc.is_complete());
        assert_eq!(stored, bytes);
        assert_eq!(inc.progress(), (bytes.len() as u64, bytes.len() as u64));
        assert_eq!(out.progress(), inc.progress());
    }

    #[test]
    fn empty_file_needs_no_chunks() {
        let (mut out, mut inc) = accepted(&[]);
        out.finish().unwrap();
        inc.on_done().unwrap();
        assert!(inc.is_complete());
    }

    #[test]
    fn rejection_ends_the_transfer() {
        let (mut out, mut inc) = pair(b"secret");
        let Packet::FileResponse { accept, .. } = wire(inc.reject().unwrap()) else { panic!() };
        out.on_response(accept).unwrap();
        assert!(out.is_rejected());
        assert!(out.chunk(vec![1]).is_err());
        assert!(inc.on_chunk(0, b"x").is_err()); // receiver never accepts data after rejecting
        assert!(inc.accept().is_err());
    }

    #[test]
    fn corrupted_data_is_caught_by_the_checksum() {
        let bytes = data(1000);
        let (mut out, mut inc) = accepted(&bytes);
        let mut tampered = bytes.clone();
        tampered[500] ^= 0xff;
        let Packet::FileChunk { seq, data, .. } = out.chunk(tampered).unwrap() else { panic!() };
        inc.on_chunk(seq, &data).unwrap(); // length is right, so the chunk itself is fine
        out.finish().unwrap();
        assert_eq!(inc.on_done(), Err(TransferError::HashMismatch));
        assert!(inc.is_failed() && !inc.is_complete());
    }

    #[test]
    fn chunks_must_arrive_in_order_without_gaps_or_repeats() {
        let bytes = data(3 * 100);
        let (mut out, mut inc) = accepted(&bytes);
        let c0 = out.chunk(bytes[..100].to_vec()).unwrap();
        let c1 = out.chunk(bytes[100..200].to_vec()).unwrap();
        let Packet::FileChunk { seq: s0, data: d0, .. } = c0 else { panic!() };
        let Packet::FileChunk { seq: s1, data: d1, .. } = c1 else { panic!() };
        assert_eq!((s0, s1), (0, 1));
        inc.on_chunk(s0, &d0).unwrap();
        assert_eq!(inc.on_chunk(s0, &d0), Err(TransferError::OutOfOrder { expected: 1, got: 0 })); // repeat
        assert!(inc.is_failed());

        let (mut out, mut inc) = accepted(&bytes);
        let _skipped = out.chunk(bytes[..100].to_vec()).unwrap();
        let Packet::FileChunk { seq, data, .. } = out.chunk(bytes[100..200].to_vec()).unwrap() else { panic!() };
        assert_eq!(inc.on_chunk(seq, &data), Err(TransferError::OutOfOrder { expected: 0, got: 1 })); // gap
        let _ = d1;
    }

    #[test]
    fn more_data_than_announced_is_refused_on_both_sides() {
        let (mut out, _) = accepted(&data(10));
        assert_eq!(out.chunk(data(11)).unwrap_err(), TransferError::TooMuch);
        assert!(out.is_failed());

        let (_, mut inc) = accepted(&data(10));
        assert_eq!(inc.on_chunk(0, &data(11)), Err(TransferError::TooMuch));
    }

    #[test]
    fn incomplete_transfers_do_not_complete() {
        let bytes = data(200);
        let (mut out, mut inc) = accepted(&bytes);
        let Packet::FileChunk { seq, data, .. } = out.chunk(bytes[..100].to_vec()).unwrap() else { panic!() };
        inc.on_chunk(seq, &data).unwrap();
        assert_eq!(out.finish().unwrap_err(), TransferError::Incomplete { have: 100, want: 200 });
        assert_eq!(inc.on_done(), Err(TransferError::Incomplete { have: 100, want: 200 }));
    }

    #[test]
    fn bad_chunk_sizes() {
        let (mut out, mut inc) = accepted(&data(10 * FILE_CHUNK_SIZE));
        assert_eq!(out.chunk(Vec::new()).unwrap_err(), TransferError::BadChunkSize(0));
        let (mut out2, _) = accepted(&data(10 * FILE_CHUNK_SIZE));
        assert_eq!(out2.chunk(data(FILE_CHUNK_SIZE + 1)).unwrap_err(), TransferError::BadChunkSize(FILE_CHUNK_SIZE + 1));
        assert_eq!(inc.on_chunk(0, &data(FILE_CHUNK_SIZE + 1)), Err(TransferError::BadChunkSize(FILE_CHUNK_SIZE + 1)));
        let _ = &mut out;
    }

    #[test]
    fn nothing_flows_before_accept_and_steps_cannot_repeat() {
        let (mut out, mut inc) = pair(b"abc");
        assert!(out.chunk(b"abc".to_vec()).is_err());
        assert!(out.finish().is_err());
        assert!(inc.on_chunk(0, b"abc").is_err());
        assert!(inc.on_done().is_err());
        inc.accept().unwrap();
        assert!(inc.accept().is_err());
        assert!(inc.reject().is_err());
        out.on_response(true).unwrap();
        assert!(out.on_response(true).is_err()); // a second response is a protocol error
        assert!(out.is_failed());
    }

    #[test]
    fn a_failed_transfer_stays_failed() {
        let (mut out, mut inc) = accepted(&data(10));
        let _ = inc.on_chunk(5, b"x"); // out of order -> failed
        assert!(inc.on_chunk(0, b"x").is_err());
        assert!(inc.on_done().is_err());
        out.cancel();
        assert!(out.chunk(vec![1]).is_err());
        assert!(out.is_failed());
    }

    #[test]
    fn oversize_offer_is_refused_up_front() {
        let r = IncomingTransfer::new(Uuid::new_v4(), "big.iso", 11, [0; 32], 10);
        assert!(matches!(r, Err(TransferError::TooLarge { size: 11, max: 10 })));
        assert!(IncomingTransfer::new(Uuid::new_v4(), "ok.iso", 10, [0; 32], 10).is_ok());
    }

    #[test]
    fn hostile_names_become_plain_file_names() {
        assert_eq!(sanitize_file_name("photo.jpg"), "photo.jpg");
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("C:\\Users\\x\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_file_name("/abs/path/a b.txt"), "a b.txt");
        assert_eq!(sanitize_file_name("we<ir>d:na?me*.txt"), "weirdname.txt");
        assert_eq!(sanitize_file_name("tab\tand\nnewline.txt"), "tabandnewline.txt");
        assert_eq!(sanitize_file_name(".."), "file");
        assert_eq!(sanitize_file_name("dir/"), "file");
        assert_eq!(sanitize_file_name(""), "file");
        assert_eq!(sanitize_file_name("  .hidden. "), "hidden");
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_file_name("com1.log"), "_com1.log");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
        assert_eq!(sanitize_file_name("résumé 📄.pdf"), "résumé 📄.pdf");
        assert_eq!(sanitize_file_name(&"a".repeat(500)).len(), MAX_NAME_BYTES);
    }

    #[test]
    fn hash_file_matches_in_memory_hash_and_rejects_directories() {
        let dir = std::env::temp_dir().join(format!("lancer-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = data(200_000);
        std::fs::write(dir.join("f.bin"), &bytes).unwrap();
        assert_eq!(hash_file(&dir.join("f.bin")).unwrap(), (200_000, sha256(&bytes)));
        std::fs::write(dir.join("empty"), b"").unwrap();
        assert_eq!(hash_file(&dir.join("empty")).unwrap(), (0, sha256(b"")));
        assert!(hash_file(&dir).is_err());
        assert!(hash_file(&dir.join("missing")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn receiver_uses_the_sanitized_name() {
        let inc = IncomingTransfer::new(Uuid::new_v4(), "../../x/evil.sh", 1, [0; 32], 10).unwrap();
        assert_eq!(inc.name(), "evil.sh");
    }

    #[test]
    fn long_names_are_cut_by_bytes_keep_their_extension_and_lose_invisible_characters() {
        let long = format!("{}.pdf", "文".repeat(300));
        let n = sanitize_file_name(&long);
        assert!(n.len() <= MAX_NAME_BYTES, "{}", n.len());
        assert!(n.ends_with(".pdf") && n.starts_with('文'));
        assert!(std::str::from_utf8(n.as_bytes()).is_ok());
        let no_ext = sanitize_file_name(&"é".repeat(300));
        assert!(no_ext.len() <= MAX_NAME_BYTES && no_ext.chars().all(|c| c == 'é'));
        let long_ext = sanitize_file_name(&format!("a.{}", "x".repeat(300)));
        assert_eq!(long_ext.len(), MAX_NAME_BYTES, "a long 'extension' is cut like the rest");
        assert_eq!(sanitize_file_name("invoice\u{202E}fdp.exe"), "invoicefdp.exe");
        assert_eq!(sanitize_file_name("a\u{200B}b\u{FEFF}.txt"), "ab.txt");
        assert_eq!(sanitize_file_name("\u{202E}\u{200B}"), "file");
    }
}
