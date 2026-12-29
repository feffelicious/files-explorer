//! What goes through the pipes. All numbers are little-endian.

use fx_ntfs::{Batch, FileEntry, Link, Part, Stats};
use fx_volume::Piece;
use fx_volume::journal::{Changes, Position};
use std::io::{self, Read, Write};

/// All that the helper can be asked to do. Closing the pipe ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Scans an NTFS drive, `A` to `Z`. The number comes back with every reply.
    Scan { id: u32, drive: u8 },
    /// Tells what changes on a drive from this position on, but only when asked with `Next`.
    Follow { id: u32, drive: u8, from: Position },
    /// Asks for the next changes, once there are any. They come one at a time,
    /// so that what changes often is only told as often as it is of use.
    Next { id: u32 },
    /// Ends a scan, or following.
    Stop { id: u32 },
}

impl Command {
    const LEN: usize = 22;

    pub fn write(self, to: &mut impl Write) -> io::Result<()> {
        let nowhere = Position::default();
        let (kind, id, drive, at) = match self {
            Self::Scan { id, drive } => (1, id, drive, nowhere),
            Self::Follow { id, drive, from } => (2, id, drive, from),
            Self::Next { id } => (3, id, 0, nowhere),
            Self::Stop { id } => (4, id, 0, nowhere),
        };
        let mut out = [0; Self::LEN];
        out[0] = kind;
        out[1] = drive;
        out[2..6].copy_from_slice(&id.to_le_bytes());
        out[6..14].copy_from_slice(&at.journal.to_le_bytes());
        out[14..].copy_from_slice(&at.next.to_le_bytes());
        to.write_all(&out)?;
        to.flush()
    }

    /// Gives nothing when the other side has closed the pipe.
    pub fn read(from: &mut impl Read) -> io::Result<Option<Self>> {
        let mut c = [0; Self::LEN];
        match from.read_exact(&mut c) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            result => result?,
        }
        Self::decode(Reading(&c)).map(Some).ok_or_else(malformed)
    }

    fn decode(mut c: Reading<'_>) -> Option<Self> {
        let (kind, drive, id) = (c.u8()?, c.u8()?, c.u32()?);
        let from = Position { journal: c.u64()?, next: c.u64()? };
        let nowhere = from == Position::default();
        match (kind, drive) {
            (1, b'A'..=b'Z') if nowhere => Some(Self::Scan { id, drive }),
            (2, b'A'..=b'Z') => Some(Self::Follow { id, drive, from }),
            (3, 0) if nowhere => Some(Self::Next { id }),
            (4, 0) if nowhere => Some(Self::Stop { id }),
            _ => None,
        }
    }
}

/// What the helper says about the drive when a scan is complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Done {
    pub capacity: u64,
    /// Bytes in use, according to the file system.
    pub used: Option<u64>,
    /// Records caught mid-write that a second look got right.
    pub reread: u64,
    /// Where to follow the drive from, if Windows keeps a journal of it.
    pub position: Option<Position>,
}

#[derive(Debug)]
pub enum Reply {
    Piece(Piece),
    Changes(Changes),
    Done(Done),
    Failed(io::Error),
}

/// Larger than any piece, as those come from at most 4 MiB of records.
const MOST: usize = 64 << 20;
/// The kind and the command's number.
const HEAD: usize = 5;
const PIECE: u8 = 0;
/// Stands for no position.
const NOWHERE: Position = Position { journal: u64::MAX, next: u64::MAX };
const FILE: usize = 35;
const LINK: usize = 16;
const PART: usize = 23;

pub fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the helper and the app do not understand each other")
}

/// Replaces the contents of `buf` with the next message, for [`Reply::decode`].
/// Says to which command it belongs.
pub fn read_message(from: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<u32> {
    let mut len = [0; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if !(HEAD..=MOST).contains(&len) {
        return Err(malformed());
    }
    buf.resize(len, 0);
    from.read_exact(buf)?;
    Ok(u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]))
}

impl Reply {
    /// Replaces the contents of `out` with a complete message.
    pub fn encode(&self, id: u32, out: &mut Vec<u8>) {
        out.clear();
        out.extend([0; 4]);
        out.push(match self {
            Self::Piece(_) => PIECE,
            Self::Done(_) => 1,
            Self::Failed(_) => 2,
            Self::Changes(_) => 3,
        });
        out.extend(id.to_le_bytes());
        match self {
            Self::Piece(p) => {
                out.extend(p.order.to_le_bytes());
                out.extend(p.of.to_le_bytes());
                encode_batch(&p.batch, out);
            }
            Self::Done(d) => {
                let at = d.position.unwrap_or(NOWHERE);
                for n in [d.capacity, d.used.unwrap_or(u64::MAX), d.reread, at.journal, at.next] {
                    out.extend(n.to_le_bytes());
                }
            }
            Self::Changes(c) => {
                out.extend(c.position.journal.to_le_bytes());
                out.extend(c.position.next.to_le_bytes());
                out.push(c.up_to_date.into());
                out.extend((c.records.len() as u32).to_le_bytes());
                for record in &c.records {
                    out.extend(record.to_le_bytes());
                }
                encode_batch(&c.now, out);
            }
            Self::Failed(e) => {
                let kind = match e.kind() {
                    io::ErrorKind::Interrupted => 1,
                    io::ErrorKind::InvalidData => 2,
                    _ => 0u8,
                };
                out.push(kind);
                // Zero means success to Windows, so it can stand for "none".
                out.extend(e.raw_os_error().unwrap_or(0).to_le_bytes());
                out.extend(e.to_string().bytes().take(1000));
            }
        }
        let len = (out.len() - 4) as u32;
        out[..4].copy_from_slice(&len.to_le_bytes());
    }

    /// The opposite of `encode`, but without the length at the start.
    pub fn decode(message: &[u8]) -> Option<Self> {
        let mut m = Reading(message);
        let kind = m.u8()?;
        let _id = m.u32()?;
        let reply = match kind {
            PIECE => {
                let (order, of) = (m.u32()?, m.u32()?);
                Self::Piece(Piece { order, of, batch: decode_batch(&mut m)? })
            }
            1 => {
                let (capacity, used, reread) = (m.u64()?, m.u64()?, m.u64()?);
                let used = (used != u64::MAX).then_some(used);
                let position = Position { journal: m.u64()?, next: m.u64()? };
                Self::Done(Done {
                    capacity,
                    used,
                    reread,
                    position: Some(position).filter(|&p| p != NOWHERE),
                })
            }
            3 => {
                let position = Position { journal: m.u64()?, next: m.u64()? };
                let up_to_date = m.u8()? != 0;
                let count = m.u32()? as usize;
                let records = m.many::<4, _>(count, |r| r.u32())?;
                Self::Changes(Changes { records, now: decode_batch(&mut m)?, position, up_to_date })
            }
            2 => {
                let kind = m.u8()?;
                let code = m.u32()? as i32;
                let text = String::from_utf8_lossy(m.take(m.0.len())?).into_owned();
                Self::Failed(match (kind, code) {
                    (1, _) => io::Error::new(io::ErrorKind::Interrupted, text),
                    (2, 0) => io::Error::new(io::ErrorKind::InvalidData, text),
                    (_, 0) => io::Error::other(text),
                    (_, code) => io::Error::from_raw_os_error(code),
                })
            }
            _ => return None,
        };
        m.0.is_empty().then_some(reply)
    }
}

fn encode_batch(b: &Batch, out: &mut Vec<u8>) {
    out.reserve(100 + b.files.len() * FILE + b.links.len() * LINK + b.parts.len() * PART + b.names.len());
    for n in [b.stats.seen, b.stats.free, b.stats.torn, b.stats.damaged] {
        out.extend(n.to_le_bytes());
    }
    let lens = [b.files.len(), b.links.len(), b.parts.len(), b.names.len(), b.torn.len(), b.unreadable.len()];
    for n in lens {
        out.extend((n as u32).to_le_bytes());
    }
    for f in &b.files {
        let mut r = [0; FILE];
        r[..4].copy_from_slice(&f.record.to_le_bytes());
        r[4..8].copy_from_slice(&f.attributes.to_le_bytes());
        r[8..16].copy_from_slice(&f.modified.to_le_bytes());
        r[16..24].copy_from_slice(&f.size.to_le_bytes());
        r[24..32].copy_from_slice(&f.allocated.to_le_bytes());
        r[32..34].copy_from_slice(&f.sequence.to_le_bytes());
        r[34] = f.is_dir.into();
        out.extend_from_slice(&r);
    }
    for l in &b.links {
        let mut r = [0; LINK];
        r[..4].copy_from_slice(&l.record.to_le_bytes());
        r[4..8].copy_from_slice(&l.parent.to_le_bytes());
        r[8..12].copy_from_slice(&l.name_offset.to_le_bytes());
        r[12..14].copy_from_slice(&l.parent_sequence.to_le_bytes());
        r[14..].copy_from_slice(&l.name_len.to_le_bytes());
        out.extend_from_slice(&r);
    }
    for part in &b.parts {
        out.extend(part.base.to_le_bytes());
        out.extend(part.base_sequence.to_le_bytes());
        out.push(part.size.is_some().into());
        out.extend(part.size.unwrap_or(0).to_le_bytes());
        out.extend(part.allocated.to_le_bytes());
    }
    out.extend_from_slice(&b.names);
    for record in b.torn.iter().chain(&b.unreadable) {
        out.extend(record.to_le_bytes());
    }
}

fn decode_batch(m: &mut Reading<'_>) -> Option<Batch> {
    let stats = Stats { seen: m.u64()?, free: m.u64()?, torn: m.u64()?, damaged: m.u64()? };
    let mut lens = [0; 6];
    for len in &mut lens {
        *len = m.u32()? as usize;
    }
    let [files, links, parts, names, torn, unreadable] = lens;
    let files = m.many::<FILE, _>(files, |r| {
        Some(FileEntry {
            record: r.u32()?,
            attributes: r.u32()?,
            modified: r.u64()?,
            size: r.u64()?,
            allocated: r.u64()?,
            sequence: r.u16()?,
            is_dir: r.u8()? != 0,
        })
    })?;
    let links = m.many::<LINK, _>(links, |r| {
        let (record, parent, name_offset) = (r.u32()?, r.u32()?, r.u32()?);
        let (parent_sequence, name_len) = (r.u16()?, r.u16()?);
        // The names come later, but their length is known.
        let fits = name_offset as usize + usize::from(name_len) <= names;
        fits.then_some(Link { record, parent, parent_sequence, name_len, name_offset })
    })?;
    let parts = m.many::<PART, _>(parts, |r| {
        let (base, base_sequence, sized) = (r.u32()?, r.u16()?, r.u8()? != 0);
        let size = r.u64()?;
        Some(Part { base, base_sequence, size: sized.then_some(size), allocated: r.u64()? })
    })?;
    let names = m.take(names)?.to_vec();
    let torn = m.many::<4, _>(torn, |r| r.u32())?;
    let unreadable = m.many::<4, _>(unreadable, |r| r.u32())?;
    Some(Batch { files, links, parts, names, torn, unreadable, stats })
}

/// The rest of a message. Every method gives nothing if there is too little left.
struct Reading<'a>(&'a [u8]);

impl<'a> Reading<'a> {
    #[inline]
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(len)?;
        self.0 = tail;
        Some(head)
    }

    #[inline]
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    #[inline]
    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|b| b[0])
    }

    #[inline]
    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    #[inline]
    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    #[inline]
    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    /// `count` items of `SIZE` bytes each. Checks the length before setting memory aside.
    fn many<const SIZE: usize, T>(
        &mut self,
        count: usize,
        read: impl Fn(&mut Reading<'_>) -> Option<T>,
    ) -> Option<Vec<T>> {
        let bytes = self.take(count.checked_mul(SIZE)?)?;
        bytes.as_chunks::<SIZE>().0.iter().map(|item| read(&mut Reading(item))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOMEWHERE: Position = Position { journal: 1 << 60, next: 123_456_789_012 };

    pub fn piece() -> Piece {
        let file = |record, is_dir| FileEntry {
            record,
            sequence: 7,
            is_dir,
            attributes: 0x20,
            modified: 1 << 60,
            size: 5_000_000_000,
            allocated: 4096,
        };
        let mut batch = Batch { files: vec![file(5, true), file(77, false)], ..Batch::default() };
        batch.push_link(5, 5, 5, b".\0");
        batch.push_link(77, 5, 5, b"\xe5\0b\0");
        batch.parts = vec![
            Part { base: 77, base_sequence: 7, size: Some(9), allocated: 8192 },
            Part { base: 78, base_sequence: 1, size: None, allocated: 1 },
        ];
        (batch.torn, batch.unreadable) = (vec![99], vec![5, 6]);
        batch.stats = Stats { seen: 4, free: 1, torn: 1, damaged: 2 };
        Piece { order: 3, of: 12, batch }
    }

    fn there_and_back(reply: &Reply) -> (u32, Reply) {
        let (mut out, mut buf) = (Vec::new(), Vec::new());
        reply.encode(42, &mut out);
        let id = read_message(&mut &out[..], &mut buf).unwrap();
        (id, Reply::decode(&buf).unwrap())
    }

    #[test]
    fn replies_survive_the_pipe() {
        let p = piece();
        let (id, Reply::Piece(found)) = there_and_back(&Reply::Piece(p.clone())) else { panic!() };
        // The debug text covers every field.
        assert_eq!((id, format!("{found:?}")), (42, format!("{p:?}")));

        let c = Changes { records: vec![77, 99], now: p.batch, position: SOMEWHERE, up_to_date: true };
        let (id, Reply::Changes(found)) = there_and_back(&Reply::Changes(c.clone())) else { panic!() };
        assert_eq!((id, format!("{found:?}")), (42, format!("{c:?}")));

        for (used, position) in [(None, Some(SOMEWHERE)), (Some(5), None)] {
            let d = Done { capacity: 10, used, reread: 2, position };
            assert!(matches!(there_and_back(&Reply::Done(d)).1, Reply::Done(found) if found == d));
        }
        let failed = |e| match there_and_back(&Reply::Failed(e)).1 {
            Reply::Failed(e) => (e.kind(), e.raw_os_error(), e.to_string()),
            other => panic!("{other:?}"),
        };
        let e = io::Error::from_raw_os_error(2);
        assert_eq!(failed(io::Error::from_raw_os_error(2)), (e.kind(), Some(2), e.to_string()));
        for kind in [io::ErrorKind::Interrupted, io::ErrorKind::InvalidData, io::ErrorKind::Other] {
            assert_eq!(failed(io::Error::new(kind, "why")), (kind, None, "why".to_owned()));
        }
    }

    #[test]
    fn broken_replies_are_refused_without_panic() {
        let mut good = Vec::new();
        Reply::Piece(piece()).encode(1, &mut good);
        for len in 0..good.len() {
            assert!(read_message(&mut &good[..len], &mut Vec::new()).is_err());
            assert!(len < 4 || Reply::decode(&good[4..len]).is_none(), "{len}");
        }
        // Any byte can be wrong. Nearly all of them are numbers, which then just differ.
        for at in 0..good.len() {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut bad = good.clone();
                bad[at] = value;
                let mut buf = Vec::new();
                if read_message(&mut &bad[..], &mut buf).is_err() {
                    continue;
                }
                if let Some(Reply::Piece(p)) = Reply::decode(&buf) {
                    for l in &p.batch.links {
                        let end = l.name_offset as usize + usize::from(l.name_len);
                        assert!(end <= p.batch.names.len());
                    }
                }
            }
        }
    }

    #[test]
    fn only_known_commands_are_taken() {
        let (id, drive) = (0x0102_0304, b'C');
        for command in [
            Command::Scan { id, drive },
            Command::Follow { id, drive, from: SOMEWHERE },
            Command::Next { id },
            Command::Stop { id },
        ] {
            let mut out = Vec::new();
            command.write(&mut out).unwrap();
            assert_eq!(Command::read(&mut &out[..]).unwrap(), Some(command));
        }
        assert_eq!(Command::read(&mut &b""[..]).unwrap(), None);
        for (kind, drive, place) in [
            (1, b'c', 0),
            (1, b'\\', 0),
            (1, b'C', 1),
            (2, 0, 0),
            (3, b'C', 0),
            (4, 0, 1),
            (0, 0, 0),
            (5, 0, 0),
        ] {
            let mut bad = [0; Command::LEN];
            (bad[0], bad[1], bad[20]) = (kind, drive, place);
            assert!(Command::read(&mut &bad[..]).is_err(), "{kind} {drive} {place}");
        }
    }
}
