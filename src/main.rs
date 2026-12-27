use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Instant;

use primocche_rs::{Aligned, BLOCK, cache, scratch};
mod matrix;
mod profile;
use cache::Cache;

fn pattern(key: u64) -> [u8; BLOCK] {
    let mut data = [0; BLOCK];
    for word in data.as_chunks_mut::<8>().0 {
        word.copy_from_slice(&key.to_le_bytes());
    }
    data
}

fn measure(
    label: &str,
    keys: &[u64],
    mut read: impl FnMut(u64, &mut Aligned<BLOCK>) -> io::Result<bool>,
) -> io::Result<usize> {
    let mut buf = Aligned([0; BLOCK]);
    let mut times = Vec::with_capacity(keys.len());
    let mut hits = 0;
    for &key in keys {
        let start = Instant::now();
        hits += read(key, &mut buf)? as usize;
        times.push(start.elapsed().as_nanos() as u64);
        if buf.0 != pattern(key) {
            return Err(io::Error::other(format!("data mismatch at block {key}")));
        }
    }
    times.sort_unstable();
    let n = times.len();
    let us = |p: usize| times[(n * p).div_ceil(100) - 1] as f64 / 1000.0;
    println!(
        "{label:12} hits={hits:3}/{n} total_ms={:.2} p50_us={:.1} p95_us={:.1} p99_us={:.1}",
        times.iter().sum::<u64>() as f64 / 1e6,
        us(50),
        us(95),
        us(99)
    );
    Ok(hits)
}

fn direct(label: &str, keys: &[u64], source: &File) -> io::Result<usize> {
    measure(label, keys, |k, b| {
        cache::read_block(source, k, b).map(|_| false)
    })
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "profile") {
        let path = args
            .get(1)
            .map(Path::new)
            .unwrap_or(Path::new("target/cache.ini"));
        return profile::run(path);
    }
    if let [mode, source, ssd] = args.as_slice() {
        if mode == "live" {
            return matrix::live(Path::new(source), Path::new(ssd));
        }
        if mode == "matrix" || mode == "matrix-reverse" {
            return matrix::run(Path::new(source), Path::new(ssd), mode == "matrix-reverse");
        }
    }
    let [source_dir, cache_dir] = args.as_slice() else {
        return Err(io::Error::other(
            "usage: primocche-rs profile [ini] | [live|matrix|matrix-reverse] <source-dir> <cache-dir>",
        ));
    };
    let source = scratch(Path::new(source_dir), "source")?;
    let ssd = scratch(Path::new(cache_dir), "cache")?;
    const BLOCKS: u64 = 65536;
    const HOT: usize = 512;
    println!("source={source_dir:?} cache={cache_dir:?} temporary files only, 256 MiB + 2 MiB");
    let mut chunk = Aligned([0; 64 * 1024]);
    for base in (0..BLOCKS).step_by(chunk.0.len() / BLOCK) {
        for (i, block) in chunk.0.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
            block.copy_from_slice(&pattern(base + i as u64));
        }
        cache::write_blocks(&source, base, &chunk.0)?;
    }
    source.sync_all()?;
    let mut cache = Cache::new(source, ssd, HOT)?;
    // Full-period LCG modulo 2^16. Each round uses a fresh, disjoint hot set.
    let mut keys = std::iter::successors(Some(17), |k| Some((25173 * k + 13849) % BLOCKS));
    for round in 1..=4 {
        let hot: Vec<_> = keys.by_ref().take(HOT).collect();
        println!("round={round}");
        direct("direct", &hot, &cache.source)?;
        let cold = measure("cold", &hot, |k, b| cache.read(k, b))?;
        cache.ssd.as_ref().unwrap().sync_all()?;
        let warm = measure("warm", &hot, |k, b| cache.read(k, b))?;
        direct("direct-again", &hot, &cache.source)?;
        if cold != 0 || warm != HOT {
            return Err(io::Error::other(
                "unexpected hit count, check cache storage",
            ));
        }
        let key = hot[0];
        cache.write(key, &Aligned([42; BLOCK]))?;
        let mut buf = Aligned([0; BLOCK]);
        if cache.read(key, &mut buf)? || buf.0 != [42; BLOCK] {
            return Err(io::Error::other("stale read after overwrite"));
        }

        // Include fill cost. Alternate order and avoid priming the other arm.
        for passes in [2, 5] {
            for arm in 0..2 {
                let trace = keys.by_ref().take(HOT).collect::<Vec<_>>().repeat(passes);
                if (round + arm) % 2 == 1 {
                    direct(&format!("{passes}x-direct"), &trace, &cache.source)?;
                } else {
                    let hits =
                        measure(&format!("{passes}x-cache"), &trace, |k, b| cache.read(k, b))?;
                    if hits != HOT * (passes - 1) {
                        return Err(io::Error::other("unexpected hit count on repeated passes"));
                    }
                }
            }
        }
    }
    println!("verified all blocks and overwrite invalidation");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(id: &str) -> io::Result<Cache> {
        let dir = std::env::temp_dir();
        let source = scratch(&dir, &format!("{id}-source"))?;
        let ssd = scratch(&dir, id)?;
        let mut cache = Cache::new(source, ssd, 2)?;
        for key in 0..3 {
            cache.write(key, &Aligned([key as u8; BLOCK]))?;
        }
        Ok(cache)
    }

    #[test]
    fn ram_hits_promotion_and_overwrite() -> io::Result<()> {
        let Cache { source, ssd, .. } = setup("layers")?;
        let mut cache = Cache::layers(source, ssd, BLOCK, BLOCK as u64, (2 * BLOCK) as u64)?;
        use cache::Tier::*;
        let mut buf = Aligned([0; BLOCK]);
        for (key, tier) in [(0, Source), (0, Ram), (1, Source), (0, Ssd), (0, Ram)] {
            assert_eq!(cache.read_chunk(key, &mut buf.0)?, tier);
            assert_eq!(buf.0, [key as u8; BLOCK]);
        }
        cache.write(0, &Aligned([77; BLOCK]))?;
        assert_eq!(cache.read_chunk(0, &mut buf.0)?, Source);
        assert_eq!(buf.0, [77; BLOCK]);
        cache.resize(0)?;
        assert_eq!(cache.read_chunk(0, &mut buf.0)?, Source);
        assert_eq!(cache.read_chunk(0, &mut buf.0)?, Ram);
        Ok(())
    }

    #[test]
    fn scratch_refuses_existing_file_and_cleans_up() -> io::Result<()> {
        let dir = std::env::temp_dir();
        let first = scratch(&dir, "collision")?;
        assert!(scratch(&dir, "collision").is_err());
        drop(first);
        scratch(&dir, "collision")?;
        Ok(())
    }

    #[test]
    fn cold_hot_and_eviction() -> io::Result<()> {
        let mut cache = setup("fifo")?;
        let mut buf = Aligned([0; BLOCK]);
        for (key, hit) in [(0, false), (1, false), (0, true), (2, false), (0, false)] {
            assert_eq!(cache.read(key, &mut buf)?, hit);
            assert_eq!(buf.0, [key as u8; BLOCK]);
        }
        Ok(())
    }

    #[test]
    fn overwrite_invalidates_only_matching_block() -> io::Result<()> {
        let mut cache = setup("write")?;
        let mut buf = Aligned([0; BLOCK]);
        cache.read(0, &mut buf)?;
        cache.read(1, &mut buf)?;
        cache.write(0, &Aligned([42; BLOCK]))?;
        assert!(cache.read(1, &mut buf)?);
        assert!(!cache.read(0, &mut buf)?);
        assert_eq!(buf.0, [42; BLOCK]);
        Ok(())
    }

    #[test]
    fn short_cache_read_falls_back_to_source() -> io::Result<()> {
        let mut cache = setup("fallback")?;
        let mut buf = Aligned([0; BLOCK]);
        cache.read(1, &mut buf)?;
        cache.ssd.as_ref().unwrap().set_len(0)?;
        buf.0.fill(0);
        assert!(!cache.read(1, &mut buf)?);
        assert_eq!(buf.0, [1; BLOCK]);
        Ok(())
    }

    #[test]
    fn failed_source_read_never_publishes_a_slot() -> io::Result<()> {
        let mut cache = setup("eof")?;
        let mut buf = Aligned([0; BLOCK]);
        assert!(cache.read(9, &mut buf).is_err());
        assert!(cache.read(9, &mut buf).is_err());
        Ok(())
    }

    #[test]
    fn resize_grow_shrink_disable_and_reenable() -> io::Result<()> {
        let mut cache = setup("resize")?;
        let mut buf = Aligned([0; BLOCK]);
        for bytes in [8 << 20, 64 << 20, 4096, 0, 1 << 20] {
            cache.resize(bytes)?;
            assert_eq!(cache.ssd.as_ref().unwrap().metadata()?.len(), bytes);
            assert!(!cache.read(1, &mut buf)?);
            assert_eq!(cache.read(1, &mut buf)?, bytes != 0);
            assert_eq!(buf.0, [1; BLOCK]);
        }
        for invalid in [4097, 1 << 63, u64::MAX] {
            assert_eq!(
                cache.resize(invalid).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(cache.ssd.as_ref().unwrap().metadata()?.len(), 1 << 20);
        }
        Ok(())
    }

    #[test]
    fn corrupt_cache_is_replaced_from_source() -> io::Result<()> {
        let mut cache = setup("corrupt")?;
        let mut buf = Aligned([0; BLOCK]);
        cache.read(1, &mut buf)?;
        cache::write_blocks(cache.ssd.as_ref().unwrap(), 0, &Aligned([77; BLOCK]).0)?;
        assert!(!cache.read(1, &mut buf)?);
        assert_eq!(buf.0, [1; BLOCK]);
        assert!(cache.read(1, &mut buf)?);
        Ok(())
    }

    #[test]
    fn restart_does_not_reuse_an_old_mapping() -> io::Result<()> {
        let mut cache = setup("restart")?;
        let mut buf = Aligned([0; BLOCK]);
        cache.read(1, &mut buf)?;
        let Cache { source, ssd, .. } = cache;
        cache::write_blocks(&source, 1, &Aligned([12; BLOCK]).0)?;
        let mut reopened = Cache::new(source, ssd.unwrap(), 2)?;
        assert!(!reopened.read(1, &mut buf)?);
        assert_eq!(buf.0, [12; BLOCK]);
        Ok(())
    }

    #[test]
    fn concurrent_clients_with_serialized_io_and_resize() -> io::Result<()> {
        let shared = std::sync::Mutex::new(setup("concurrent")?);
        std::thread::scope(|scope| {
            for id in 0..4 {
                let shared = &shared;
                scope.spawn(move || {
                    let mut buf = Aligned([0; BLOCK]);
                    for version in 1..=128 {
                        let data = Aligned([version; BLOCK]);
                        shared.lock().unwrap().write(id, &data).unwrap();
                        if id == 0 && version % 8 == 0 {
                            shared
                                .lock()
                                .unwrap()
                                .resize(u64::from(version % 24) * 4096)
                                .unwrap();
                        }
                        shared.lock().unwrap().read(id, &mut buf).unwrap();
                        assert_eq!(buf.0, data.0);
                    }
                });
            }
        });
        Ok(())
    }
}
