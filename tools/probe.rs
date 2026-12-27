// Run as a normal user. Only the volume lock in remount.ps1 needs elevation.
use std::{env, fs::OpenOptions, io, os::windows::fs::OpenOptionsExt, path::Path};

const BLOCK: usize = 4096;
#[repr(align(4096))]
struct Aligned<const N: usize>([u8; N]);
#[path = "../src/cache.rs"]
#[allow(dead_code)]
mod cache;

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    let name = Path::new(&args[2]);
    let before = args[1] == "before";
    let file = OpenOptions::new()
        .read(true)
        .write(before)
        .create_new(before)
        .custom_flags(0x20000000)
        .share_mode(0)
        .open(name)?;
    let mut data = Aligned([0; BLOCK]);
    let expected = |key: u64| ((key * 19 + 7) % 251) as u8;
    if before {
        let ssd = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .custom_flags(0x24000000)
            .share_mode(0)
            .open(env::temp_dir().join(format!("primocche-check-{}.tmp", std::process::id())))?;
        let mut layers = cache::Cache::layers(file, Some(ssd), BLOCK, 64 * 4096, 1024 * 4096)?;
        for k in 0..1024 {
            layers.write(k, &Aligned([0; BLOCK]))?;
            assert!(!layers.read(k, &mut data)?);
            assert!(layers.read(k, &mut data)?);
        }
        for k in 0..1024 {
            let key = k * 197 % 1024;
            layers.write(key, &Aligned([expected(key); BLOCK]))?;
            assert!(!layers.read(key, &mut data)?);
            assert_eq!(data.0, [expected(key); BLOCK]);
        }
        layers.source.sync_all()?;
        println!("L1 + L2, write-around, 1024 overwrites verified, source flush complete");
    } else {
        assert_eq!(file.metadata()?.len(), 1024 * 4096);
        for k in 0..1024 {
            cache::read_block(&file, k, &mut data)?;
            assert_eq!(data.0, [expected(k); BLOCK]);
        }
        println!("1024/1024 source blocks verified without cache");
    }
    Ok(())
}
