use super::{Aligned, BLOCK, Cache, cache, pattern, scratch};
use std::{io, path::Path, time::Instant};

const HALF: u64 = 16 * 1024; // 64 MiB per arm, with disjoint source blocks.
const SEQUENTIAL: u64 = 4096;

fn prepare(source_dir: &Path, cache_dir: &Path) -> io::Result<Cache> {
    let source = scratch(source_dir, "matrix-source")?;
    let ssd = scratch(cache_dir, "matrix-cache")?;
    let mut chunk = Aligned([0; 64 * 1024]);
    for base in (0..2 * HALF).step_by(chunk.0.len() / BLOCK) {
        for (i, block) in chunk.0.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
            *block = pattern(base + i as u64);
        }
        cache::write_blocks(&source, base, &chunk.0)?;
    }
    source.sync_all()?;
    Cache::new(source, ssd, 0)
}

pub fn live(source_dir: &Path, cache_dir: &Path) -> io::Result<()> {
    let mut cache = prepare(source_dir, cache_dir)?;
    let keys = (0..SEQUENTIAL).collect::<Vec<_>>();
    println!("Scratch files only. Enter cache MiB (0=off), or quit.");
    for line in io::stdin().lines() {
        let line = line?;
        if line.trim() == "quit" {
            break;
        }
        let Some(mib) = line
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(1024 * 1024))
        else {
            eprintln!("Expected a valid size in MiB or quit");
            continue;
        };
        cache.resize(mib)?;
        println!(
            "capacity_bytes={}",
            cache.ssd.as_ref().unwrap().metadata()?.len()
        );
        let cold = super::measure("cold", &keys, |k, buf| cache.read(k, buf))?;
        let warm = super::measure("repeat", &keys, |k, buf| cache.read(k, buf))?;
        // FIFO scans larger than the cache overwrite each slot before reuse.
        let expected = if mib >= 16 * 1024 * 1024 {
            keys.len()
        } else {
            0
        };
        if cold != 0 || warm != expected {
            return Err(io::Error::other("unexpected hits after resize"));
        }
    }
    Ok(())
}

pub fn run(source_dir: &Path, cache_dir: &Path, reverse: bool) -> io::Result<()> {
    let mut cache = prepare(source_dir, cache_dir)?;
    cache.resize(HALF * BLOCK as u64)?;

    // Full-period permutation modulo 2^14, excluding the sequential region.
    let random = std::iter::successors(Some(17), |k| Some((25173 * k + 13849) % HALF))
        .filter(|&k| k >= SEQUENTIAL)
        .take(384)
        .collect::<Vec<_>>();
    println!("access,path,phase,requests,hits,total_ms,p95_us,mib_s,flush_ms");
    for (access, keys) in [("seq", (0..SEQUENTIAL).collect()), ("rand", random)] {
        for cached in [reverse, !reverse] {
            let path = if cached { "cache" } else { "direct" };
            let offset = if cached != reverse { HALF } else { 0 };
            let mut buf = Aligned([0; BLOCK]);
            for phase in ["cold", "warm", "write"] {
                let write = phase == "write";
                let mut times = Vec::with_capacity(keys.len());
                let mut hits = 0;
                for &k in &keys {
                    let key = k + offset;
                    if write {
                        buf.0 = pattern(!key);
                    }
                    let start = Instant::now();
                    match (cached, write) {
                        (false, false) => cache::read_block(&cache.source, key, &mut buf)?,
                        (true, false) => hits += cache.read(key, &mut buf)? as usize,
                        (false, true) => cache::write_blocks(&cache.source, key, &buf.0)?,
                        (true, true) => cache.write(key, &buf)?,
                    }
                    times.push(start.elapsed().as_nanos() as u64);
                    if !write && buf.0 != pattern(key) {
                        return Err(io::Error::other(format!("read mismatch at {key}")));
                    }
                }
                let n = keys.len();
                let expected = if cached && phase == "warm" { n } else { 0 };
                if hits != expected {
                    return Err(io::Error::other(format!(
                        "expected {expected} hits, got {hits}"
                    )));
                }
                let mut flush = 0.0;
                if write {
                    let start = Instant::now();
                    cache.source.sync_all()?;
                    flush = start.elapsed().as_secs_f64();
                    // Verify after flushing, outside the timed write path.
                    for &k in &keys {
                        let key = k + offset;
                        if cached {
                            if cache.read(key, &mut buf)? {
                                return Err(io::Error::other("write did not invalidate block"));
                            }
                        } else {
                            cache::read_block(&cache.source, key, &mut buf)?;
                        }
                        if buf.0 != pattern(!key) {
                            return Err(io::Error::other(format!("write mismatch at {key}")));
                        }
                    }
                } else if cached && phase == "cold" {
                    cache.ssd.as_ref().unwrap().sync_all()?;
                }
                times.sort_unstable();
                let secs = times.iter().sum::<u64>() as f64 / 1e9 + flush;
                let p95 = times[(n * 95).div_ceil(100) - 1] as f64 / 1e3;
                let rate = (n * BLOCK) as f64 / 1048576.0 / secs;
                println!(
                    "{access},{path},{phase},{n},{hits},{:.3},{p95:.2},{rate:.2},{:.3}",
                    secs * 1000.0,
                    flush * 1000.0
                );
            }
        }
    }
    Ok(())
}
