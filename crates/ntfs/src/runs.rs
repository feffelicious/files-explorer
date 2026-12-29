/// A stretch of clusters. `lcn` is `None` for a hole (sparse or compressed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub lcn: Option<u64>,
    pub clusters: u64,
}

/// Decodes a mapping-pairs array. Stops at the terminator; yields one `Err`
/// and then stops if the data is malformed.
pub struct Runs<'a> {
    data: &'a [u8],
    lcn: i64,
    done: bool,
}

impl<'a> Runs<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, lcn: 0, done: false }
    }

    #[inline]
    fn step(&mut self) -> Result<Option<Run>, ()> {
        let (&head, rest) = self.data.split_first().ok_or(())?;
        if head == 0 {
            return Ok(None);
        }
        let len_size = usize::from(head & 0x0F);
        let off_size = usize::from(head >> 4);
        if len_size == 0 || len_size > 8 || off_size > 8 || rest.len() < len_size + off_size {
            return Err(());
        }
        let (len_bytes, rest) = rest.split_at(len_size);
        let (off_bytes, rest) = rest.split_at(off_size);
        self.data = rest;

        let clusters = signed(len_bytes);
        if clusters <= 0 {
            return Err(());
        }
        let lcn = if off_size == 0 {
            None
        } else {
            self.lcn = self.lcn.checked_add(signed(off_bytes)).filter(|l| *l >= 0).ok_or(())?;
            Some(self.lcn as u64)
        };
        Ok(Some(Run { lcn, clusters: clusters as u64 }))
    }
}

impl Iterator for Runs<'_> {
    type Item = Result<Run, ()>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.step() {
            Ok(Some(run)) => Some(Ok(run)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(()) => {
                self.done = true;
                Some(Err(()))
            }
        }
    }
}

/// Little-endian two's complement integer of 1 to 8 bytes.
#[inline]
fn signed(b: &[u8]) -> i64 {
    let mut raw = [0u8; 8];
    raw[..b.len()].copy_from_slice(b);
    let shift = 64 - 8 * b.len() as u32;
    (i64::from_le_bytes(raw) << shift) >> shift
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_relative_offsets_and_holes() {
        // 0x18 clusters at 0x5634, hole of 5, then 0x10 clusters 0x34 before the first
        let data = [0x21, 0x18, 0x34, 0x56, 0x01, 0x05, 0x11, 0x10, 0xCC, 0x00, 0xFF];
        let runs: Vec<_> = Runs::new(&data).map(Result::unwrap).collect();
        assert_eq!(
            runs,
            [
                Run { lcn: Some(0x5634), clusters: 0x18 },
                Run { lcn: None, clusters: 5 },
                Run { lcn: Some(0x5600), clusters: 0x10 },
            ]
        );
    }

    #[test]
    fn malformed_input_yields_one_error() {
        for data in
            [&[][..], &[0x21, 0x18], &[0x10, 0x05], &[0x99; 20], &[0x11, 0x80, 0x01], &[0x11, 0x01, 0xFF]]
        {
            let out: Vec<_> = Runs::new(data).collect();
            assert_eq!(out, [Err(())], "{data:02x?}");
        }
    }
}
