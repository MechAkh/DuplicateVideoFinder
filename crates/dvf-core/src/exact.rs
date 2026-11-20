//! Exact copies: the quick and the full BLAKE3 (spec §6.2).

use std::collections::HashMap;
use std::fs::File;
use std::hash::Hash;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use dvf_model::CancelToken;

/// The size of each of the three quick-hash chunks.
pub const QUICK_CHUNK: u64 = 64 * 1024;
/// The read size of the full hash.
pub const FULL_READ: usize = 1024 * 1024;

pub type Hash32 = [u8; 32];

/// BLAKE3 over the size (u64 LE), then the first, the middle and the last 64 KiB, or the whole
/// file when it is at most 3 × 64 KiB. Returns the hash and the bytes read.
pub fn quick_hash(path: &Path, size: u64) -> io::Result<(Hash32, u64)> {
    let mut f = File::open(path)?;
    let mut h = blake3::Hasher::new();
    h.update(&size.to_le_bytes());
    let mut buf = vec![0u8; QUICK_CHUNK as usize];
    let mut read = 0u64;
    if size <= 3 * QUICK_CHUNK {
        let mut all = Vec::with_capacity(size as usize);
        f.read_to_end(&mut all)?;
        read += all.len() as u64;
        h.update(&all);
    } else {
        for off in [0, size / 2 - QUICK_CHUNK / 2, size - QUICK_CHUNK] {
            f.seek(SeekFrom::Start(off))?;
            f.read_exact(&mut buf)?;
            read += QUICK_CHUNK;
            h.update(&buf);
        }
    }
    Ok((*h.finalize().as_bytes(), read))
}

/// BLAKE3 of the whole file, streamed in 1 MiB reads. `on_bytes` gets each read size.
/// A cancel between reads gives `ErrorKind::Interrupted`.
pub fn full_hash(
    path: &Path,
    cancel: &CancelToken,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<Hash32> {
    let mut f = File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; FULL_READ];
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        h.update(&buf[..n]);
        on_bytes(n as u64);
    }
    Ok(*h.finalize().as_bytes())
}

/// The indices that share a key with at least one other index, as groups in first-seen order.
pub fn colliding<K: Hash + Eq + Clone>(keys: &[(usize, K)]) -> Vec<Vec<usize>> {
    let mut order: Vec<K> = Vec::new();
    let mut map: HashMap<K, Vec<usize>> = HashMap::new();
    for (i, k) in keys {
        map.entry(k.clone())
            .or_insert_with(|| {
                order.push(k.clone());
                Vec::new()
            })
            .push(*i);
    }
    order
        .into_iter()
        .filter_map(|k| map.remove(&k))
        .filter(|v| v.len() >= 2)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn quick_hash_covers_size_and_three_chunks() {
        let tmp = TempDir::new("quick");
        let n = 5 * QUICK_CHUNK as usize;
        let base: Vec<u8> = (0..n).map(|i| (i * 31 % 251) as u8).collect();
        let a = tmp.path().join("a.bin");
        std::fs::write(&a, &base).unwrap();
        let (ha, read) = quick_hash(&a, n as u64).unwrap();
        assert_eq!(read, 3 * QUICK_CHUNK);

        // A change outside the three chunks keeps the quick hash, but not the full hash.
        let mut other = base.clone();
        other[QUICK_CHUNK as usize + 10] ^= 1;
        let b = tmp.path().join("b.bin");
        std::fs::write(&b, &other).unwrap();
        assert_eq!(quick_hash(&b, n as u64).unwrap().0, ha);
        let c = CancelToken::new();
        assert_ne!(
            full_hash(&a, &c, &mut |_| {}).unwrap(),
            full_hash(&b, &c, &mut |_| {}).unwrap()
        );

        // A change in the middle chunk changes it.
        let mut mid = base.clone();
        mid[n / 2] ^= 1;
        std::fs::write(&b, &mid).unwrap();
        assert_ne!(quick_hash(&b, n as u64).unwrap().0, ha);

        // A small file is hashed whole.
        std::fs::write(&b, b"abc").unwrap();
        assert_eq!(quick_hash(&b, 3).unwrap().1, 3);
    }

    #[test]
    fn full_hash_is_blake3_of_the_content() {
        let tmp = TempDir::new("full");
        let data: Vec<u8> = (0..3 * FULL_READ + 17).map(|i| (i % 253) as u8).collect();
        let a = tmp.path().join("a.bin");
        std::fs::write(&a, &data).unwrap();
        let mut total = 0;
        let h = full_hash(&a, &CancelToken::new(), &mut |n| total += n).unwrap();
        assert_eq!(h, *blake3::hash(&data).as_bytes());
        assert_eq!(total, data.len() as u64);

        let c = CancelToken::new();
        c.cancel();
        assert_eq!(
            full_hash(&a, &c, &mut |_| {}).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn colliding_keeps_only_shared_keys() {
        let keys = [(0, 5), (1, 7), (2, 5), (3, 9), (4, 7), (5, 5)];
        assert_eq!(colliding(&keys), vec![vec![0, 2, 5], vec![1, 4]]);
    }
}
