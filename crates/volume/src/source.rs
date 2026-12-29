use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// Unbuffered reads need offsets, lengths and memory aligned to the sector
/// size. 4096 covers every disk in use.
pub const ALIGN: usize = 4096;

/// A live volume (`\\.\C:`) or a file holding a flat NTFS image.
#[derive(Debug, Clone)]
pub struct Source {
    path: PathBuf,
    live: bool,
}

impl Source {
    /// Accepts a drive letter (`C`, `C:` or `C:\`) or the path of an image file.
    pub fn new(target: &str) -> Self {
        let t = target.trim_end_matches(['\\', '/']);
        let letter = t.strip_suffix(':').unwrap_or(t);
        if cfg!(windows) && letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphabetic() {
            let path = format!(r"\\.\{}:", letter.to_ascii_uppercase());
            return Self { path: path.into(), live: true };
        }
        Self { path: target.into(), live: false }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_live(&self) -> bool {
        self.live
    }

    /// Opens an independent handle. Windows runs reads on one synchronous
    /// handle one at a time, so parallel readers each need their own.
    pub fn open(&self) -> io::Result<Reader> {
        let mut options = OpenOptions::new();
        options.read(true);
        // Bypasses the file cache: it would only cost a copy, and evict useful data.
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x2000_0000);
        Ok(Reader { file: options.open(&self.path)? })
    }
}

#[derive(Debug)]
pub struct Reader {
    file: File,
}

impl Reader {
    /// Fills `buf` from `offset`. Both, and the buffer's address, must be multiples of [`ALIGN`]
    /// (or of the sector size, if that is known to be smaller).
    pub fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
        while !buf.is_empty() {
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_read(&self.file, buf, offset);
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::read_at(&self.file, buf, offset);
            match n {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    buf = &mut buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Reads any byte range, widening it to aligned boundaries. For small, one-off reads.
    pub fn read_range(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let start = offset - offset % ALIGN as u64;
        let skip = (offset - start) as usize;
        let mut buf = AlignedBuf::new((skip + len).next_multiple_of(ALIGN));
        self.read_exact_at(buf.as_mut(), start)?;
        Ok(buf.as_mut()[skip..skip + len].to_vec())
    }

    #[cfg(windows)]
    pub fn file(&self) -> &File {
        &self.file
    }
}

/// A byte buffer whose start is aligned to [`ALIGN`].
#[derive(Debug)]
pub struct AlignedBuf {
    data: Vec<u8>,
    start: usize,
    len: usize,
}

impl AlignedBuf {
    pub fn new(len: usize) -> Self {
        let data = vec![0u8; len + ALIGN];
        let start = data.as_ptr().align_offset(ALIGN);
        Self { data, start, len }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn as_mut(&mut self) -> &mut [u8] {
        &mut self.data[self.start..self.start + self.len]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_are_aligned() {
        for len in [0, 1, 4096, 1 << 20] {
            let mut b = AlignedBuf::new(len);
            assert_eq!(b.as_mut().len(), len);
            assert_eq!(b.as_mut().as_ptr() as usize % ALIGN, 0);
        }
    }

    #[test]
    #[cfg(windows)]
    fn drive_letters() {
        for t in ["c", "C:", r"C:\"] {
            assert_eq!(Source::new(t).path(), Path::new(r"\\.\C:"));
        }
        assert!(!Source::new(r"C:\disk.img").is_live());
    }
}
