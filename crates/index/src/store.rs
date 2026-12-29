//! Keeps a tree in a file, to have it back at once the next time.
//!
//! A file starts with a note, which can be read without the rest. The arrays of
//! the tree follow in blocks. Each is compressed and has a checksum of its own,
//! so that all cores can work on them.

use crate::{Lost, NONE, Totals, Tree, zeros};
use bytemuck::{Pod, cast_slice, cast_slice_mut};
use fx_ntfs::Stats;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::sync_channel;
use std::sync::{Mutex, PoisonError};

/// The last byte is the version. It has to change with everything that is
/// written here, and with what the numbers in a tree mean.
const MAGIC: [u8; 8] = *b"fxindex\x01";
/// Bytes before the first block, and in each block. The note has to fit in the first.
const HEAD: usize = 4096;
const BLOCK: usize = 1 << 20;

/// Where a block is in the file.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Pod, bytemuck::Zeroable)]
struct Place {
    offset: u64,
    checksum: u64,
    len: u64,
}

/// What stands before the note. The checksum is of all the rest of the head.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, bytemuck::Zeroable)]
struct Start {
    magic: [u8; 8],
    checksum: u64,
    note: u64,
    /// Where the blocks are is a block as well.
    places: Place,
    counts: [u64; COUNTS],
}
const COUNTS: usize = 17;

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the stored index is damaged, or from another version")
}

/// Not for protection from anyone, only from accidents.
fn checksum(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut lanes = [K, !K, K << 1, K >> 1];
    let mut step = |chunk: &[u8; 32]| {
        for (lane, word) in lanes.iter_mut().zip(chunk.as_chunks::<8>().0) {
            *lane = (*lane ^ u64::from_le_bytes(*word)).wrapping_mul(K).rotate_left(29);
        }
    };
    let (chunks, rest) = bytes.as_chunks::<32>();
    chunks.iter().for_each(&mut step);
    let mut last = [0; 32];
    last[..rest.len()].copy_from_slice(rest);
    step(&last);
    lanes.iter().fold(bytes.len() as u64, |sum, lane| (sum ^ lane).wrapping_mul(K).rotate_left(31))
}

/// Puts the first bytes of all numbers together, then the second ones and so
/// on. Most of them are the same, which makes them small.
fn shuffle(from: &[u8], to: &mut [u8], width: usize) {
    fn all<const W: usize>(from: &[u8], to: &mut [u8]) {
        let numbers = from.as_chunks::<W>().0;
        for (j, plane) in to.chunks_mut(numbers.len().max(1)).enumerate() {
            plane.iter_mut().zip(numbers).for_each(|(b, number)| *b = number[j]);
        }
    }
    match width {
        2 => all::<2>(from, to),
        4 => all::<4>(from, to),
        8 => all::<8>(from, to),
        _ => to.copy_from_slice(from),
    }
}

fn unshuffle(from: &[u8], to: &mut [u8], width: usize) {
    fn all<const W: usize>(from: &[u8], to: &mut [u8]) {
        let numbers = to.as_chunks_mut::<W>().0;
        let planes: [&[u8]; W] = std::array::from_fn(|j| &from[j * numbers.len()..][..numbers.len()]);
        for (i, number) in numbers.iter_mut().enumerate() {
            *number = std::array::from_fn(|j| planes[j][i]);
        }
    }
    match width {
        2 => all::<2>(from, to),
        4 => all::<4>(from, to),
        8 => all::<8>(from, to),
        _ => to.copy_from_slice(from),
    }
}

fn pack(raw: &[u8], width: usize) -> Vec<u8> {
    let mut shuffled = vec![0; raw.len()];
    shuffle(raw, &mut shuffled, width);
    lz4_flex::block::compress(&shuffled)
}

fn unpack(packed: &[u8], raw: &mut [u8], width: usize, shuffled: &mut Vec<u8>) -> io::Result<()> {
    shuffled.resize(raw.len(), 0);
    let len = lz4_flex::block::decompress_into(packed, shuffled).map_err(|_| damaged())?;
    if len != raw.len() {
        return Err(damaged());
    }
    unshuffle(shuffled, raw, width);
    Ok(())
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, usize::from).min(16)
}

/// The arrays of a tree, in the order they have in the file.
macro_rules! arrays {
    ($do:ident) => {
        $do!(parent first_child next_sibling name_offset name_len record sequence attributes
             modified size allocated files names unreadable)
    };
}

/// Blocks of an array, and how wide the numbers in it are.
fn blocks<T: Pod>(array: &[T]) -> impl Iterator<Item = (&[u8], usize)> {
    cast_slice(array).chunks(BLOCK).map(|b| (b, size_of::<T>()))
}

fn blocks_mut<T: Pod>(array: &mut [T]) -> impl Iterator<Item = (&mut [u8], usize)> {
    cast_slice_mut(array).chunks_mut(BLOCK).map(|b| (b, size_of::<T>()))
}

/// Writes a tree. A file that is there already stays as it is until the new one
/// is complete.
pub fn save(path: &Path, note: &[u8], tree: &Tree) -> io::Result<()> {
    let new = path.with_extension(format!("{}.new", std::process::id()));
    let result = write(&new, note, tree).and_then(|()| std::fs::rename(&new, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn write(path: &Path, note: &[u8], tree: &Tree) -> io::Result<()> {
    if size_of::<Start>() + note.len() > HEAD {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let lost: Vec<u32> = tree.lost.iter().flat_map(|l| [l.node, l.folder, l.sequence.into()]).collect();
    let mut all = Vec::new();
    macro_rules! add {
        ($($array:ident)*) => { $(all.extend(blocks(&tree.$array));)* };
    }
    arrays!(add);
    all.extend(blocks(&lost));

    let mut file = File::create(path)?;
    file.write_all(&[0; HEAD])?;
    let mut places = vec![Place::default(); all.len()];
    let mut offset = HEAD as u64;
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        let (send, packed) = sync_channel::<(usize, u64, Vec<u8>)>(threads());
        for _ in 0..threads() {
            let (send, next, all) = (send.clone(), &next, &all);
            s.spawn(move || {
                while let Some((i, &(raw, width))) =
                    Some(next.fetch_add(1, Relaxed)).and_then(|i| Some((i, all.get(i)?)))
                {
                    let packed = pack(raw, width);
                    if send.send((i, checksum(&packed), packed)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(send);
        for (i, checksum, packed) in packed {
            file.write_all(&packed)?;
            places[i] = Place { offset, checksum, len: packed.len() as u64 };
            offset += packed.len() as u64;
        }
        io::Result::Ok(())
    })?;
    let table: &[u8] = cast_slice(&places);
    file.write_all(table)?;
    let t = &tree.totals;
    let mut start = Start {
        magic: MAGIC,
        checksum: 0,
        note: note.len() as u64,
        places: Place { offset, checksum: checksum(table), len: table.len() as u64 },
        counts: [
            tree.len() as u64,
            tree.names.len() as u64,
            tree.unreadable.len() as u64,
            tree.lost.len() as u64,
            tree.root.into(),
            tree.dead.into(),
            t.files,
            t.folders,
            t.extra_links,
            t.allocated,
            t.unplaced,
            t.unplaced_allocated,
            t.stats.seen,
            t.stats.free,
            t.stats.torn,
            t.stats.damaged,
            BLOCK as u64,
        ],
    };
    start.checksum = head_checksum(&start, note);
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytemuck::bytes_of(&start))?;
    file.write_all(note)?;
    file.sync_all()
}

fn head_checksum(start: &Start, note: &[u8]) -> u64 {
    let start = Start { checksum: 0, ..*start };
    checksum(bytemuck::bytes_of(&start)) ^ checksum(note).rotate_left(1)
}

fn head(file: &mut File) -> io::Result<(Start, Vec<u8>)> {
    let mut head = vec![0; HEAD];
    file.read_exact(&mut head).map_err(|_| damaged())?;
    let (start, rest) = head.split_at(size_of::<Start>());
    let start: Start = bytemuck::pod_read_unaligned(start);
    let note = usize::try_from(start.note).ok().and_then(|len| rest.get(..len)).ok_or_else(damaged)?;
    if start.magic != MAGIC || start.checksum != head_checksum(&start, note) {
        return Err(damaged());
    }
    Ok((start, note.to_vec()))
}

/// Only the note, which is quick.
pub fn note(path: &Path) -> io::Result<Vec<u8>> {
    Ok(head(&mut File::open(path)?)?.1)
}

/// Reads the tree and its note.
pub fn load(path: &Path) -> io::Result<(Tree, Vec<u8>)> {
    let mut file = File::open(path)?;
    let (start, note) = head(&mut file)?;
    // The checksum was right, so the rest is as it was written.
    let c = &start.counts;
    let counts: [usize; 4] = std::array::from_fn(|i| c[i] as usize);
    let [nodes, names, unreadable, lost] = counts;
    let mut lost = vec![0u32; lost * 3];
    let mut tree = Tree {
        gone: Default::default(),
        parent: zeros(nodes),
        first_child: zeros(nodes),
        next_sibling: zeros(nodes),
        name_offset: zeros(nodes),
        name_len: zeros(nodes),
        record: zeros(nodes),
        sequence: zeros(nodes),
        attributes: zeros(nodes),
        modified: zeros(nodes),
        size: zeros(nodes),
        allocated: zeros(nodes),
        files: zeros(nodes),
        names: zeros(names),
        root: u32::try_from(c[4]).unwrap_or(NONE),
        unreadable: vec![0; unreadable],
        lost: Vec::new(),
        dead: c[5] as u32,
        totals: Totals {
            files: c[6],
            folders: c[7],
            extra_links: c[8],
            allocated: c[9],
            unplaced: c[10],
            unplaced_allocated: c[11],
            stats: Stats { seen: c[12], free: c[13], torn: c[14], damaged: c[15] },
        },
    };
    let mut all = Vec::new();
    macro_rules! add {
        ($($array:ident)*) => { $(all.extend(blocks_mut(&mut tree.$array));)* };
    }
    arrays!(add);
    all.extend(blocks_mut(&mut lost));

    let mut places = vec![Place::default(); all.len()];
    let table: &mut [u8] = cast_slice_mut(&mut places);
    if start.places.len != table.len() as u64 {
        return Err(damaged());
    }
    read(&file, table, &start.places)?;
    let jobs = Mutex::new(all.into_iter().zip(&places));
    let work = || {
        let (mut packed, mut shuffled) = (Vec::new(), Vec::new());
        loop {
            let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some(((raw, width), place)) = job else { return Ok(()) };
            // Never longer than this, whatever is in it.
            if place.len > lz4_flex::block::get_maximum_output_size(BLOCK) as u64 {
                return Err(damaged());
            }
            packed.resize(place.len as usize, 0);
            read(&file, &mut packed, place)?;
            unpack(&packed, raw, width, &mut shuffled)?;
        }
    };
    std::thread::scope(|s| {
        let all: Vec<_> = (0..threads()).map(|_| s.spawn(work)).collect();
        all.into_iter().try_for_each(|t| t.join().unwrap_or_else(|_| Err(damaged())))
    })?;
    tree.lost = lost
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[node, folder, sequence]| Lost { node, folder, sequence: sequence as u16 })
        .collect();
    Ok((tree, note))
}

/// Reads a block, and makes sure that it is what was written.
fn read(file: &File, to: &mut [u8], place: &Place) -> io::Result<()> {
    let mut done = 0;
    while done < to.len() {
        let at = place.offset + done as u64;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, &mut to[done..], at)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut to[done..], at)?;
        if n == 0 {
            return Err(damaged());
        }
        done += n;
    }
    if checksum(to) == place.checksum { Ok(()) } else { Err(damaged()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Model;

    #[test]
    fn a_tree_comes_back_as_it_was() {
        let mut model = Model::new(7);
        (0..3000).for_each(|_| model.step());
        let tree = model.tree();
        let path = std::env::temp_dir().join(format!("fx-store-{}.index", std::process::id()));
        save(&path, b"something about it", &tree).unwrap();
        assert_eq!(note(&path).unwrap(), b"something about it");
        assert!(load(&path).unwrap() == (tree, b"something about it".to_vec()));

        // Whatever happens to the file is noticed, if it matters.
        let whole = std::fs::read(&path).unwrap();
        let used = size_of::<Start>() + "something about it".len();
        for at in (0..used).chain((HEAD..whole.len()).step_by(whole.len() / 300)) {
            let mut other = whole.clone();
            other[at] ^= 1 << (at % 8);
            std::fs::write(&path, &other).unwrap();
            assert_eq!(load(&path).unwrap_err().kind(), io::ErrorKind::InvalidData, "{at}");
        }
        for len in [0, 10, HEAD, whole.len() / 2, whole.len() - 1] {
            std::fs::write(&path, &whole[..len]).unwrap();
            assert_eq!(load(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        assert!(save(&path, &[0; HEAD], &Tree::default()).is_err());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(load(&path).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn blocks_of_every_width_come_back() {
        let raw: Vec<u8> = (0..4096u32).map(|i| (i * i / 7) as u8).collect();
        for width in [1, 2, 4, 8] {
            for len in [0, 8, 4096] {
                let mut back = vec![0; len];
                unpack(&pack(&raw[..len], width), &mut back, width, &mut Vec::new()).unwrap();
                assert!(back == raw[..len], "{width}");
            }
        }
    }
}
