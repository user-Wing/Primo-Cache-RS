//! The child skips all destructors, without terminating any unrelated process.
use primocche_rs::{Aligned, BLOCK, group::Group};
use std::{env, fs, io, process, time::Duration};

const REDO_DIR: &str = "PRIMOCCHE_REDO_DIR";

fn exit_with_journal(root: &std::path::Path, count: usize) -> io::Result<()> {
    let status = process::Command::new(env::current_exe()?)
        .args([
            "--exact",
            "journal_replays_after_child_exit_and_rejects_bad_records",
        ])
        .env(REDO_DIR, root)
        .env("PRIMOCCHE_REDO_COUNT", count.to_string())
        .status()?;
    assert_eq!(status.code(), Some(19));
    Ok(())
}

#[test]
fn abrupt_exit() -> io::Result<()> {
    const KEY: &str = "PRIMOCCHE_EXIT_PROBE";
    if let Ok(id) = env::var(KEY) {
        let source = fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(
                env::temp_dir().join(format!("primocche-exit-{}.bin", id.parse::<u32>().unwrap())),
            )?;
        source.set_len(3 * BLOCK as u64)?;
        let mut g = Group::new(
            vec![source],
            None,
            BLOCK,
            (3 * BLOCK) as u64,
            0,
            Some(Duration::from_secs(60)),
        )?;
        g.write(0, 0, &[8; BLOCK])?;
        g.flush(None)?;
        g.write(0, 1, &[9; BLOCK])?;
        g.control(None, primocche_rs::group::Action::StopDelay)?;
        g.write(0, 2, &Aligned([10; BLOCK]).0)?;
        g.flush(None)?;
        g.control(None, primocche_rs::group::Action::ResumeDelay)?;
        g.write(0, 0, &[11; BLOCK])?;
        assert_eq!(g.stats()[0].dirty, 1);
        process::exit(17);
    }
    let id = process::id();
    let path = env::temp_dir().join(format!("primocche-exit-{id}.bin"));
    let status = process::Command::new(env::current_exe()?)
        .args(["--exact", "abrupt_exit"])
        .env(KEY, id.to_string())
        .status()?;
    assert_eq!(status.code(), Some(17));
    let data = fs::read(&path)?;
    fs::remove_file(path)?;
    assert_eq!(data.len(), 3 * BLOCK);
    for (block, expected) in data.as_chunks::<BLOCK>().0.iter().zip([8, 9, 10]) {
        assert!(block.iter().all(|b| *b == expected));
    }
    Ok(())
}

#[test]
fn journal_replays_after_child_exit_and_rejects_bad_records() -> io::Result<()> {
    let dir = env::var_os(REDO_DIR).map(std::path::PathBuf::from);
    let root = dir
        .clone()
        .unwrap_or_else(|| env::temp_dir().join(format!("primocche-redo-{}", process::id())));
    let source = root.join("source.bin");
    let log = root.join("source.log");
    let open = |path: &std::path::Path| {
        Group::journaled(path, &log, BLOCK, 4 * BLOCK as u64, Duration::from_secs(60))
    };
    if dir.is_some() {
        let mut g = open(&source)?;
        g.write(0, 0, &[7; BLOCK])?;
        g.write(0, 1, &[8; BLOCK])?;
        if env::var("PRIMOCCHE_REDO_COUNT").as_deref() == Ok("3") {
            g.write(0, 0, &[9; BLOCK])?;
        }
        assert_eq!(g.stats()[0].dirty, 2);
        process::exit(19);
    }
    fs::create_dir(&root)?;
    fs::write(&source, vec![1; 3 * BLOCK])?;
    let create = || {
        Group::create_journaled(
            &source,
            &log,
            BLOCK,
            4 * BLOCK as u64,
            Duration::from_secs(60),
        )
    };
    drop(create()?);
    let clean = fs::read(&log)?;
    assert!(!clean.is_empty());
    assert!(create().is_err());
    assert_eq!(fs::read(&log)?, clean);
    exit_with_journal(&root, 3)?;
    let original = fs::read(&source)?;
    assert!(original.iter().all(|&b| b == 1));
    let saved = fs::read(&log)?;
    // Losing a journal is never permission to initialize a new one.
    let moved = root.join("moved.log");
    fs::rename(&log, &moved)?;
    assert!(open(&source).is_err());
    assert!(!log.exists());
    fs::copy(&moved, &log)?;
    assert!(open(&source).is_err());
    fs::remove_file(&log)?;
    fs::rename(&moved, &log)?;
    let record = (saved.len() - clean.len()) / 3;
    for cut in [0, 8, clean.len(), clean.len() + record, saved.len() - 1] {
        fs::write(&log, &saved[..cut])?;
        assert!(open(&source).is_err());
        assert_eq!(fs::read(&source)?, original);
        assert_eq!(fs::read(&log)?, &saved[..cut]);
    }
    // A single owner can have at most one unpublished append.
    let mut stale = saved.clone();
    stale[..clean.len()].copy_from_slice(&clean);
    fs::write(&log, &stale)?;
    assert!(open(&source).is_err());
    assert_eq!(fs::read(&source)?, original);
    fs::write(&log, &saved)?;
    let other = root.join("other.bin");
    fs::write(&other, &original)?;
    assert!(open(&other).is_err());
    assert_eq!(fs::read(&other)?, original);
    let mut damaged = saved.clone();
    *damaged.last_mut().unwrap() ^= 0x40;
    fs::write(&log, &damaged)?;
    assert!(open(&source).is_err());
    assert_eq!(fs::read(&source)?, original);
    let mut reordered = saved.clone();
    reordered[clean.len()..].rotate_left(record);
    fs::write(&log, &reordered)?;
    assert!(open(&source).is_err());
    assert_eq!(fs::read(&source)?, original);
    // The source may contain only a subset of the writes from a prior replay.
    let mut partial = original.clone();
    partial[..BLOCK].fill(7);
    fs::write(&source, &partial)?;
    fs::write(&log, &saved)?;
    drop(open(&source)?);
    assert_eq!(fs::read(&log)?.len(), clean.len());
    let expected = [[9u8; BLOCK], [8; BLOCK], [1; BLOCK]].concat();
    assert_eq!(fs::read(&source)?, expected);
    // Simulate an exit after source sync, before the log was reset.
    fs::write(&log, &saved)?;
    {
        let mut g = open(&source)?;
        assert!(g.write(0, 3, &[2; BLOCK]).is_err());
        g.write(0, 2, &[3; BLOCK])?;
        g.flush_due(std::time::Instant::now() + Duration::from_secs(61))?;
        assert_eq!(g.stats()[0].dirty, 0);
    }
    assert_eq!(
        fs::read(&source)?,
        [[9u8; BLOCK], [8; BLOCK], [3; BLOCK]].concat()
    );
    assert_eq!(fs::read(&log)?.len(), clean.len());
    drop(open(&source)?);
    assert!(open(&other).is_err());
    for version in [b"PRIMOW01", b"PRIMOW02"] {
        let mut legacy = vec![0; saved.len()];
        legacy[..8].copy_from_slice(version);
        fs::write(&log, &legacy)?;
        assert!(open(&source).is_err());
        assert!(create().is_err());
        assert_eq!(fs::read(&log)?, legacy);
    }
    for file in [source, log, other] {
        fs::remove_file(file)?;
    }
    fs::remove_dir(root)?;
    Ok(())
}

#[test]
fn acknowledged_prefix_survives_interrupted_append_and_header_repair() -> io::Result<()> {
    let root = env::temp_dir().join(format!("primocche-append-{}", process::id()));
    fs::create_dir(&root)?;
    let source = root.join("source.bin");
    let log = root.join("source.log");
    let original = [1; 2 * BLOCK];
    fs::write(&source, original)?;
    let ram = 4 * BLOCK as u64;
    let delay = Duration::from_secs(60);
    drop(Group::create_journaled(&source, &log, BLOCK, ram, delay)?);
    let clean = fs::read(&log)?;
    exit_with_journal(&root, 2)?;
    let before = fs::read(&log)?;
    fs::write(&log, &clean)?;
    exit_with_journal(&root, 3)?;
    let after = fs::read(&log)?;
    let open = || Group::journaled(&source, &log, BLOCK, ram, delay);
    let recover = |image: &[u8], first: u8| -> io::Result<()> {
        fs::write(&source, original)?;
        fs::write(&log, image)?;
        drop(open()?);
        drop(open()?);
        assert!(fs::read(&source)? == [[first; BLOCK], [8; BLOCK]].concat());
        Ok(())
    };
    // The third write entered the log but its commit has not started.
    let mut interrupted = after.clone();
    interrupted[..clean.len()].copy_from_slice(&before[..clean.len()]);
    for cut in [before.len(), before.len() + 1, after.len() - 1, after.len()] {
        recover(&interrupted[..cut], 7)?;
    }
    let page = clean.len() / 2;
    let mut one_bad = after.clone();
    one_bad[7] ^= 1; // Accidental PRIMOW02 marker in just one copy.
    recover(&one_bad, 9)?;
    one_bad[page + 7] ^= 1;
    fs::write(&log, &one_bad)?;
    assert!(open().is_err());
    assert!(fs::read(&log)? == one_bad);
    for cut in (0..=clean.len()).step_by(BLOCK) {
        interrupted[..cut].copy_from_slice(&after[..cut]);
        recover(&interrupted, if cut < page { 7 } else { 9 })?;
    }
    for damaged in [0, page] {
        let mut image = after.clone();
        image[damaged..damaged + page].fill(0);
        for cut in (0..=page).step_by(BLOCK) {
            image[damaged..damaged + cut].copy_from_slice(&after[damaged..damaged + cut]);
            recover(&image, 9)?;
        }
    }
    // Even with a valid older head, a newer commitment cannot be discarded
    // because its payload has been truncated or damaged.
    fs::write(&source, original)?;
    let mut skew = after.clone();
    skew[page..2 * page].copy_from_slice(&before[page..2 * page]);
    fs::write(&log, &skew[..before.len()])?;
    assert!(open().is_err());
    skew[before.len() + 9] ^= 1;
    fs::write(&log, &skew)?;
    assert!(open().is_err());
    assert!(fs::read(&source)? == original);
    assert!(fs::read(&log)? == skew);
    fs::remove_file(source)?;
    fs::remove_file(log)?;
    fs::remove_dir(root)
}

#[test]
fn replay_cleanup_can_restart_before_during_and_after_truncation() -> io::Result<()> {
    let root = env::temp_dir().join(format!("primocche-clear-{}", process::id()));
    fs::create_dir(&root)?;
    let source = root.join("source.bin");
    let log = root.join("source.log");
    fs::write(&source, [1; 2 * BLOCK])?;
    let ram = 4 * BLOCK as u64;
    let delay = Duration::from_secs(60);
    drop(Group::create_journaled(&source, &log, BLOCK, ram, delay)?);
    exit_with_journal(&root, 3)?;
    let dirty = fs::read(&log)?;
    let open = || Group::journaled(&source, &log, BLOCK, ram, delay);
    drop(open()?);
    let final_data = [[9; BLOCK], [8; BLOCK]].concat();
    assert!(fs::read(&source)? == final_data);
    let clean = fs::read(&log)?;
    let page = clean.len() / 2;
    let recover = |image: &[u8]| -> io::Result<()> {
        fs::write(&log, image)?;
        drop(open()?);
        assert!(fs::read(&log)? == clean);
        assert!(fs::read(&source)? == final_data);
        Ok(())
    };

    // Reconstruct the intermediate commit written after source sync. The
    // generation between the original and the final empty heads is drained.
    let mut drained = dirty.clone();
    for h in drained[..clean.len()].chunks_exact_mut(page) {
        let generation = u64::from_le_bytes(h[16..24].try_into().unwrap()) + 1;
        h[16..24].copy_from_slice(&generation.to_le_bytes());
        h[40..48].copy_from_slice(&1u64.to_le_bytes());
        let sum = xxhash_rust::xxh3::xxh3_64(&h[..page - 8]);
        h[page - 8..].copy_from_slice(&sum.to_le_bytes());
    }
    let mut publishing = dirty.clone();
    let mut empty = drained[..clean.len()].to_vec();
    for cut in (0..=clean.len()).step_by(BLOCK) {
        publishing[..cut].copy_from_slice(&drained[..cut]);
        recover(&publishing)?;
        empty[..cut].copy_from_slice(&clean[..cut]);
        recover(&empty)?;
    }
    for cut in (clean.len()..=dirty.len()).step_by(BLOCK) {
        recover(&drained[..cut])?;
    }
    fs::remove_file(source)?;
    fs::remove_file(log)?;
    fs::remove_dir(root)
}
