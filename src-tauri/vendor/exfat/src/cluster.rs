use crate::disk::DiskPartition;
use crate::fat::Fat;
use crate::param::Params;
use alloc::sync::Arc;
use std::cmp::min;
use thiserror::Error;

/// Struct to read all data in a cluster chain.
///
/// The chain is checked when the reader is created and followed as the data is
/// read, so a file that is only listed keeps no list of its clusters.
pub struct ClustersReader<D, P> {
    disk: D,
    params: P,
    /// Links the clusters, which are adjacent without it.
    fat: Option<Arc<Fat>>,
    first_cluster: usize,
    /// The cluster that holds `offset`.
    cluster: usize,
    data_length: u64,
    offset: u64,
}

impl<D, P: AsRef<Params>> ClustersReader<D, P> {
    pub fn new(
        disk: D,
        params: P,
        fat: &Arc<Fat>,
        first_cluster: usize,
        data_length: Option<u64>,
        no_fat_chain: Option<bool>,
    ) -> Result<Self, NewError> {
        if first_cluster < 2 {
            return Err(NewError::InvalidFirstCluster);
        }

        // Check cluster chain.
        let cluster_size = params.as_ref().cluster_size();
        let (fat, data_length) = if no_fat_chain.unwrap_or(false) {
            // If the NoFatChain bit is 1 then DataLength must not be zero.
            let data_length = match data_length {
                Some(v) if v > 0 => v,
                _ => return Err(NewError::InvalidDataLength),
            };

            // FIXME: Use div_ceil once https://github.com/rust-lang/rust/issues/88581 stabilized.
            let count = data_length.div_ceil(cluster_size);
            if count > params.as_ref().cluster_count as u64
                || first_cluster as u64 + count > params.as_ref().cluster_count as u64 + 2
            {
                return Err(NewError::InvalidClusterChain);
            }

            (None, data_length)
        } else {
            let available = cluster_size * fat.chain_length(first_cluster)? as u64;
            let data_length = data_length.unwrap_or(available);

            if data_length > available {
                return Err(NewError::InvalidDataLength);
            }

            (Some(fat.clone()), data_length)
        };

        Ok(Self {
            disk,
            params,
            fat,
            first_cluster,
            cluster: first_cluster,
            data_length,
            offset: 0,
        })
    }

    /// The clusters of the data as partition offset and length.
    pub fn extents(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        let cluster_size = self.params.as_ref().cluster_size();
        let mut cluster = self.first_cluster;
        (0..self.data_length)
            .step_by(cluster_size as usize)
            .map(move |position| {
                let offset = self.params.as_ref().cluster_offset(cluster).unwrap_or(0);
                cluster = self.next(cluster);
                (offset, min(cluster_size, self.data_length - position))
            })
    }

    /// The cluster behind `cluster`, 0 behind the end of a chain in the FAT.
    fn next(&self, cluster: usize) -> usize {
        match &self.fat {
            Some(fat) => fat.next(cluster).ok().flatten().unwrap_or(0),
            None => cluster + 1,
        }
    }

    pub fn physical_offset(&self) -> Option<u64> {
        self.params
            .as_ref()
            .cluster_offset(self.cluster)
            .map(|base| base + self.offset % self.params.as_ref().cluster_size())
    }

    pub fn cluster(&self) -> usize {
        self.cluster
    }
}

impl<D, P: AsRef<Params>> ClustersReader<D, P> {
    pub fn data_length(&self) -> u64 {
        self.data_length
    }

    pub fn seek(&mut self, off: u64) -> bool {
        if off > self.data_length {
            return false;
        }

        // Follow the chain from here, or from its start to go back.
        let cluster_size = self.params.as_ref().cluster_size();
        let target = off / cluster_size;
        let mut index = self.offset / cluster_size;

        if target < index {
            self.cluster = self.first_cluster;
            index = 0;
        }

        for _ in index..target {
            self.cluster = self.next(self.cluster);
        }

        self.offset = off;
        true
    }

    pub fn rewind(&mut self) {
        self.seek(0);
    }

    pub fn stream_position(&self) -> u64 {
        self.offset
    }
}

impl<D: DiskPartition, P: AsRef<Params>> ClustersReader<D, P> {
    pub fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::io::{Error, ErrorKind};

        // Check if the actual read is required.
        if buf.is_empty() || self.offset == self.data_length {
            return Ok(0);
        }

        // Get remaining data in the current cluster.
        let params = self.params.as_ref();
        let cluster_size = params.cluster_size();
        let cluster_remaining = cluster_size - self.offset % cluster_size;
        let remaining = min(cluster_remaining, self.data_length - self.offset);

        // Get the offset in the partition.
        let cluster = self.cluster;
        let offset = match params.cluster_offset(cluster) {
            Some(v) => v + self.offset % cluster_size,
            None => {
                return Err(Error::new(
                    ErrorKind::Other,
                    format!("cluster #{cluster} is not available"),
                ));
            }
        };

        // Read image.
        let amount = min(buf.len(), remaining as usize);

        if let Err(e) = self.disk.read_exact(offset, &mut buf[..amount]) {
            return Err(Error::new(ErrorKind::Other, Box::new(e)));
        }

        self.seek(self.offset + amount as u64);

        Ok(amount)
    }

    pub fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<(), std::io::Error> {
        while !buf.is_empty() {
            let n = self.read(buf)?;

            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }

            buf = &mut buf[n..];
        }

        Ok(())
    }
}

/// Represents an error for [`new()`][ClustersReader::new()].
#[derive(Debug, Error)]
pub enum NewError {
    #[error("invalid, out-of-bounds or cyclic cluster chain")]
    InvalidClusterChain,
    #[error("first cluster is not valid")]
    InvalidFirstCluster,

    #[error("data length is not valid")]
    InvalidDataLength,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) struct Disk(pub(crate) Vec<u8>);

    impl DiskPartition for Disk {
        type Err = std::io::Error;

        fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize, Self::Err> {
            let available = self.0.get(offset as usize..).unwrap_or_default();
            let amount = min(available.len(), buf.len());
            buf[..amount].copy_from_slice(&available[..amount]);
            Ok(amount)
        }
    }

    /// 16 clusters of 8 bytes, each filled with its number, behind a FAT that
    /// links 5 → 8 → 6 and then what `links` says.
    fn volume(links: &[(usize, u32)]) -> (Disk, Arc<Params>, Arc<Fat>) {
        let params = Params {
            fat_offset: 0,
            fat_length: 9,
            cluster_heap_offset: 9,
            cluster_count: 16,
            first_cluster_of_root_directory: 2,
            volume_flags: 0.into(),
            bytes_per_sector: 8,
            sectors_per_cluster: 1,
            number_of_fats: 1,
        };
        let mut disk = vec![0; 72];
        for (cluster, next) in [(5, 8), (8, 6), (6, 0xffffffff)].iter().chain(links) {
            disk[cluster * 4..cluster * 4 + 4].copy_from_slice(&u32::to_le_bytes(*next));
        }
        disk.extend((2..18).flat_map(|cluster| [cluster; 8]));
        let disk = Disk(disk);
        let fat = Fat::load(&params, &disk, 0).unwrap();
        (disk, Arc::new(params), Arc::new(fat))
    }

    #[test]
    fn reads_and_seeks_follow_the_chain() {
        let (disk, params, fat) = volume(&[]);
        for (no_fat_chain, clusters) in [(false, [5, 8, 6]), (true, [5, 6, 7])] {
            let mut reader =
                ClustersReader::new(&disk, &params, &fat, 5, Some(20), Some(no_fat_chain)).unwrap();
            let expected: Vec<u8> = clusters.into_iter().flat_map(|c| [c; 8]).take(20).collect();
            let extents: Vec<_> = clusters
                .into_iter()
                .zip([8, 8, 4])
                .map(|(cluster, length)| (params.cluster_offset(cluster.into()).unwrap(), length))
                .collect();
            assert_eq!(reader.extents().collect::<Vec<_>>(), extents);
            for start in [0, 17, 7, 16, 3, 20] {
                assert!(reader.seek(start));
                let mut bytes = vec![0; 20 - start as usize];
                reader.read_exact(&mut bytes).unwrap();
                assert_eq!(bytes, expected[start as usize..]);
                assert_eq!(reader.read(&mut [0]).unwrap(), 0);
            }
            assert!(!reader.seek(21));
        }
    }

    #[test]
    fn broken_chains_are_refused() {
        let open = |links: &[_], length| {
            let (disk, params, fat) = volume(links);
            ClustersReader::new(disk, params, &fat, 5, Some(length), None).map(drop)
        };
        assert!(open(&[], 24).is_ok());
        assert!(matches!(open(&[], 25), Err(NewError::InvalidDataLength)));
        // A cycle, free, reserved, bad and missing clusters, whatever the length.
        for next in [5, 6, 0, 1, 0xfffffff7, 18] {
            let refused = open(&[(6, next)], 1);
            assert!(matches!(refused, Err(NewError::InvalidClusterChain)));
        }
    }
}
