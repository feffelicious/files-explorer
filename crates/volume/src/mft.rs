//! Direct MFT scan: readers fetch chunks, parsers turn them into [`Batch`]es.

use crate::source::{AlignedBuf, Reader, Source};
use crate::{Piece, Sink};
use fx_ntfs::{
    ATTR_ATTRIBUTE_LIST, ATTR_BITMAP, ATTR_DATA, AttrBody, Attributes, Batch, Geometry, Runs,
    VOLUME_BITMAP_RECORD, apply_fixups, parse_record, reference, u16_at, u32_at, u64_at,
};
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Metadata streams larger than this are taken as damage.
const MAX_STREAM: u64 = 1 << 30;

/// Microseconds to wait before each attempt at reading a record that may be in
/// the middle of being written. The disk needs far less than all of them together.
const ATTEMPTS: [u64; 7] = [0, 50, 100, 500, 1000, 5000, 10_000];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Extent {
    vcn: u64,
    lcn: u64,
    clusters: u64,
}

/// Where the MFT lies on disk, and which of its records are in use.
#[derive(Debug)]
pub struct Mft {
    source: Source,
    reader: Reader,
    pub geometry: Geometry,
    extents: Vec<Extent>,
    /// Bytes of the MFT that hold records.
    pub size: u64,
    bitmap: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Reads in flight, each on its own thread and handle.
    pub readers: usize,
    pub parsers: usize,
    pub chunk: usize,
    /// Skip parts of the MFT whose records are all unused.
    pub skip_unused: bool,
}

impl Options {
    /// Suits the drive: many reads at a time for SSDs, large ones in order for hard disks.
    pub fn suggested(mft: &Mft) -> Self {
        let parsers = std::thread::available_parallelism().map_or(4, usize::from);
        let (readers, chunk) = if mft.on_hard_disk() { (1, 4 << 20) } else { (8, 1 << 20) };
        Self { readers, parsers, chunk, skip_unused: true }
    }
}

/// Files that a walk had to ask about one by one, because their folder's
/// listing does not tell their size on disk.
#[derive(Debug, Default, Clone, Copy)]
pub struct Asked {
    pub files: u64,
    /// Summed over all threads, and also part of the time spent reading.
    pub time: Duration,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub batches: Vec<Batch>,
    pub bytes_read: u64,
    /// Records caught mid-write that a second look got right.
    pub reread: u64,
    pub asked: Asked,
    pub elapsed: Duration,
    /// Summed over all reader threads.
    pub reading: Duration,
    /// Summed over all parser threads.
    pub parsing: Duration,
    /// After a walk, what it takes to list some of the folders again.
    pub known: Option<crate::walk::Known>,
}

struct Job {
    first_record: u32,
    len: usize,
    /// (disk offset, length), in order.
    pieces: Vec<(u64, usize)>,
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("damaged NTFS volume: {what}"))
}

impl Mft {
    #[cfg(windows)]
    fn on_hard_disk(&self) -> bool {
        self.source.is_live() && crate::win::has_seek_penalty(self.reader.file())
    }

    #[cfg(not(windows))]
    fn on_hard_disk(&self) -> bool {
        false
    }

    pub fn open(source: &Source) -> io::Result<Self> {
        let reader = source.open()?;
        let boot = reader.read_range(0, 512)?;
        let geometry = Geometry::parse(&boot).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let mut mft = Self {
            source: source.clone(),
            reader,
            geometry,
            extents: Vec::new(),
            size: 0,
            bitmap: Vec::new(),
        };
        let offset = geometry.mft_lcn * u64::from(geometry.cluster_size);
        let base = mft.fixed(|| mft.reader.read_range(offset, geometry.record_size as usize))?;

        let mut bitmap = (Vec::new(), 0);
        let mut list = None;
        for attr in Attributes::new(&base) {
            let attr = attr.map_err(|()| damaged("$MFT record"))?;
            match (attr.kind, attr.named, attr.body) {
                (ATTR_DATA, false, AttrBody::NonResident { size, .. }) => mft.size = size,
                (ATTR_BITMAP, _, AttrBody::NonResident { size, .. }) => bitmap.1 = size,
                (ATTR_ATTRIBUTE_LIST, _, AttrBody::Resident(v)) => list = Some(v.to_vec()),
                (ATTR_ATTRIBUTE_LIST, _, AttrBody::NonResident { size, runs, .. }) => {
                    let extents = mft.extents_of(runs, 0)?;
                    list = Some(mft.read_stream(&extents, size)?);
                }
                _ => {}
            }
        }
        mft.collect(&base, &mut bitmap.0)?;

        // A very fragmented MFT describes itself in further records. Each of
        // them lies in a part of the MFT that is already mapped.
        let wanted = |kind| kind == ATTR_DATA || kind == ATTR_BITMAP;
        for record in list.iter().flat_map(|l| list_records(l, 0, wanted)) {
            let rec = mft.fixed(|| mft.read_record(record))?;
            mft.collect(&rec, &mut bitmap.0)?;
        }
        if mft.size == 0 || mft.extents.is_empty() {
            return Err(damaged("$MFT has no data"));
        }
        mft.bitmap = mft.read_stream(&bitmap.0, bitmap.1)?;
        Ok(mft)
    }

    /// Reads one of the file system's own records, with its fixups applied.
    fn fixed(&self, read: impl Fn() -> io::Result<Vec<u8>>) -> io::Result<Vec<u8>> {
        for wait in ATTEMPTS {
            std::thread::sleep(Duration::from_micros(wait));
            let mut rec = read()?;
            if rec.get(..4) != Some(b"FILE") {
                return Err(damaged("$MFT record signature"));
            }
            if apply_fixups(&mut rec).is_ok() {
                return Ok(rec);
            }
        }
        Err(damaged("$MFT record fixups"))
    }

    /// Adds the extents of $DATA and $BITMAP found in one of $MFT's own records.
    fn collect(&mut self, rec: &[u8], bitmap: &mut Vec<Extent>) -> io::Result<()> {
        for attr in Attributes::new(rec) {
            let attr = attr.map_err(|()| damaged("$MFT record"))?;
            let AttrBody::NonResident { lowest_vcn, runs, .. } = attr.body else { continue };
            match attr.kind {
                ATTR_DATA if !attr.named => {
                    let more = self.extents_of(runs, lowest_vcn)?;
                    self.extents.extend(more);
                }
                ATTR_BITMAP => bitmap.extend(self.extents_of(runs, lowest_vcn)?),
                _ => {}
            }
        }
        self.extents.sort_by_key(|e| e.vcn);
        bitmap.sort_by_key(|e| e.vcn);
        Ok(())
    }

    fn extents_of(&self, runs: &[u8], mut vcn: u64) -> io::Result<Vec<Extent>> {
        let mut out = Vec::new();
        for run in Runs::new(runs) {
            let run = run.map_err(|()| damaged("runlist"))?;
            let lcn = run.lcn.ok_or_else(|| damaged("hole in metadata"))?;
            let end = lcn.checked_add(run.clusters);
            if end.is_none_or(|e| e > self.geometry.total_clusters) {
                return Err(damaged("runlist leaves the volume"));
            }
            out.push(Extent { vcn, lcn, clusters: run.clusters });
            vcn = vcn.checked_add(run.clusters).ok_or_else(|| damaged("runlist"))?;
        }
        Ok(out)
    }

    /// Disk pieces for `len` bytes of a stream from byte `offset`.
    fn locate(&self, extents: &[Extent], offset: u64, len: usize) -> io::Result<Vec<(u64, usize)>> {
        let cluster = u64::from(self.geometry.cluster_size);
        let mut pieces = Vec::with_capacity(1);
        let (mut at, end) = (offset, offset + len as u64);
        while at < end {
            let vcn = at / cluster;
            let i = extents.partition_point(|e| e.vcn <= vcn);
            let e = i
                .checked_sub(1)
                .map(|i| extents[i])
                .filter(|e| vcn - e.vcn < e.clusters)
                .ok_or_else(|| damaged("gap in metadata"))?;
            let take = ((e.vcn + e.clusters) * cluster).min(end) - at;
            pieces.push((e.lcn * cluster + (at - e.vcn * cluster), take as usize));
            at += take;
        }
        Ok(pieces)
    }

    fn read_stream(&self, extents: &[Extent], size: u64) -> io::Result<Vec<u8>> {
        if size > MAX_STREAM {
            return Err(damaged("metadata stream size"));
        }
        let mut out = Vec::with_capacity(size as usize);
        for (offset, len) in self.locate(extents, 0, size as usize)? {
            out.extend(self.reader.read_range(offset, len)?);
        }
        Ok(out)
    }

    /// Reads one raw record, fixups not applied.
    pub fn read_record(&self, record: u32) -> io::Result<Vec<u8>> {
        let size = self.geometry.record_size as usize;
        let mut out = Vec::with_capacity(size);
        for (offset, len) in self.locate(&self.extents, u64::from(record) * size as u64, size)? {
            out.extend(self.reader.read_range(offset, len)?);
        }
        Ok(out)
    }

    /// Number of records, used or not.
    pub fn records(&self) -> u64 {
        self.size / u64::from(self.geometry.record_size)
    }

    pub fn fragments(&self) -> usize {
        self.extents.len()
    }

    /// Bytes the volume reports as used, according to `$Bitmap`.
    pub fn used_bytes(&self) -> io::Result<u64> {
        let rec = self.fixed(|| self.read_record(VOLUME_BITMAP_RECORD))?;
        for attr in Attributes::new(&rec) {
            let attr = attr.map_err(|()| damaged("$Bitmap record"))?;
            if let (ATTR_DATA, false, AttrBody::NonResident { size, runs, .. }) =
                (attr.kind, attr.named, attr.body)
            {
                let bits = self.read_stream(&self.extents_of(runs, 0)?, size)?;
                // Bits past the last cluster are set as padding.
                let total = self.geometry.total_clusters;
                let whole = &bits[..bits.len().min((total / 8) as usize)];
                let mut used: u64 = whole.iter().map(|b| u64::from(b.count_ones())).sum();
                if let Some(last) = bits.get(whole.len()) {
                    used += u64::from((last & ((1 << (total % 8)) - 1)).count_ones());
                }
                return Ok(used * u64::from(self.geometry.cluster_size));
            }
        }
        Err(damaged("$Bitmap has no data"))
    }

    /// Splits the MFT into reads of at most `chunk` bytes.
    fn plan(&self, chunk: usize, skip_unused: bool) -> io::Result<Vec<Job>> {
        let record = u64::from(self.geometry.record_size);
        // Every read starts and ends on a cluster, which satisfies unbuffered I/O.
        let unit = record.max(u64::from(self.geometry.cluster_size));
        let block = (256 * 1024u64).max(unit);
        let chunk = (chunk as u64).max(block) / block * block;
        let end = self.size.next_multiple_of(unit);
        if self.size / record > u64::from(u32::MAX) {
            return Err(damaged("MFT size"));
        }
        // Eight records per bitmap byte. Bytes missing from the bitmap count as used.
        let block_bytes = (block / record / 8).max(1) as usize;
        let in_use = |at: u64| {
            let first = (at / record / 8) as usize;
            let last = (first + block_bytes).min(self.bitmap.len());
            self.bitmap.get(first..last).is_none_or(|b| b.iter().any(|&b| b != 0))
        };

        let mut jobs = Vec::new();
        let mut at = 0;
        while at < end {
            if skip_unused && !in_use(at) {
                at += block;
                continue;
            }
            let mut stop = at + block;
            while stop < end && stop - at < chunk && (!skip_unused || in_use(stop)) {
                stop += block;
            }
            let len = (stop.min(end) - at) as usize;
            jobs.push(Job {
                first_record: (at / record) as u32,
                len,
                pieces: self.locate(&self.extents, at, len)?,
            });
            at = stop;
        }
        Ok(jobs)
    }

    /// Only reads, to find out how fast the disk can deliver the MFT.
    pub fn read_only(&self, options: Options) -> io::Result<Scan> {
        self.run(options, None)
    }

    /// Reads and parses every record.
    pub fn scan(&self, options: Options) -> io::Result<Scan> {
        crate::collect(|sink| self.scan_into(options, sink))
    }

    /// Reads and parses every record, and hands over the results as they come.
    pub fn scan_into(&self, options: Options, sink: Sink<'_>) -> io::Result<Scan> {
        self.run(options, Some(sink))
    }

    /// Reads records again that were caught mid-write. Returns how many came out right.
    fn mend(&self, batch: &mut Batch) -> io::Result<u64> {
        let mut mended = 0;
        for record in std::mem::take(&mut batch.torn) {
            match self.fetch(record)? {
                Some(good) => {
                    mended += 1;
                    batch.stats.torn -= 1;
                    batch.append(&good);
                }
                None => batch.torn.push(record),
            }
        }
        Ok(mended)
    }

    /// Reads and parses one record. Gives nothing if it is being written all the time.
    pub fn fetch(&self, record: u32) -> io::Result<Option<Batch>> {
        for wait in ATTEMPTS {
            std::thread::sleep(Duration::from_micros(wait));
            let mut out = Batch::default();
            parse_record(&mut self.read_record(record)?, record, &self.geometry, &mut out);
            if out.stats.torn == 0 {
                return Ok(Some(out));
            }
        }
        Ok(None)
    }

    /// Without a `sink` the records are only read, not parsed.
    fn run(&self, options: Options, sink: Option<Sink<'_>>) -> io::Result<Scan> {
        let parse = sink.is_some();
        let start = Instant::now();
        let jobs = self.plan(options.chunk, options.skip_unused)?;
        let readers = options.readers.clamp(1, jobs.len().max(1));
        let parsers = options.parsers.max(1);
        let buffer_len = jobs.iter().map(|j| j.len).max().unwrap_or(0);

        let buffers = readers + if parse { parsers + 2 } else { 0 };
        let (free_tx, free_rx) = crossbeam_channel::bounded(buffers);
        let (full_tx, full_rx) = crossbeam_channel::bounded::<(usize, AlignedBuf)>(buffers);
        for _ in 0..buffers {
            free_tx.send(AlignedBuf::new(buffer_len)).expect("channel has room");
        }

        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let error = Mutex::new(None);
        let (reading, parsing) = (AtomicU64::new(0), AtomicU64::new(0));
        let reread = AtomicU64::new(0);
        let fail = |e: io::Error| {
            failed.store(true, Relaxed);
            error.lock().unwrap().get_or_insert(e);
        };

        std::thread::scope(|s| {
            for _ in 0..readers {
                let (free_tx, free_rx, full_tx) = (free_tx.clone(), free_rx.clone(), full_tx.clone());
                let (jobs, next, failed, fail, reading) = (&jobs, &next, &failed, &fail, &reading);
                s.spawn(move || {
                    let mut spent = Duration::ZERO;
                    let result = (|| -> io::Result<()> {
                        let reader = self.source.open()?;
                        while !failed.load(Relaxed) {
                            let index = next.fetch_add(1, Relaxed);
                            let Some(job) = jobs.get(index) else { break };
                            let Ok(mut buf) = free_rx.recv() else { break };
                            let t = Instant::now();
                            let mut at = 0;
                            for &(offset, len) in &job.pieces {
                                reader.read_exact_at(&mut buf.as_mut()[at..at + len], offset)?;
                                at += len;
                            }
                            spent += t.elapsed();
                            let sent = if parse {
                                full_tx.send((index, buf)).is_ok()
                            } else {
                                free_tx.send(buf).is_ok()
                            };
                            if !sent {
                                break;
                            }
                        }
                        Ok(())
                    })();
                    if let Err(e) = result {
                        fail(e);
                    }
                    reading.fetch_add(spent.as_nanos() as u64, Relaxed);
                });
            }
            for sink in sink.iter().flat_map(|sink| std::iter::repeat_n(*sink, parsers)) {
                let (free_tx, full_rx) = (free_tx.clone(), full_rx.clone());
                let (jobs, parsing, failed, fail, reread) = (&jobs, &parsing, &failed, &fail, &reread);
                let geometry = &self.geometry;
                s.spawn(move || {
                    let mut spent = Duration::ZERO;
                    let size = geometry.record_size as usize;
                    for (index, mut buf) in full_rx {
                        // Keep taking buffers, or the readers would wait forever.
                        if failed.load(Relaxed) {
                            let _ = free_tx.send(buf);
                            continue;
                        }
                        let t = Instant::now();
                        let job = &jobs[index];
                        let mut batch = Batch::with_capacity(job.len / size);
                        for (i, rec) in buf.as_mut()[..job.len].chunks_exact_mut(size).enumerate() {
                            parse_record(rec, job.first_record + i as u32, geometry, &mut batch);
                        }
                        spent += t.elapsed();
                        // Fails only when all readers have finished, and then nobody needs it.
                        let _ = free_tx.send(buf);
                        match self.mend(&mut batch) {
                            Ok(mended) => _ = reread.fetch_add(mended, Relaxed),
                            Err(e) => fail(e),
                        }
                        let piece = Piece { order: index as u32, of: jobs.len() as u32, batch };
                        if !failed.load(Relaxed) && sink(piece).is_break() {
                            fail(crate::stopped());
                        }
                    }
                    parsing.fetch_add(spent.as_nanos() as u64, Relaxed);
                });
            }
            // The threads hold their own ends; dropping these lets the channels close.
            drop((free_tx, free_rx, full_tx, full_rx));
        });

        if let Some(e) = error.into_inner().unwrap() {
            return Err(e);
        }
        Ok(Scan {
            bytes_read: jobs.iter().map(|j| j.len as u64).sum(),
            reread: reread.into_inner(),
            elapsed: start.elapsed(),
            reading: Duration::from_nanos(reading.into_inner()),
            parsing: Duration::from_nanos(parsing.into_inner()),
            ..Scan::default()
        })
    }
}

/// Records other than the base one that hold attributes of a wanted kind, in
/// the order of the attribute list.
pub(crate) fn list_records(list: &[u8], base: u32, wanted: impl Fn(u32) -> bool) -> Vec<u32> {
    let mut found = Vec::new();
    let mut rest = list;
    while let (Some(kind), Some(len)) = (u32_at(rest, 0), u16_at(rest, 4)) {
        let record = u64_at(rest, 16).and_then(reference).map(|(r, _)| r);
        if let Some(r) = record
            && wanted(kind)
            && r != base
            && !found.contains(&r)
        {
            found.push(r);
        }
        match rest.get(usize::from(len)..) {
            Some(r) if len >= 26 => rest = r,
            _ => break,
        }
    }
    found
}
