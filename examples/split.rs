//! Sequential I/O lab. Uses fresh test files, never a raw volume.
use primocche_rs::{BLOCK, scratch, split::Split};
use std::{env, fs::File, io, os::windows::fs::FileExt, path::Path, time::Instant};
use std::{fs, os::windows::fs::OpenOptionsExt, thread, time::Duration};

const MIB: usize = 1 << 20;
const STEP: usize = 4 * MIB;

fn aligned(bytes: &mut [u8]) -> &mut [u8] {
    let start = bytes.as_ptr().align_offset(BLOCK);
    let len = bytes.len() - BLOCK;
    &mut bytes[start..start + len]
}

fn fill(data: &mut [u8], seed: u64) {
    for (i, word) in data.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let x = (i as u64)
            .wrapping_add(seed)
            .wrapping_mul(0x9e3779b97f4a7c15);
        word.copy_from_slice(
            &(x ^ (x >> 31))
                .wrapping_mul(0xbf58476d1ce4e5b9)
                .to_le_bytes(),
        );
    }
}

fn write(f: &File, data: &[u8]) -> io::Result<()> {
    for (i, part) in data.chunks(STEP).enumerate() {
        if f.seek_write(part, (i * STEP) as u64)? != part.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
    }
    f.sync_all()
}

fn read(f: &File, data: &mut [u8]) -> io::Result<()> {
    for (i, part) in data.chunks_mut(STEP).enumerate() {
        if f.seek_read(part, (i * STEP) as u64)? != part.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

fn baseline(dir: &Path, mib: usize) -> io::Result<()> {
    let file = scratch(dir, "split-base")?;
    let mut src = vec![0; MIB * mib + BLOCK];
    let mut dst = vec![0; MIB * mib + BLOCK];
    let data = aligned(&mut src);
    let out = aligned(&mut dst);
    write(&file, data)?;
    for run in 1..=3 {
        fill(data, run * 100003);
        let start = Instant::now();
        write(&file, data)?;
        let secs = start.elapsed().as_secs_f64();
        let start = Instant::now();
        read(&file, out)?;
        let read_secs = start.elapsed().as_secs_f64();
        assert!(data == out);
        println!(
            "base,{},{run},{mib},{:.6},{:.6},{:.2},{:.2}",
            dir.display(),
            secs,
            read_secs,
            mib as f64 / secs,
            mib as f64 / read_secs
        );
    }
    Ok(())
}

fn pair(
    dir: &Path,
    tier: &Path,
    rates: [u32; 2],
    cap: usize,
    tail: usize,
    rounds: u64,
) -> io::Result<()> {
    let [a, b] = rates;
    let burst = cap + (cap * a as usize).div_ceil(b as usize);
    let mut src = vec![0; MIB * (burst + tail) + BLOCK];
    let mut dst = vec![0; MIB * (burst + tail) + BLOCK];
    let data = aligned(&mut src);
    let out = aligned(&mut dst);
    for run in 1..=rounds {
        let name = format!("primocche-split-{}-{run}", std::process::id());
        let target = dir.join(format!("{name}.dat"));
        let cache = tier.join(format!("{name}.ssd"));
        let mut split = Split::create(&target, &cache, data.len() as u64, (cap * MIB) as u64)?;
        fill(data, run * 318751);
        let (prefix, overflow) = data.split_at(burst * MIB);
        let t = Instant::now();
        let stored = split.append(prefix, a, b)?;
        let write_s = t.elapsed().as_secs_f64();
        assert_eq!(stored, (cap * MIB) as u64);
        let shared = std::sync::Mutex::new(split);
        let (read_s, tail_s, idle_s) = thread::scope(|scope| -> io::Result<_> {
            let worker =
                scope.spawn(|| Split::flush_when_idle(&shared, Duration::from_millis(500)));
            let t = Instant::now();
            shared.lock().unwrap().read_all(&mut out[..prefix.len()])?;
            let read_s = t.elapsed().as_secs_f64();
            assert!(out[..prefix.len()] == *prefix);
            let t = Instant::now();
            assert_eq!(shared.lock().unwrap().append(overflow, a, b)?, 0);
            let tail_s = t.elapsed().as_secs_f64();
            let idle_s = worker.join().unwrap()?.as_secs_f64();
            Ok((read_s, tail_s, idle_s))
        })?;
        assert_eq!(shared.lock().unwrap().dirty(), 0);
        drop(shared);
        let f = File::options()
            .read(true)
            .custom_flags(0x20000000)
            .open(&target)?;
        out.fill(0);
        read(&f, out)?;
        assert!(data == out);
        drop(f);
        fs::remove_file(&target)?;
        fs::remove_file(&cache)?;
        println!(
            "split,{},{},{run},{burst},{cap},{tail},{:.6},{:.6},{:.6},{:.6},{:.2},{:.2},{:.2},{:.2}",
            dir.display(),
            tier.display(),
            write_s,
            read_s,
            tail_s,
            idle_s,
            burst as f64 / write_s,
            burst as f64 / read_s,
            tail as f64 / tail_s,
            (burst + tail) as f64 / (write_s + tail_s + idle_s)
        );
    }
    Ok(())
}

// The parent keeps the acknowledged cursor outside both disposable disks.
const BATCH: usize = MIB / 2;
const BATCHES: usize = 448;
fn disconnect(source: &Path, cache: &Path, draining: bool) -> io::Result<()> {
    use io::Write;
    let mut writer = Split::create(
        source,
        cache,
        (BATCH * BATCHES) as u64,
        (BATCH * BATCHES / 2) as u64,
    )?;
    let mut storage = vec![0; BATCH + BLOCK];
    let buf = aligned(&mut storage);
    for i in 0..BATCHES {
        fill(buf, i as u64 * 100003 + 17);
        if let Err(e) = writer.append(buf, 1, 1) {
            println!("INTERRUPTED {i} {e}");
            return Ok(());
        }
        println!("ACK {}", i + 1);
        io::stdout().flush()?;
    }
    if draining {
        assert!(writer.idle_tick(Duration::ZERO)?);
        println!("DRAINING");
        io::stdout().flush()?;
        loop {
            match writer.idle_tick(Duration::ZERO) {
                Ok(true) => thread::sleep(Duration::from_millis(1)),
                Ok(false) => break,
                Err(e) => {
                    println!("INTERRUPTED {BATCHES} {e}");
                    return Ok(());
                }
            }
        }
    }
    Err(io::Error::other("detach missed the active writer"))
}

fn recover(source: &Path, cache: &Path, acks: usize) -> io::Result<()> {
    let mut s = Split::reopen(source, cache)?;
    let n = s.committed() as usize;
    assert!(acks > 0 && n >= acks * BATCH && n <= (acks + 1) * BATCH && n.is_multiple_of(BATCH));
    let mut bytes = vec![0; n + BLOCK];
    let buf = aligned(&mut bytes);
    s.read_all(buf)?;
    let mut expected = vec![0; BATCH];
    let check = |buf: &[u8], expected: &mut [u8]| {
        for (i, p) in buf.as_chunks::<BATCH>().0.iter().enumerate() {
            fill(expected, i as u64 * 100003 + 17);
            assert!(p == expected, "mismatch for batch {i}");
        }
    };
    check(buf, &mut expected);
    let dirty = s.dirty();
    s.drain()?;
    drop(s);
    let s = Split::reopen(source, cache)?;
    assert_eq!(s.dirty(), 0);
    assert_eq!(s.committed() as usize, n);
    drop(s);
    buf.fill(0);
    let file = File::options()
        .read(true)
        .custom_flags(0x20000000)
        .open(source)?;
    read(&file, buf)?;
    check(buf, &mut expected);
    println!(
        "VERIFIED acknowledged={acks} recovered={} dirtyBytes={dirty} finalBytes={n}",
        n / BATCH
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    match args[1].as_str() {
        "base" => baseline(Path::new(&args[2]), args[3].parse().unwrap()),
        "pair" => pair(
            Path::new(&args[2]),
            Path::new(&args[3]),
            [args[4].parse().unwrap(), args[5].parse().unwrap()],
            args[6].parse().unwrap(),
            args[7].parse().unwrap(),
            args[8].parse().unwrap(),
        ),
        "disconnect" | "draining" => disconnect(
            Path::new(&args[2]),
            Path::new(&args[3]),
            args[1] == "draining",
        ),
        "recover" => recover(
            Path::new(&args[2]),
            Path::new(&args[3]),
            args[4].parse().unwrap(),
        ),
        _ => panic!("unknown mode"),
    }
}
