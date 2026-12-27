#[cfg(not(test))]
use super::data_dir;
use super::{Spec, drives, legacy};
use std::{collections::BTreeMap, fs, io, ptr::null_mut};
use windows_sys::Win32::{
    Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetVolumeInformationW,
        GetVolumeNameForVolumeMountPointW,
    },
    System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    },
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub type Volumes = BTreeMap<String, [String; 5]>;

pub fn local_service_installed() -> bool {
    let key = wide(r"SYSTEM\CurrentControlSet\Services\PrimoccheReadCache");
    let mut value = [0u16; 512];
    let mut bytes = std::mem::size_of_val(&value) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            wide("ImagePath").as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    status == 0
        && String::from_utf16_lossy(&value)
            .trim_end_matches('\0')
            .ends_with("\" --local")
}

pub fn volume_id(root: &str) -> Option<String> {
    let mut name = [0u16; 64];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(wide(root).as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    (ok != 0).then(|| {
        String::from_utf16_lossy(&name)
            .trim_end_matches('\0')
            .to_owned()
    })
}

pub fn volumes() -> Volumes {
    let mut info = Volumes::new();
    for root in drives() {
        let mut label = [0u16; 261];
        let mut fs = [0u16; 32];
        let (mut total, mut free, mut sectors, mut bytes) = (0, 0, 0, 0);
        let path = wide(&root);
        let ptr = path.as_ptr();
        let ok = unsafe {
            GetVolumeInformationW(
                ptr,
                label.as_mut_ptr(),
                label.len() as u32,
                null_mut(),
                null_mut(),
                null_mut(),
                fs.as_mut_ptr(),
                fs.len() as u32,
            ) != 0
                && GetDiskFreeSpaceExW(ptr, &mut free, &mut total, null_mut()) != 0
                && GetDiskFreeSpaceW(ptr, &mut sectors, &mut bytes, null_mut(), null_mut()) != 0
        };
        if ok {
            let text = |buf: &[u16]| {
                String::from_utf16_lossy(buf)
                    .trim_end_matches('\0')
                    .to_owned()
            };
            let gib = |n: u64| format!("{:.2} GiB", n as f64 / (1u64 << 30) as f64);
            let name = format!("{} ({})", text(&label), &root[..2]);
            info.insert(
                root,
                [
                    name,
                    text(&fs),
                    gib(total),
                    gib(free),
                    format!("{} KiB", sectors * bytes / 1024),
                ],
            );
        }
    }
    info
}

#[cfg(test)]
pub(super) fn data_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("primocche-groups-{}", std::process::id()))
}

pub fn load() -> io::Result<Vec<Spec>> {
    match fs::read(data_dir().join("groups.json")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(legacy().into_iter().collect()),
        other => Ok(serde_json::from_slice(&other?)?),
    }
}

// Only change this application's HKCU value on an explicit change of the login option.
fn startup(enable: bool) -> io::Result<()> {
    let path = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("PrimoccheFileLab");
    let code = if enable {
        let command = wide(&format!(
            "\"{}\" --login",
            std::env::current_exe()?.display()
        ));
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * 2) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, path.as_ptr(), name.as_ptr()) }
    };
    if code == 0 || !enable && code == 2 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

pub fn store(old: &[Spec], new: &[Spec]) -> io::Result<()> {
    let dir = data_dir();
    fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("groups-{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec_pretty(new)?)?;
    let login = |groups: &[Spec]| groups.iter().any(|s| s.any_prefetch() && s.login);
    let changed = login(old) != login(new);
    if changed && let Err(e) = startup(login(new)) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, dir.join("groups.json")) {
        let _ = fs::remove_file(tmp);
        if changed {
            startup(login(old))?;
        }
        return Err(e);
    }
    Ok(())
}
