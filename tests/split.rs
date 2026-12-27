use primocche_rs::{Aligned, BLOCK, split::Split};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

fn lab(name: &str, run: impl FnOnce(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
    let dir = env::temp_dir().join(format!("primocche-{name}-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let a = dir.join("a");
    let b = dir.join("b");
    run(&a, &b)?;
    fs::remove_file(a)?;
    fs::remove_file(b)?;
    fs::remove_dir(dir)
}
const N: usize = 16 * BLOCK;

#[test]
fn fills_then_bypasses_then_reuses_after_idle() -> io::Result<()> {
    lab("capacity", |a, b| {
        let mut s = Split::create(a, b, (2 * N) as u64, (5 * BLOCK) as u64)?;
        let mut data = Aligned([0; N]);
        for (i, p) in data.0.chunks_mut(BLOCK).enumerate() {
            p.fill(i as u8 + 7);
        }
        for (i, p) in data.0.chunks(4 * BLOCK).enumerate() {
            assert_eq!(s.append(p, 1, 1)?, [2, 2, 1, 0][i] * BLOCK as u64);
        }
        let mut out = Aligned([0; N]);
        s.read_all(&mut out.0)?;
        assert!(out.0 == data.0);
        assert!(!s.idle_tick(Duration::from_secs(30))?);
        assert!(s.idle_tick(Duration::ZERO)?);
        assert_ne!(s.dirty(), 0);
        drop(s);
        let mut s = Split::reopen(a, b)?;
        assert_eq!(s.dirty(), 5 * BLOCK as u64);
        s.drain()?;
        assert_eq!(s.dirty(), 0);
        assert_eq!(s.append(&data.0, 1, 2)?, 5 * BLOCK as u64);
        assert!(s.append(&data.0, 1, 1).is_err());
        s.drain()?;
        drop(s);
        assert!(fs::read(a)? == data.0.repeat(2));
        Ok(())
    })
}

#[test]
fn damaged_cache_never_replayed_as_authoritative() -> io::Result<()> {
    lab("crc", |a, b| {
        let mut s = Split::create(a, b, N as u64, (N / 2) as u64)?;
        s.append(&Aligned([18; N]).0, 1, 1)?;
        drop(s);
        let original = fs::read(a)?;
        let mut image = fs::read(b)?;
        *image.last_mut().unwrap() ^= 1;
        fs::write(b, image)?;
        assert!(Split::reopen(a, b).is_err());
        assert!(fs::read(a)? == original);
        Ok(())
    })
}

#[test]
fn single_bad_copy_recovers_but_wrong_file_or_both_bad_fail_closed() -> io::Result<()> {
    lab("copies", |a, b| {
        let mut s = Split::create(a, b, N as u64, (N / 2) as u64)?;
        s.append(&Aligned([33; N]).0, 1, 1)?;
        drop(s);
        let other: PathBuf = a.with_extension("copy");
        fs::copy(a, &other)?;
        assert!(Split::reopen(&other, b).is_err());
        fs::remove_file(other)?;
        let mut image = fs::read(b)?;
        image[0] ^= 1;
        fs::write(b, &image)?;
        let mut s = Split::reopen(a, b)?;
        let mut out = Aligned([0; N]);
        s.read_all(&mut out.0)?;
        assert!(out.0.iter().all(|&b| b == 33));
        drop(s);
        let mut image = fs::read(b)?;
        let header = image.len() - N / 2;
        image[..header].fill(0);
        fs::write(b, image)?;
        assert!(Split::reopen(a, b).is_err());
        Ok(())
    })
}

#[test]
fn interrupted_repairs_keep_the_last_valid_manifest_untouched() -> io::Result<()> {
    lab("repair", |a, b| {
        let mut s = Split::create(a, b, N as u64, (N / 2) as u64)?;
        s.append(&Aligned([33; N]).0, 1, 1)?;
        drop(s);
        let saved = fs::read(b)?;
        let page = (saved.len() - N / 2) / 2;
        for damaged in [0, page] {
            let mut broken = saved.clone();
            broken[damaged..damaged + page].fill(0);
            fs::write(b, &broken)?;
            drop(Split::reopen(a, b)?);
            let repaired = fs::read(b)?;
            // Reopen must only restore the bad copy, without bumping generation.
            assert!(repaired == saved);
            for cut in (0..=page).step_by(BLOCK) {
                broken[damaged..damaged + cut].copy_from_slice(&repaired[damaged..damaged + cut]);
                fs::write(b, &broken)?;
                let mut s = Split::reopen(a, b)?;
                let mut out = Aligned([0; N]);
                s.read_all(&mut out.0)?;
                assert!(out.0.iter().all(|&v| v == 33));
            }
        }
        Ok(())
    })
}

#[test]
fn interrupted_manifest_updates_preserve_acknowledged_prefix() -> io::Result<()> {
    lab("barrier", |a, b| {
        let mut s = Split::create(a, b, (2 * N) as u64, N as u64)?;
        s.append(&Aligned([11; N]).0, 1, 1)?;
        drop(s);
        let before = fs::read(b)?;
        let mut s = Split::reopen(a, b)?;
        s.append(&Aligned([22; N]).0, 1, 1)?;
        drop(s);
        let after = fs::read(b)?;
        // Data reached storage, then the two 16 KiB manifests stopped at
        // a sector boundary. Only the first batch had been acknowledged.
        let page = (after.len() - N) / 2;
        for cut in (0..=2 * page).step_by(BLOCK) {
            let mut image = after.clone();
            image[cut..2 * page].copy_from_slice(&before[cut..2 * page]);
            fs::write(b, image)?;
            let mut s = Split::reopen(a, b)?;
            let n = if cut < page { N } else { 2 * N };
            assert_eq!(s.committed(), n as u64);
            let mut out = Aligned([0; 2 * N]);
            s.read_all(&mut out.0[..n])?;
            assert!(out.0[..N].iter().all(|&v| v == 11));
            assert!(out.0[N..n].iter().all(|&v| v == 22));
        }
        Ok(())
    })
}

#[test]
fn interrupted_drain_commit_preserves_all_acknowledged_data() -> io::Result<()> {
    lab("drain-commit", |a, b| {
        let mut s = Split::create(a, b, N as u64, (N / 2) as u64)?;
        let data = Aligned([42; N]);
        s.append(&data.0, 1, 1)?;
        drop(s);
        let before = fs::read(b)?;
        let mut s = Split::reopen(a, b)?;
        s.drain()?;
        drop(s);
        let after = fs::read(b)?;
        let header = before.len() - N / 2;
        for cut in (0..=header).step_by(BLOCK) {
            let mut image = before.clone();
            image[..cut].copy_from_slice(&after[..cut]);
            fs::write(b, image)?;
            let mut s = Split::reopen(a, b)?;
            assert_eq!(s.committed(), N as u64);
            assert_eq!(s.dirty(), if cut < header / 2 { (N / 2) as u64 } else { 0 });
            s.drain()?;
            drop(s);
            assert!(fs::read(a)? == data.0);
        }
        Ok(())
    })
}

#[test]
fn new_append_during_readback_is_included_before_release() -> io::Result<()> {
    lab("interleave", |a, b| {
        let mut s = Split::create(a, b, (3 * N) as u64, (2 * N) as u64)?;
        for value in [1, 2] {
            s.append(&Aligned([value; N]).0, 1, 1)?;
        }
        // Two copies and one verification; both extents must still be protected.
        for _ in 0..3 {
            assert!(s.idle_tick(Duration::ZERO)?);
        }
        assert_eq!(s.dirty(), N as u64);
        s.append(&Aligned([3; N]).0, 1, 1)?;
        assert!(!s.idle_tick(Duration::from_secs(30))?);
        s.drain()?;
        drop(s);
        let data = fs::read(a)?;
        for (i, p) in data.chunks(N).enumerate() {
            assert!(p.iter().all(|&v| v == i as u8 + 1));
        }
        Ok(())
    })
}
