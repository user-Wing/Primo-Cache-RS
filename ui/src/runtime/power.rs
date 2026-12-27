use super::Command;
use std::{
    ffi::c_void,
    io,
    sync::{Mutex, OnceLock, Weak, mpsc},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        Power::{DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification},
        Threading::GetSystemTimes,
    },
    UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMSUSPEND},
};

pub(super) fn idle(last: &mut Option<(u64, u64)>) -> bool {
    let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return false;
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    let total = ticks(kernel) + ticks(user);
    let idle = ticks(idle);
    let Some((prev, then)) = last.replace((idle, total)) else {
        return false;
    };
    total > then && idle.saturating_sub(prev) * 100 >= (total - then) * 80
}

// One process-lifetime notification. Never let a callback retain a task or a raw pointer to it.
type Client = Weak<mpsc::Sender<Command>>;
static CLIENTS: Mutex<Vec<Client>> = Mutex::new(Vec::new());

pub(super) fn subscribe(client: Client) -> io::Result<()> {
    static STATUS: OnceLock<u32> = OnceLock::new();
    let status = *STATUS.get_or_init(|| {
        let mut params = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(notify),
            Context: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                (&raw mut params).cast(),
                &mut handle,
            )
        }
    });
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let mut clients = CLIENTS.lock().unwrap();
    clients.retain(|c| c.strong_count() > 0);
    clients.push(client);
    Ok(())
}

unsafe extern "system" fn notify(_: *const c_void, event: u32, _: *const c_void) -> u32 {
    if event == PBT_APMSUSPEND
        && let Ok(clients) = CLIENTS.lock()
    {
        let (reply, acks) = mpsc::channel();
        for tx in clients.iter().filter_map(Weak::upgrade) {
            let _ = tx.send(Command::Suspend(reply.clone()));
        }
        drop(clients);
        drop(reply);
        // Windows may suspend the process at any time. Do not hold up the OS on a stalled disk.
        let deadline = Instant::now() + Duration::from_secs(1);
        while acks
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
        {}
    }
    0
}
