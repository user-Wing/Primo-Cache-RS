use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::Path,
};
pub mod cache;
pub mod group;
mod journal;
pub mod split;
pub const BLOCK: usize = 4096;

// Both the file offsets and buffers must satisfy unbuffered I/O alignment.
#[repr(align(4096))]
pub struct Aligned<const N: usize>(pub [u8; N]);

pub fn scratch(dir: &Path, role: &str) -> io::Result<File> {
    let name = format!("primocche-{}-{role}.tmp", std::process::id());
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x04000000;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x20000000;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_DELETE_ON_CLOSE)
        .open(dir.join(name))
}
