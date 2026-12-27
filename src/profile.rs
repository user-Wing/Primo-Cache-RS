use crate::{BLOCK, Cache, cache::Tier, scratch};
use std::{fs, hint::black_box, io, path::Path, time::Instant};

const MIB: usize = 1024 * 1024;

pub fn run(path: &Path) -> io::Result<()> {
    let ini = fs::read_to_string(path)?;
    let ini = ini.trim_start_matches('\u{feff}');
    let get = |key| {
        ini.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.trim())
            .ok_or_else(|| io::Error::other(format!("missing {key}")))
    };
    let size = |key, unit| {
        get(key)?
            .parse::<u64>()
            .ok()
            .and_then(|n| n.checked_mul(unit))
            .ok_or_else(|| io::Error::other(format!("invalid {key}")))
    };
    let ram = size("ram_mib", MIB as u64)?;
    let disk = size("ssd_mib", MIB as u64)?;
    let block = size("block_kib", 1024)? as usize;
    let source = scratch(Path::new(get("source")?), "profile-source")?;
    let ssd = if disk > 0 {
        Some(scratch(Path::new(get("cache")?), "profile-cache")?)
    } else {
        None
    };
    let mut cache = Cache::layers(source, ssd, block, ram, disk)?;

    // Keep the trace independent of the configured cache capacity.
    let count = 64 * MIB / block;
    let mut storage = vec![0u8; block + BLOCK];
    let start = storage.as_ptr().align_offset(BLOCK);
    let buf = &mut storage[start..start + block];
    for key in 0..count as u64 {
        fill(buf, key);
        cache.write_chunk(key, buf)?;
    }
    cache.source.sync_all()?;
    println!("block_kib,ram_mib,ssd_mib,order,pass,ram_hits,ssd_hits,source_reads,total_ms,MB_s");
    for order in ["seq", "rand"] {
        // Alternate the order for the second run after invalidating both tiers.
        cache.resize(disk)?;
        let mut keys: Vec<_> = (0..count as u64).collect();
        if order == "rand" {
            let mut seed = 37u64;
            for i in (1..count).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                keys.swap(i, (seed >> 32) as usize % (i + 1));
            }
        }
        for pass in 1..=6 {
            let mut hits = [0usize; 3];
            let start = Instant::now();
            for &key in &keys {
                let tier = cache.read_chunk(key, buf)?;
                hits[tier as usize] += 1;
                // Require a real copy to the caller on every hit.
                black_box(&*buf);
                if buf[..8] != key.to_le_bytes() {
                    return Err(io::Error::other("block tag mismatch"));
                }
            }
            let elapsed = start.elapsed().as_secs_f64();
            println!(
                "{},{},{},{order},{pass},{},{},{},{:.4},{:.2}",
                block / 1024,
                ram / MIB as u64,
                disk / MIB as u64,
                hits[Tier::Ram as usize],
                hits[Tier::Ssd as usize],
                hits[Tier::Source as usize],
                elapsed * 1000.,
                (count * block) as f64 / elapsed / 1e6
            );
        }
    }
    let mut expected = vec![0; block];
    for key in 0..count as u64 {
        fill(&mut expected, key);
        cache.read_chunk(key, buf)?;
        if buf != expected {
            return Err(io::Error::other("full block mismatch"));
        }
    }
    fill(buf, u64::MAX);
    cache.write_chunk(0, buf)?;
    cache.source.sync_all()?;
    if cache.read_chunk(0, buf)? != Tier::Source || !buf.iter().all(|&v| v == 255) {
        return Err(io::Error::other("stale data after write"));
    }
    Ok(())
}

fn fill(buf: &mut [u8], key: u64) {
    for value in buf.as_chunks_mut::<8>().0 {
        *value = key.to_le_bytes();
    }
}
