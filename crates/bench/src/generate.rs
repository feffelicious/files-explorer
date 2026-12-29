//! Writes a synthetic NTFS image: boot sector, MFT and bitmaps, but no file
//! contents. Enough for the scanner, and quick to create at any size. It is
//! not meant to be mounted.

use crate::Result;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

const CLUSTER: u64 = 4096;
const RECORD: usize = 1024;
const FIRST_FILE: u32 = 24;
const MFT_LCN: u64 = 16;
const ROOT: u64 = (5 << 48) | 5;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Record {
    bytes: [u8; RECORD],
    at: usize,
}

impl Record {
    fn new(number: u32, sequence: u16, flags: u16) -> Self {
        let mut r = Self { bytes: [0; RECORD], at: 56 };
        r.put(0, b"FILE");
        r.put(4, &48u16.to_le_bytes());
        r.put(6, &3u16.to_le_bytes());
        r.put(16, &sequence.to_le_bytes());
        r.put(18, &1u16.to_le_bytes());
        r.put(20, &56u16.to_le_bytes());
        r.put(22, &flags.to_le_bytes());
        r.put(28, &(RECORD as u32).to_le_bytes());
        r.put(44, &number.to_le_bytes());
        r
    }

    fn put(&mut self, at: usize, v: &[u8]) {
        self.bytes[at..at + v.len()].copy_from_slice(v);
    }

    fn attribute(&mut self, kind: u32, header: usize, body: &[u8]) -> usize {
        let (a, len) = (self.at, (header + body.len()).next_multiple_of(8));
        self.put(a, &kind.to_le_bytes());
        self.put(a + 4, &(len as u32).to_le_bytes());
        self.put(a + header, body);
        self.at += len;
        a
    }

    fn resident(&mut self, kind: u32, value: &[u8]) {
        let a = self.attribute(kind, 24, value);
        self.put(a + 16, &(value.len() as u32).to_le_bytes());
        self.put(a + 20, &24u16.to_le_bytes());
    }

    fn stream(&mut self, kind: u32, size: u64, runs: &[(u64, u64)]) {
        let mut pairs = Vec::new();
        let (mut previous, mut clusters) = (0i64, 0);
        for &(lcn, count) in runs {
            pairs.push(0x54);
            pairs.extend(&(count as u32).to_le_bytes());
            pairs.extend(&(lcn as i64 - previous).to_le_bytes()[..5]);
            (previous, clusters) = (lcn as i64, clusters + count);
        }
        pairs.push(0);
        let a = self.attribute(kind, 64, &pairs);
        self.bytes[a + 8] = 1;
        self.put(a + 24, &clusters.saturating_sub(1).to_le_bytes());
        self.put(a + 32, &64u16.to_le_bytes());
        self.put(a + 40, &(clusters * CLUSTER).to_le_bytes());
        self.put(a + 48, &size.to_le_bytes());
        self.put(a + 56, &size.to_le_bytes());
    }

    fn info(&mut self, modified: u64, attributes: u32) {
        let mut v = [0u8; 72];
        for i in 0..4 {
            v[i * 8..i * 8 + 8].copy_from_slice(&modified.to_le_bytes());
        }
        v[32..36].copy_from_slice(&attributes.to_le_bytes());
        self.resident(0x10, &v);
    }

    fn name(&mut self, parent: u64, name: &str) {
        let mut v = vec![0u8; 66];
        v[..8].copy_from_slice(&parent.to_le_bytes());
        v[64] = name.len() as u8;
        v[65] = 1;
        v.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
        self.resident(0x30, &v);
    }

    fn finish(mut self) -> [u8; RECORD] {
        self.put(self.at, &u32::MAX.to_le_bytes());
        self.put(24, &(self.at as u32 + 8).to_le_bytes());
        self.put(48, &[1, 0]);
        for i in 1..=2 {
            let end = i * 512;
            let saved = [self.bytes[end - 2], self.bytes[end - 1]];
            self.put(48 + 2 * i, &saved);
            self.put(end - 2, &[1, 0]);
        }
        self.bytes
    }
}

const EXTENSIONS: [&str; 12] =
    ["dll", "txt", "js", "png", "json", "exe", "h", "mp4", "manifest", "cat", "log", "py"];

pub fn image(path: &Path, files: u32) -> Result<()> {
    if path.exists() {
        return Err(format!("{} already exists", path.display()).into());
    }
    let records = files.checked_add(FIRST_FILE).ok_or("too many files")?;
    let mft_clusters = (u64::from(records) * RECORD as u64).div_ceil(CLUSTER);
    let mft_bitmap = u64::from(records).div_ceil(64) * 8;
    let mft_bitmap_lcn = MFT_LCN + mft_clusters;
    let mft_bitmap_clusters = mft_bitmap.div_ceil(CLUSTER);
    // Room for an average of 60 clusters per file, twice what they get.
    let total = 1_000_000 + mft_clusters * 2 + u64::from(files) * 60;
    let bitmap = total.div_ceil(64) * 8;
    let bitmap_lcn = mft_bitmap_lcn + mft_bitmap_clusters;
    let bitmap_clusters = bitmap.div_ceil(CLUSTER);
    let mut free = bitmap_lcn + bitmap_clusters;

    let mut out = BufWriter::with_capacity(4 << 20, File::create_new(path)?);
    out.get_ref().set_len(total * CLUSTER)?;

    let mut boot = [0u8; 512];
    boot[3..11].copy_from_slice(b"NTFS    ");
    boot[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
    boot[0x0D] = 8;
    boot[0x28..0x30].copy_from_slice(&(total * 8).to_le_bytes());
    boot[0x30..0x38].copy_from_slice(&MFT_LCN.to_le_bytes());
    boot[0x40] = 0xF6;
    out.write_all(&boot)?;
    out.seek(SeekFrom::Start(MFT_LCN * CLUSTER))?;

    let mut rng = Random(0x2545_F491_4F6C_DD1D);
    let mut folders = vec![ROOT];
    for number in 0..records {
        let mut r = Record::new(number, 1, 1);
        match number {
            0 => {
                r.info(1, 6);
                r.name(ROOT, "$MFT");
                r.stream(0x80, u64::from(records) * RECORD as u64, &[(MFT_LCN, mft_clusters)]);
                r.stream(0xB0, mft_bitmap, &[(mft_bitmap_lcn, mft_bitmap_clusters)]);
            }
            5 => {
                r = Record::new(number, 5, 3);
                r.info(1, 6);
                r.name(ROOT, ".");
            }
            6 => {
                r.info(1, 6);
                r.name(ROOT, "$Bitmap");
                r.stream(0x80, bitmap, &[(bitmap_lcn, bitmap_clusters)]);
            }
            n if n < FIRST_FILE => r = Record::new(number, 1, 0),
            _ => {
                // Mostly the latest folders, so that siblings lie close together as on real disks.
                let near = (folders.len() as u64).min(40);
                let parent = folders[folders.len() - 1 - rng.below(near) as usize];
                let dir = rng.below(8) == 0;
                r = Record::new(number, 1, if dir { 3 } else { 1 });
                r.info(rng.next() >> 8, if dir { 0 } else { 0x20 });
                if dir {
                    r.name(parent, &format!("folder_{:x}", rng.below(1 << 32)));
                    folders.push((1 << 48) | u64::from(number));
                } else {
                    let ext = EXTENSIONS[rng.below(12) as usize];
                    r.name(parent, &format!("item-{:x}-{number}.{ext}", rng.below(1 << 24)));
                    if rng.below(10) == 0 {
                        r.resident(0x80, &vec![7; rng.below(500) as usize]);
                    } else {
                        let scale = 1 << rng.below(8);
                        let clusters = 1 + rng.below(scale);
                        let size = clusters * CLUSTER - rng.below(CLUSTER);
                        let first = clusters.div_ceil(2);
                        let whole = [(free, clusters)];
                        let halves = [(free, first), (free + first, clusters - first)];
                        // Every eighth file is in two pieces.
                        let split = clusters > 1 && rng.below(8) == 0;
                        r.stream(0x80, size, if split { &halves } else { &whole });
                        free += clusters;
                    }
                }
            }
        }
        out.write_all(&r.finish())?;
    }
    if free > total {
        return Err("the generated files do not fit; this is a bug in the generator".into());
    }
    out.seek(SeekFrom::Start(mft_bitmap_lcn * CLUSTER))?;
    let mut bits = vec![0u8; mft_bitmap as usize];
    for r in (0..records).filter(|r| matches!(r, 0 | 5 | 6 | FIRST_FILE..)) {
        bits[r as usize / 8] |= 1 << (r % 8);
    }
    out.write_all(&bits)?;
    out.seek(SeekFrom::Start(bitmap_lcn * CLUSTER))?;
    let mut bits = vec![0u8; bitmap as usize];
    // The clusters before the MFT belong to nobody here, so they stay free.
    for c in (MFT_LCN..free).chain(total..bitmap * 8) {
        bits[(c / 8) as usize] |= 1 << (c % 8);
    }
    out.write_all(&bits)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_volume::Source;
    use fx_volume::mft::{Mft, Options};
    use std::ops::ControlFlow;

    #[test]
    fn records_caught_mid_write_are_noticed_and_can_be_read_later() {
        let path = std::env::temp_dir().join(format!("fxbench-torn-{}.img", std::process::id()));
        image(&path, 500).unwrap();
        let options = Options { readers: 2, parsers: 2, chunk: 1 << 20, skip_unused: true };
        let mft = Mft::open(&Source::new(path.to_str().unwrap())).unwrap();
        let whole = mft.scan(options).unwrap();
        assert!(whole.batches.iter().all(|b| b.torn.is_empty()));

        let check = MFT_LCN * CLUSTER + 100 * RECORD as u64 + 510;
        let write = |bytes: &[u8]| {
            let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.seek(SeekFrom::Start(check)).unwrap();
            f.write_all(bytes).unwrap();
        };
        write(&[2, 0]);
        let scan = mft.scan(options).unwrap();
        let count = |s: &fx_volume::mft::Scan| s.batches.iter().map(|b| b.files.len()).sum::<usize>();
        assert_eq!(scan.batches.iter().map(|b| b.stats.torn).sum::<u64>(), 1);
        assert_eq!((count(&scan), scan.reread), (count(&whole) - 1, 0));
        assert!(mft.fetch(100).unwrap().is_none());
        write(&[1, 0]);
        assert_eq!(mft.fetch(100).unwrap().unwrap().files[0].record, 100);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_helper_gives_the_same_result_and_can_be_stopped() {
        let path = std::env::temp_dir().join(format!("fxbench-helper-{}.img", std::process::id()));
        image(&path, 20_000).unwrap();
        let source = Source::new(path.to_str().unwrap());
        let mft = Mft::open(&source).unwrap();
        let direct = mft.scan(Options::suggested(&mft)).unwrap();

        let session = fx_ipc::Session::local(move |drive: char, sink: fx_volume::Sink<'_>| {
            let missing = Source::new("no/such/drive");
            fx_ipc::scan_volume(if drive == 'C' { &source } else { &missing }, sink)
        });
        let session = session.unwrap();
        let scan = |drive, most| {
            let pieces = std::sync::Mutex::new(Vec::new());
            let result = session.scan(drive, &|piece| {
                let mut pieces = pieces.lock().unwrap();
                pieces.push(piece);
                if pieces.len() < most { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            });
            (result, pieces.into_inner().unwrap())
        };
        // The same session goes on after a failure and after being stopped.
        for _ in 0..2 {
            assert_eq!(scan('D', 1000).0.unwrap_err().kind(), std::io::ErrorKind::NotFound);
            assert_eq!(scan('C', 2).0.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
            let (done, pieces) = scan('c', 1000);
            let done = done.unwrap();
            assert_eq!((done.capacity, done.used), (mft.geometry.volume_bytes(), mft.used_bytes().ok()));
            assert!(pieces.len() > 3 && pieces.iter().all(|p| p.of as usize == pieces.len()));
            let batches = fx_volume::in_order(pieces);
            assert_eq!(format!("{batches:?}"), format!("{:?}", direct.batches));
        }
        assert!(scan('/', 1).0.is_err());
        drop(session);
        std::fs::remove_file(&path).unwrap();
    }

    /// A crafted USB stick must not be able to crash the scan, which runs as
    /// administrator. Damages the boot sector and the MFT, its own records most of all.
    #[test]
    #[cfg(unix)]
    fn damaged_volumes_never_panic() {
        use std::os::unix::fs::FileExt;
        let path = std::env::temp_dir().join(format!("fxbench-damaged-{}.img", std::process::id()));
        image(&path, 300).unwrap();
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let options = Options { readers: 1, parsers: 1, chunk: 1 << 20, skip_unused: true };
        let mut rng = Random(0x9E37_79B9_7F4A_7C15);
        let (mut opened, mut placed) = (0, 0);
        for _ in 0..1000 {
            let mut undo = Vec::new();
            for _ in 0..1 + rng.below(4) {
                let mft = MFT_LCN * CLUSTER;
                let at = match rng.below(4) {
                    0 => rng.below(90),
                    1 => mft + rng.below(1024),
                    2 => mft + 6 * 1024 + rng.below(1024),
                    _ => mft + rng.below(324 * 1024),
                };
                let mut old = [0];
                file.read_exact_at(&mut old, at).unwrap();
                undo.push((at, old));
                file.write_all_at(&[rng.next() as u8], at).unwrap();
            }
            if let Ok(mft) = Mft::open(&Source::new(path.to_str().unwrap())) {
                opened += 1;
                let _ = mft.used_bytes();
                if let Ok(scan) = mft.scan(options) {
                    let t = fx_index::Tree::build(scan.batches);
                    placed += u32::from(t.totals.unplaced < 10);
                }
            }
            for (at, old) in undo.into_iter().rev() {
                file.write_all_at(&old, at).unwrap();
            }
        }
        std::fs::remove_file(&path).unwrap();
        // Otherwise the damage is too thorough to test anything but the first check.
        assert!(opened > 300 && placed > 150, "{opened} opened, {placed} nearly whole");
    }
}
