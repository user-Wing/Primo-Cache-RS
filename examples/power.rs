//! Write acknowledged data into new, isolated files. A controller observes
//! the acknowledgement and interrupts the guest before either cache drains.
use primocche_rs::{Aligned, BLOCK, group::Group, split::Split};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    thread,
    time::Duration,
};

const PAGES: usize = 64;
const BATCH: usize = 16 * BLOCK;
const SIZE: usize = 32 * BATCH;
const RAM: u64 = (128 * BLOCK) as u64;
const DELAY: Duration = Duration::from_secs(600);

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    let [_, action, first, second, tier] = args.as_slice() else {
        panic!("usage: power arm|recover source-directory split-directory cache-directory")
    };
    let source = Path::new(first).join("journal-source.bin");
    let log = Path::new(tier).join("journal.log");
    let target = Path::new(second).join("split-source.bin");
    let cache = Path::new(tier).join("split-cache.bin");
    match action.as_str() {
        "arm" => {
            let f = fs::File::create_new(&source)?;
            f.set_len((PAGES * BLOCK) as u64)?;
            f.sync_all()?;
            drop(f);
            let mut group = Group::create_journaled(&source, &log, BLOCK, RAM, DELAY)?;
            let mut split = Split::create(&target, &cache, SIZE as u64, (SIZE / 2) as u64)?;
            for i in 0..80 {
                group.write(0, (i % PAGES) as u64, &[(i + 1) as u8; BLOCK])?;
            }
            let mut buf = Aligned([0; BATCH]);
            for i in 0..SIZE / BATCH {
                for (j, page) in buf.0.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
                    page.fill((i * 17 + j + 1) as u8);
                }
                assert_eq!(split.append(&buf.0, 1, 1)?, (BATCH / 2) as u64);
            }
            assert_eq!(group.stats()[0].dirty, PAGES);
            assert_eq!(split.dirty(), (SIZE / 2) as u64);
            println!(
                "ACK journal=80 dirtyPages=64 split=32 dirtyBytes={}",
                split.dirty()
            );
            io::stdout().flush()?;
            thread::sleep(Duration::from_secs(120));
            std::process::exit(2);
        }
        "recover" => {
            let prior = fs::read(&source)?;
            assert_eq!(prior.len(), PAGES * BLOCK);
            assert!(prior.iter().all(|&x| x == 0), "source already drained");
            drop(Group::journaled(&source, &log, BLOCK, RAM, DELAY)?);
            let bytes = fs::read(&source)?;
            assert_eq!(bytes.len(), PAGES * BLOCK);
            for (i, page) in bytes.as_chunks::<BLOCK>().0.iter().enumerate() {
                let value = if i < 16 { i + 65 } else { i + 1 };
                assert!(page.iter().all(|&x| x == value as u8), "journal page {i}");
            }
            println!("Journal verified: 80 writes including 16 replacements, 64 pages replayed");
            let mut split = Split::reopen(&target, &cache)?;
            assert_eq!(split.committed(), SIZE as u64);
            assert_eq!(split.dirty(), (SIZE / 2) as u64);
            let mut buf = vec![0; SIZE + BLOCK];
            let start = buf.as_ptr().align_offset(BLOCK);
            let data = &mut buf[start..start + SIZE];
            split.read_all(data)?;
            for (i, page) in data.as_chunks::<BLOCK>().0.iter().enumerate() {
                let value = (i / 16 * 17 + i % 16 + 1) as u8;
                assert!(page.iter().all(|&x| x == value), "split page {i}");
            }
            split.drain()?;
            drop(split);
            assert!(fs::read(&target)? == data);
            assert_eq!(Split::reopen(&target, &cache)?.dirty(), 0);
            println!("Split verified: 32 batches, 1048576 dirty bytes, 2097152 final bytes");
        }
        _ => panic!("expected arm or recover"),
    }
    Ok(())
}
