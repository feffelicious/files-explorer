use crate::bytes::{u16_at, u64_at};
use std::fmt;

/// Volume layout, read from the boot sector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub sector_size: u32,
    pub cluster_size: u32,
    pub record_size: u32,
    pub total_clusters: u64,
    pub mft_lcn: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootError {
    NotNtfs,
    Invalid(&'static str),
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootError::NotNtfs => write!(f, "not an NTFS volume"),
            BootError::Invalid(what) => write!(f, "invalid NTFS boot sector: {what}"),
        }
    }
}

impl std::error::Error for BootError {}

impl Geometry {
    pub fn parse(boot: &[u8]) -> Result<Self, BootError> {
        use BootError::{Invalid, NotNtfs};
        if boot.len() < 512 || boot[3..11] != *b"NTFS    " {
            return Err(NotNtfs);
        }
        let sector_size = u32::from(u16_at(boot, 0x0B).ok_or(NotNtfs)?);
        if !sector_size.is_power_of_two() || !(256..=4096).contains(&sector_size) {
            return Err(Invalid("sector size"));
        }
        // Values above 0x80 are a negative power of two, used for clusters over 64 KB.
        let sectors_per_cluster = match boot[0x0D] {
            n @ 1..=0x80 if n.is_power_of_two() => u32::from(n),
            n @ 0xF4..=0xFF => 1u32 << (256 - u32::from(n)),
            _ => return Err(Invalid("sectors per cluster")),
        };
        let cluster_size = sector_size
            .checked_mul(sectors_per_cluster)
            .filter(|c| (512..=2 * 1024 * 1024).contains(c))
            .ok_or(Invalid("cluster size"))?;
        let record_size = match boot[0x40] as i8 {
            n @ 1..=127 => cluster_size.checked_mul(n as u32),
            n @ -16..=-9 => Some(1u32 << -i32::from(n)),
            _ => None,
        }
        .filter(|r| r.is_power_of_two() && (512..=65536).contains(r))
        .ok_or(Invalid("file record size"))?;

        let total_sectors = u64_at(boot, 0x28).ok_or(NotNtfs)?;
        let total_clusters = total_sectors / u64::from(sectors_per_cluster);
        let mft_lcn = u64_at(boot, 0x30).ok_or(NotNtfs)?;
        if mft_lcn == 0 || mft_lcn >= total_clusters {
            return Err(Invalid("MFT location"));
        }
        if total_clusters.checked_mul(u64::from(cluster_size)).is_none() {
            return Err(Invalid("volume size"));
        }
        Ok(Self { sector_size, cluster_size, record_size, total_clusters, mft_lcn })
    }

    pub fn volume_bytes(&self) -> u64 {
        self.total_clusters * u64::from(self.cluster_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boot(sector: u16, spc: u8, record: i8) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"NTFS    ");
        b[0x0B..0x0D].copy_from_slice(&sector.to_le_bytes());
        b[0x0D] = spc;
        b[0x28..0x30].copy_from_slice(&1_000_000u64.to_le_bytes());
        b[0x30..0x38].copy_from_slice(&4u64.to_le_bytes());
        b[0x40] = record as u8;
        b
    }

    #[test]
    fn common_layouts() {
        let g = Geometry::parse(&boot(512, 8, -10)).unwrap();
        assert_eq!((g.cluster_size, g.record_size, g.total_clusters), (4096, 1024, 125_000));
        // 4K native disk
        let g = Geometry::parse(&boot(4096, 1, 1)).unwrap();
        assert_eq!((g.cluster_size, g.record_size), (4096, 4096));
        // 128 KB clusters are stored as a negative power of two
        let g = Geometry::parse(&boot(512, 0xF8, -10)).unwrap();
        assert_eq!(g.cluster_size, 128 * 1024);
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(Geometry::parse(&[0; 512]), Err(BootError::NotNtfs));
        assert_eq!(Geometry::parse(&[]), Err(BootError::NotNtfs));
        assert!(Geometry::parse(&boot(513, 8, -10)).is_err());
        assert!(Geometry::parse(&boot(512, 3, -10)).is_err());
        assert!(Geometry::parse(&boot(512, 8, 0)).is_err());
    }
}
