use crate::batch::{Batch, FileEntry, Part};
use crate::bytes::{u16_at, u32_at, u64_at};
use crate::runs::Runs;
use crate::{
    ATTR_DATA, ATTR_FILE_NAME, ATTR_REPARSE_POINT, ATTR_STANDARD_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, Geometry,
};

/// Fixups protect every 512 bytes, whatever the sector size.
pub const STRIDE: usize = 512;

const FLAG_IN_USE: u16 = 1;
const FLAG_DIRECTORY: u16 = 2;
const NAMESPACE_DOS: u8 = 2;

/// Whether a reparse tag marks a file or folder managed by a cloud service
/// such as OneDrive. There are 16 of these tags, for the services' own use.
pub fn is_cloud_tag(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixupError {
    /// The record was being written while it was read.
    Torn,
    Malformed,
}

/// Verifies the update sequence and restores the bytes it replaced.
#[inline]
pub fn apply_fixups(rec: &mut [u8]) -> Result<(), FixupError> {
    use FixupError::{Malformed, Torn};
    let offset = usize::from(u16_at(rec, 4).ok_or(Malformed)?);
    let count = usize::from(u16_at(rec, 6).ok_or(Malformed)?);
    if count != rec.len() / STRIDE + 1 || offset + 2 * count > STRIDE - 2 {
        return Err(Malformed);
    }
    let check = [rec[offset], rec[offset + 1]];
    for i in 1..count {
        let end = i * STRIDE;
        if rec[end - 2..end] != check {
            return Err(Torn);
        }
    }
    for i in 1..count {
        let (from, end) = (offset + 2 * i, i * STRIDE);
        rec[end - 2] = rec[from];
        rec[end - 1] = rec[from + 1];
    }
    Ok(())
}

/// Splits a file reference into record number and sequence number.
/// NTFS allows at most 2^32 records; anything above is damage.
#[inline]
pub fn reference(raw: u64) -> Option<(u32, u16)> {
    let record = u32::try_from(raw & 0xFFFF_FFFF_FFFF).ok()?;
    Some((record, (raw >> 48) as u16))
}

#[derive(Debug, Clone, Copy)]
pub enum AttrBody<'a> {
    Resident(&'a [u8]),
    NonResident { lowest_vcn: u64, size: u64, runs: &'a [u8] },
}

#[derive(Debug, Clone, Copy)]
pub struct Attribute<'a> {
    pub kind: u32,
    pub named: bool,
    pub body: AttrBody<'a>,
}

/// Iterates over a record's attributes. Fixups must already be applied.
pub struct Attributes<'a> {
    rest: Option<&'a [u8]>,
}

impl<'a> Attributes<'a> {
    #[inline]
    pub fn new(rec: &'a [u8]) -> Self {
        let first = u16_at(rec, 20).map_or(usize::MAX, usize::from);
        let used = u32_at(rec, 24).map_or(0, |u| (u as usize).min(rec.len()));
        // An empty slice makes the iterator report damage rather than end silently.
        Self { rest: Some(rec.get(first..used).unwrap_or(&[])) }
    }

    #[inline]
    fn step(&mut self, all: &'a [u8]) -> Result<Option<Attribute<'a>>, ()> {
        let kind = u32_at(all, 0).ok_or(())?;
        if kind == u32::MAX {
            return Ok(None);
        }
        let len = u32_at(all, 4).ok_or(())? as usize;
        if len < 24 || !len.is_multiple_of(8) {
            return Err(());
        }
        let a = all.get(..len).ok_or(())?;
        let body = if a[8] == 0 {
            let size = u32_at(a, 16).ok_or(())? as usize;
            let off = usize::from(u16_at(a, 20).ok_or(())?);
            AttrBody::Resident(a.get(off..).and_then(|v| v.get(..size)).ok_or(())?)
        } else {
            let runs = usize::from(u16_at(a, 32).ok_or(())?);
            AttrBody::NonResident {
                lowest_vcn: u64_at(a, 16).ok_or(())?,
                size: u64_at(a, 48).ok_or(())?,
                runs: a.get(runs..).ok_or(())?,
            }
        };
        self.rest = Some(&all[len..]);
        Ok(Some(Attribute { kind, named: a[9] != 0, body }))
    }
}

impl<'a> Iterator for Attributes<'a> {
    type Item = Result<Attribute<'a>, ()>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let all = self.rest.take()?;
        self.step(all).transpose()
    }
}

/// Parses one raw record into `out`. `rec` is modified by the fixups.
#[inline]
pub fn parse_record(rec: &mut [u8], record: u32, geo: &Geometry, out: &mut Batch) {
    out.stats.seen += 1;
    // Never-used records are zeroed; freed ones keep their magic without the in-use flag.
    if rec.get(..4) != Some(b"FILE") {
        if rec.get(..4) == Some(b"BAAD") {
            out.stats.damaged += 1;
        } else {
            out.stats.free += 1;
        }
        return;
    }
    let flags = u16_at(rec, 22).unwrap_or(0);
    if flags & FLAG_IN_USE == 0 {
        out.stats.free += 1;
        return;
    }
    match apply_fixups(rec) {
        Ok(()) => {}
        Err(FixupError::Torn) => {
            out.stats.torn += 1;
            out.torn.push(record);
            return;
        }
        Err(FixupError::Malformed) => {
            out.stats.damaged += 1;
            return;
        }
    }
    parse_fixed(rec, record, geo, out);
}

/// Parses a record in use whose fixups are applied already.
#[inline]
pub fn parse_fixed(rec: &[u8], record: u32, geo: &Geometry, out: &mut Batch) {
    let sequence = u16_at(rec, 16).unwrap_or(0);
    let base_raw = u64_at(rec, 32).unwrap_or(0);
    let Some((base, base_sequence)) = reference(base_raw) else {
        out.stats.damaged += 1;
        return;
    };
    let owner = if base_raw == 0 { record } else { base };

    let mut damaged = false;
    let mut size = None;
    let mut allocated = 0u64;
    let mut attributes = 0;
    let mut modified = 0;
    let mut cloud = false;

    for attr in Attributes::new(rec) {
        let Ok(attr) = attr else {
            damaged = true;
            break;
        };
        match attr.body {
            AttrBody::Resident(value) => match attr.kind {
                ATTR_STANDARD_INFORMATION => {
                    modified = u64_at(value, 8).unwrap_or(0);
                    // The highest ones are notes that NTFS makes for itself.
                    attributes = u32_at(value, 32).unwrap_or(0) & 0x0FFF_FFFF;
                }
                ATTR_FILE_NAME => damaged |= !push_file_name(value, owner, out),
                ATTR_DATA if !attr.named => size = Some(value.len() as u64),
                ATTR_REPARSE_POINT => cloud = u32_at(value, 0).is_some_and(is_cloud_tag),
                _ => {}
            },
            AttrBody::NonResident { lowest_vcn, size: stream_size, runs } => {
                if attr.kind == ATTR_DATA && !attr.named && lowest_vcn == 0 {
                    size = Some(stream_size);
                }
                // Counting real clusters is right for sparse, compressed and
                // compacted files alike, and for streams split over records.
                match allocated_clusters(runs, geo.total_clusters) {
                    Some(n) => {
                        allocated = allocated.saturating_add(n.saturating_mul(u64::from(geo.cluster_size)));
                    }
                    None => damaged = true,
                }
            }
        }
    }
    out.stats.damaged += u64::from(damaged);

    if base_raw == 0 {
        let is_dir = u16_at(rec, 22).unwrap_or(0) & FLAG_DIRECTORY != 0;
        if is_dir {
            attributes |= FILE_ATTRIBUTE_DIRECTORY;
        } else if cloud && allocated == 0 && size > Some(0) {
            attributes |= FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        }
        out.files.push(FileEntry {
            record,
            sequence,
            is_dir,
            attributes,
            modified,
            size: size.unwrap_or(0),
            allocated,
        });
    } else if size.is_some() || allocated > 0 {
        out.parts.push(Part { base, base_sequence, size, allocated });
    }
}

#[inline]
fn push_file_name(value: &[u8], owner: u32, out: &mut Batch) -> bool {
    let Some(&[chars, namespace]) = value.get(64..66) else {
        return false;
    };
    if namespace == NAMESPACE_DOS {
        return true;
    }
    let Some(name) = value.get(66..66 + 2 * usize::from(chars)) else {
        return false;
    };
    let Some((parent, parent_sequence)) = u64_at(value, 0).and_then(reference) else {
        return false;
    };
    out.push_link(owner, parent, parent_sequence, name)
}

/// Clusters in a runlist that are really allocated, or `None` if it is malformed
/// or points outside the volume.
#[inline]
fn allocated_clusters(runs: &[u8], total_clusters: u64) -> Option<u64> {
    let mut sum = 0u64;
    for run in Runs::new(runs) {
        let run = run.ok()?;
        if let Some(lcn) = run.lcn {
            if lcn.checked_add(run.clusters)? > total_clusters {
                return None;
            }
            sum = sum.checked_add(run.clusters)?;
        }
    }
    Some(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEO: Geometry = Geometry {
        sector_size: 512,
        cluster_size: 4096,
        record_size: 1024,
        total_clusters: 1_000_000,
        mft_lcn: 4,
    };

    fn resident(kind: u32, name_chars: u8, value: &[u8]) -> Vec<u8> {
        let value_off = 24 + 2 * usize::from(name_chars);
        let len = (value_off + value.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[9] = name_chars;
        a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[20..22].copy_from_slice(&(value_off as u16).to_le_bytes());
        a[value_off..value_off + value.len()].copy_from_slice(value);
        a
    }

    fn non_resident(kind: u32, named: bool, lowest_vcn: u64, size: u64, runs: &[u8]) -> Vec<u8> {
        let len = (64 + runs.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1;
        a[9] = u8::from(named);
        a[16..24].copy_from_slice(&lowest_vcn.to_le_bytes());
        a[32..34].copy_from_slice(&64u16.to_le_bytes());
        a[48..56].copy_from_slice(&size.to_le_bytes());
        a[64..64 + runs.len()].copy_from_slice(runs);
        a
    }

    fn file_name(parent: u64, namespace: u8, name: &str) -> Vec<u8> {
        let mut v = vec![0u8; 66];
        v[0..8].copy_from_slice(&parent.to_le_bytes());
        v[64] = name.encode_utf16().count() as u8;
        v[65] = namespace;
        v.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
        resident(ATTR_FILE_NAME, 0, &v)
    }

    fn standard_info(modified: u64, attributes: u32) -> Vec<u8> {
        let mut v = vec![0u8; 48];
        v[8..16].copy_from_slice(&modified.to_le_bytes());
        v[32..36].copy_from_slice(&attributes.to_le_bytes());
        resident(ATTR_STANDARD_INFORMATION, 0, &v)
    }

    /// Builds a record as it is on disk, with fixups in place.
    fn record(flags: u16, sequence: u16, base: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&48u16.to_le_bytes());
        r[6..8].copy_from_slice(&3u16.to_le_bytes());
        r[16..18].copy_from_slice(&sequence.to_le_bytes());
        r[20..22].copy_from_slice(&56u16.to_le_bytes());
        r[22..24].copy_from_slice(&flags.to_le_bytes());
        r[32..40].copy_from_slice(&base.to_le_bytes());
        let mut at = 56;
        for a in attrs {
            r[at..at + a.len()].copy_from_slice(a);
            at += a.len();
        }
        r[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        at += 8;
        r[24..28].copy_from_slice(&(at as u32).to_le_bytes());
        r[48..50].copy_from_slice(&[0xAB, 0xCD]);
        for i in 1..=2 {
            let end = i * STRIDE;
            let (a, b) = (r[end - 2], r[end - 1]);
            r[48 + 2 * i] = a;
            r[49 + 2 * i] = b;
            r[end - 2..end].copy_from_slice(&[0xAB, 0xCD]);
        }
        r
    }

    fn parse(mut rec: Vec<u8>, number: u32) -> Batch {
        let mut out = Batch::default();
        parse_record(&mut rec, number, &GEO, &mut out);
        out
    }

    const PARENT: u64 = (7 << 48) | 50;

    #[test]
    fn small_file_has_no_allocation() {
        let b = parse(
            record(
                1,
                3,
                0,
                &[
                    standard_info(42, 0x20),
                    file_name(PARENT, 2, "README~1.TXT"),
                    file_name(PARENT, 1, "readme first.txt"),
                    resident(ATTR_DATA, 0, b"hello"),
                ],
            ),
            100,
        );
        assert_eq!(
            b.files,
            [FileEntry {
                record: 100,
                sequence: 3,
                is_dir: false,
                attributes: 0x20,
                modified: 42,
                size: 5,
                allocated: 0
            }]
        );
        assert_eq!(b.links.len(), 1, "the DOS alias is not a link");
        assert_eq!((b.links[0].parent, b.links[0].parent_sequence), (50, 7));
        assert_eq!(b.names, b"readme first.txt");
    }

    #[test]
    fn allocation_counts_only_real_clusters_of_all_streams() {
        let b = parse(
            record(
                1,
                1,
                0,
                &[
                    file_name(PARENT, 1, "sparse"),
                    // 2 clusters, a hole of 100, 3 clusters
                    non_resident(ATTR_DATA, false, 0, 420_000, &[0x11, 2, 10, 0x01, 100, 0x11, 3, 20, 0]),
                    non_resident(ATTR_DATA, true, 0, 4096, &[0x11, 1, 90, 0]),
                ],
            ),
            100,
        );
        assert_eq!((b.files[0].size, b.files[0].allocated), (420_000, 6 * 4096));
        assert_eq!(b.stats.damaged, 0);
    }

    #[test]
    fn online_only_files_are_marked() {
        let empty = non_resident(ATTR_DATA, false, 0, 420_000, &[0x01, 103, 0]);
        let present = non_resident(ATTR_DATA, false, 0, 420_000, &[0x11, 103, 10, 0]);
        let online = |tag: u32, data: &[u8]| {
            let attributes = [
                file_name(PARENT, 1, "x"),
                data.to_vec(),
                resident(ATTR_REPARSE_POINT, 0, &tag.to_le_bytes()),
            ];
            let b = parse(record(1, 1, 0, &attributes), 100);
            b.files[0].attributes & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS != 0
        };
        // OneDrive uses several of the cloud tags. The last one marks files compressed with "compact".
        assert!(online(0x9000_001A, &empty) && online(0x9000_701A, &empty));
        assert!(!online(0x9000_601A, &present), "the contents are on this disk as well");
        assert!(!online(0x8000_0017, &empty));
    }

    #[test]
    fn hard_links_and_directories() {
        let b = parse(record(3, 1, 0, &[file_name(PARENT, 1, "a"), file_name(PARENT + 1, 0, "b")]), 100);
        assert!(b.files[0].is_dir);
        assert_eq!(b.files[0].attributes, FILE_ATTRIBUTE_DIRECTORY);
        assert_eq!(b.links.iter().map(|l| l.parent).collect::<Vec<_>>(), [50, 51]);
    }

    #[test]
    fn extension_records_refer_to_their_base() {
        let base = (9 << 48) | 77;
        let b = parse(
            record(
                1,
                1,
                base,
                &[
                    file_name(PARENT, 1, "extra link"),
                    non_resident(ATTR_DATA, false, 500, 0, &[0x11, 4, 10, 0]),
                ],
            ),
            100,
        );
        assert!(b.files.is_empty());
        assert_eq!(b.parts, [Part { base: 77, base_sequence: 9, size: None, allocated: 4 * 4096 }]);
        assert_eq!(b.links[0].record, 77);
    }

    #[test]
    fn free_torn_and_damaged_records_are_counted() {
        let ok = record(1, 1, 0, &[file_name(PARENT, 1, "x")]);
        assert_eq!(parse(vec![0; 1024], 1).stats.free, 1);
        assert_eq!(parse(record(0, 1, 0, &[]), 1).stats.free, 1);
        let mut torn = ok.clone();
        torn[1022] ^= 1;
        let b = parse(torn, 1);
        assert_eq!((b.stats.torn, &b.torn[..]), (1, &[1][..]));
        // A run past the end of the volume must not be believed.
        let b =
            parse(record(1, 1, 0, &[non_resident(ATTR_DATA, false, 0, 1, &[0x14, 0, 0, 0, 0x7F, 1, 0])]), 1);
        assert_eq!((b.stats.damaged, b.files[0].allocated), (1, 0));
    }

    /// Flips random bytes in valid records. Debug builds also trap overflow.
    #[test]
    fn mutated_records_never_panic() {
        let seed = record(
            1,
            1,
            0,
            &[
                standard_info(42, 0x20),
                file_name(PARENT, 1, "some file name.bin"),
                non_resident(ATTR_DATA, false, 0, 420_000, &[0x11, 2, 10, 0x01, 100, 0x11, 3, 20, 0]),
                resident(ATTR_DATA, 4, b"stream"),
            ],
        );
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..200_000 {
            let mut r = seed.clone();
            for _ in 0..1 + next() % 6 {
                // Stay clear of the fixup check bytes, so mutations reach the attribute parser.
                let at = 4 + (next() % 500) as usize;
                r[at] = next() as u8;
            }
            parse(r, 100);
        }
    }
}
