//! Ordinary file I/O only. No control codes, device handles or cache library.
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::sync::Barrier;
use std::thread;
use std::time::Instant;

const BLOCK: usize = 4096;
const SIZE: usize = 16 << 20;
const BLOCKS: usize = SIZE / BLOCK;
const NO_BUFFERING: u32 = 0x20000000;

fn open(path: &str, new: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(new)
        .create_new(new)
        .custom_flags(NO_BUFFERING)
        .open(path)
}

fn aligned(bytes: &mut [u8], len: usize) -> &mut [u8] {
    let a = bytes.as_ptr().align_offset(BLOCK);
    &mut bytes[a..a + len]
}

fn pattern(page: &mut [u8], block: usize, generation: u32) {
    for (i, word) in page.chunks_exact_mut(8).enumerate() {
        let value = ((generation as u64) << 32) | (block * BLOCK + i) as u64;
        word.copy_from_slice(&value.wrapping_mul(0x9e3779b97f4a7c15).to_le_bytes());
    }
}

fn verify(f: &File, generation: u32) -> io::Result<()> {
    let mut bytes = vec![0; SIZE + BLOCK];
    let data = aligned(&mut bytes, SIZE);
    assert_eq!(f.metadata()?.len(), SIZE as u64);
    assert_eq!(f.seek_read(data, 0)?, SIZE);
    let mut expected = [0; BLOCK];
    for (i, b) in data.chunks_exact(BLOCK).enumerate() {
        pattern(&mut expected, i, generation);
        assert!(
            b == expected,
            "mismatch at block {i}, generation {generation}"
        );
    }
    Ok(())
}

fn seed(f: &File) -> io::Result<()> {
    let mut bytes = vec![0; SIZE + BLOCK];
    let data = aligned(&mut bytes, SIZE);
    for (i, b) in data.chunks_exact_mut(BLOCK).enumerate() {
        pattern(b, i, 0);
    }
    assert_eq!(f.seek_write(data, 0)?, SIZE);
    f.sync_all()?;
    verify(f, 0)
}

// Fixed-seed Fisher-Yates gives a reproducible permutation of a 16 MiB pass.
fn order(size: usize, random: bool) -> Vec<usize> {
    assert!(matches!(size, 4096 | 65536 | 1048576));
    let mut keys: Vec<_> = (0..SIZE / size).collect();
    if random {
        let mut seed = 1931u32;
        for i in (1..keys.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            keys.swap(i, seed as usize % (i + 1));
        }
    }
    keys
}

fn bench(path: &str, size: usize, workers: usize, random: bool, mib: usize) -> io::Result<()> {
    let keys = order(size, random);
    assert!(matches!(workers, 1 | 4) && matches!(mib, 32 | 128 | 1024));
    let count = (mib << 20) / size / workers;
    let ready = Barrier::new(workers + 1);
    let start = Barrier::new(workers + 1);
    let files = (0..workers)
        .map(|_| open(path, false))
        .collect::<io::Result<Vec<_>>>()?;
    let seconds = thread::scope(|s| -> io::Result<f64> {
        let mut jobs = vec![];
        for (id, f) in files.into_iter().enumerate() {
            let (ready, start, keys) = (&ready, &start, &keys);
            jobs.push(s.spawn(move || -> io::Result<()> {
                let mut storage = vec![0; size + BLOCK];
                let buf = aligned(&mut storage, size);
                let index = |i: usize| keys[(i * workers + id) % keys.len()];
                ready.wait();
                start.wait();
                for i in 0..count {
                    assert_eq!(f.seek_read(buf, (index(i) * size) as u64)?, size);
                }
                let mut expected = [0; BLOCK];
                for (j, page) in buf.chunks_exact(BLOCK).enumerate() {
                    pattern(&mut expected, index(count - 1) * size / BLOCK + j, 0);
                    assert!(page == expected);
                }
                Ok(())
            }));
        }
        ready.wait();
        let t = Instant::now();
        start.wait();
        for j in jobs {
            j.join().unwrap()?;
        }
        Ok(t.elapsed().as_secs_f64())
    })?;
    println!("{:.2}", mib as f64 / seconds);
    Ok(())
}

fn writes(path: &str, size: usize, random: bool) -> io::Result<()> {
    let keys = order(size, random);
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(NO_BUFFERING | 0x04000000)
        .open(path)?;
    f.set_len(SIZE as u64)?;
    let mut storage = vec![0; SIZE + BLOCK];
    let data = aligned(&mut storage, SIZE);
    for (i, b) in data.chunks_exact_mut(BLOCK).enumerate() {
        pattern(b, i, 1);
    }
    let start = Instant::now();
    for &k in &keys {
        let pos = k * size;
        assert_eq!(f.seek_write(&data[pos..pos + size], pos as u64)?, size);
    }
    f.sync_all()?;
    let elapsed = start.elapsed().as_secs_f64();
    verify(&f, 1)?;
    println!("{:.2}", 16.0 / elapsed);
    Ok(())
}

// One in-flight read may overlap a write. The two reads after its completion
// must see the new bytes, even if a delayed fill just finished on another CPU.
fn overlap(path: &str) -> io::Result<()> {
    let writer = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(NO_BUFFERING | 0x04000000)
        .open(path)?;
    let mut storage = vec![0; BLOCK * 2];
    let data = aligned(&mut storage, BLOCK);
    assert_eq!(writer.seek_write(data, 0)?, BLOCK);
    let reader = open(path, false)?;
    let (send, recv) = std::sync::mpsc::sync_channel(0);
    let job = thread::spawn(move || -> io::Result<()> {
        let mut storage = vec![0; BLOCK * 2];
        let buf = aligned(&mut storage, BLOCK);
        let mut expected = [0; BLOCK];
        for generation in 1..=1024 {
            recv.recv().map_err(io::Error::other)?;
            assert_eq!(reader.seek_read(buf, 0)?, BLOCK);
            recv.recv().map_err(io::Error::other)?;
            pattern(&mut expected, 0, generation);
            for _ in 0..2 {
                buf.fill(0);
                assert_eq!(reader.seek_read(buf, 0)?, BLOCK);
                assert!(buf == expected, "stale fill at generation {generation}");
            }
        }
        Ok(())
    });
    for generation in 1..=1024 {
        pattern(data, 0, generation);
        send.send(()).map_err(io::Error::other)?;
        assert_eq!(writer.seek_write(data, 0)?, BLOCK);
        send.send(()).map_err(io::Error::other)?;
    }
    job.join().unwrap()?;
    writer.sync_all()?;
    println!("Same block: 1024 races, 2048 post-write reads OK");
    Ok(())
}

fn stress(path: &str) -> io::Result<()> {
    let f = open(path, true)?;
    seed(&f)?;
    for generation in 1..=4 {
        let handles = (0..4)
            .map(|_| {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(NO_BUFFERING)
                    .open(path)
            })
            .collect::<io::Result<Vec<_>>>()?;
        thread::scope(|s| {
            for (id, h) in handles.into_iter().enumerate() {
                s.spawn(move || {
                    let mut bytes = vec![0; BLOCK * 2];
                    let page = aligned(&mut bytes, BLOCK);
                    let mut expected = [0; BLOCK];
                    for i in 0..BLOCKS / 4 {
                        let block = (i * 4 + id) * 2053 % BLOCKS;
                        let pos = (block * BLOCK) as u64;
                        pattern(&mut expected, block, generation - 1);
                        assert_eq!(h.seek_read(page, pos).unwrap(), BLOCK);
                        assert!(page == expected);
                        pattern(&mut expected, block, generation);
                        page.copy_from_slice(&expected);
                        assert_eq!(h.seek_write(page, pos).unwrap(), BLOCK);
                        for _ in 0..2 {
                            page.fill(0);
                            assert_eq!(h.seek_read(page, pos).unwrap(), BLOCK);
                            assert!(page == expected, "stale block {block}");
                        }
                    }
                });
            }
        });
        f.sync_all()?;
        verify(&f, generation)?;
    }
    println!("4 writers, 16384 overwrites, 49152 checked reads, final image OK");
    Ok(())
}

// The disposable VHDX exposes 512-byte logical sectors. Check both cached
// pages and their untouched neighbors after a single cross-page write.
fn partial(path: &str) -> io::Result<()> {
    let f = open(path, true)?;
    let mut storage = vec![0; 5 * BLOCK];
    let pages = aligned(&mut storage, 4 * BLOCK);
    pages.fill(0x53);
    assert_eq!(f.seek_write(pages, 0)?, pages.len());
    f.sync_all()?;
    for _ in 0..2 {
        pages.fill(0);
        assert_eq!(f.seek_read(pages, 0)?, pages.len());
        assert!(pages.iter().all(|&x| x == 0x53));
    }
    pages[..1024].fill(0xb4);
    let start = 2 * BLOCK - 512;
    assert_eq!(f.seek_write(&pages[..1024], start as u64)?, 1024);
    for _ in 0..2 {
        pages.fill(0);
        assert_eq!(f.seek_read(pages, 0)?, pages.len());
        assert!(pages[..start].iter().all(|&x| x == 0x53));
        assert!(pages[start..start + 1024].iter().all(|&x| x == 0xb4));
        assert!(pages[start + 1024..].iter().all(|&x| x == 0x53));
    }
    f.sync_all()?;
    println!("1024-byte cross-page overwrite and neighbors verified");
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let path = &args[2];
    match args[1].as_str() {
        "seed" => seed(&open(path, true)?),
        "verify" => verify(&open(path, false)?, 0),
        "stress" => stress(path),
        "overlap" => overlap(path),
        "partial" => partial(path),
        "recheck" => verify(&open(path, false)?, 4),
        "writes" => writes(
            path,
            args[3].parse::<usize>().unwrap() * 1024,
            args[4] == "random",
        ),
        "bench" => bench(
            path,
            args[3].parse::<usize>().unwrap() * 1024,
            args[4].parse().unwrap(),
            args[5] == "random",
            args[6].parse().unwrap(),
        ),
        _ => panic!("unknown operation"),
    }
}
