//! Lets go of a drive that is about to be taken out.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation as devices;

/// Calls `close` when someone wants to take out the drive that a file is on, or
/// has done so. As long as anything on it is open, Windows refuses that.
pub(crate) struct Removal {
    registration: devices::HCMNOTIFICATION,
    /// Only Windows uses this, from any thread.
    _close: Box<Close>,
}

type Close = Box<dyn Fn() + Send + Sync>;

// SAFETY: the registration is only a name for something that Windows keeps.
unsafe impl Send for Removal {}
// SAFETY: a shared one offers nothing.
unsafe impl Sync for Removal {}

impl Removal {
    pub fn of(file: &File, close: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        let close: Box<Close> = Box::new(Box::new(close));
        let filter = devices::CM_NOTIFY_FILTER {
            cbSize: size_of::<devices::CM_NOTIFY_FILTER>() as u32,
            FilterType: devices::CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE,
            u: devices::CM_NOTIFY_FILTER_0 {
                DeviceHandle: devices::CM_NOTIFY_FILTER_0_1 { hTarget: file.as_raw_handle() as _ },
            },
            ..Default::default()
        };
        let mut registration = std::ptr::null_mut();
        // SAFETY: the filter is complete, and `close` stays where it is until the registration ends.
        let failed = unsafe {
            let context = std::ptr::from_ref::<Close>(&close).cast();
            devices::CM_Register_Notification(&filter, context, Some(tell), &mut registration)
        };
        if failed != 0 {
            return Err(io::Error::other(format!("no word of removal, reason {failed}")));
        }
        Ok(Self { registration, _close: close })
    }
}

impl Drop for Removal {
    fn drop(&mut self) {
        // SAFETY: it was registered. This waits until nobody uses `close` any more.
        unsafe { devices::CM_Unregister_Notification(self.registration) };
    }
}

unsafe extern "system" fn tell(
    _: devices::HCMNOTIFICATION,
    context: *const core::ffi::c_void,
    action: devices::CM_NOTIFY_ACTION,
    _: *const devices::CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    if matches!(
        action,
        devices::CM_NOTIFY_ACTION_DEVICEQUERYREMOVE
            | devices::CM_NOTIFY_ACTION_DEVICEREMOVEPENDING
            | devices::CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE
    ) {
        // SAFETY: this is what was given to Windows, and it is still there.
        let close = unsafe { &*context.cast::<Close>() };
        close();
    }
    0
}

#[cfg(test)]
mod tests {
    use crate::Source;
    use crate::journal::{Follower, Problem, start};
    use crate::walk::walk;
    use crate::watch::Watch;
    use crate::win::wide;
    use std::fs::File;
    use std::path::Path;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation as devices;

    /// Asks everyone who uses a disk to let go, as "Safely remove" does. Gives
    /// who does not want to.
    fn take_out(disk: &str) -> Result<(), String> {
        let id = wide(disk.as_ref());
        let mut node = 0;
        let (mut kind, mut who) = (0, [0u16; 260]);
        // SAFETY: `id` ends in a zero, and the others are valid for what is written to them.
        let (found, taken) = unsafe {
            let found = devices::CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0);
            let (who, room) = (who.as_mut_ptr(), who.len() as u32);
            (found, devices::CM_Query_And_Remove_SubTreeW(node, &mut kind, who, room, 0))
        };
        assert_eq!(found, 0, "there is no {disk}");
        let who = String::from_utf16_lossy(who.split(|&c| c == 0).next().unwrap());
        if taken == 0 { Ok(()) } else { Err(format!("result {taken}, veto {kind} by '{who}'")) }
    }

    /// Needs a disk that can go: `FX_DISK` is its device ID, `FX_DRIVE` the letter of a drive on it.
    #[test]
    #[ignore = "takes out a disk"]
    fn a_drive_that_is_followed_can_be_taken_out() {
        let [disk, letter] = ["FX_DISK", "FX_DRIVE"].map(|name| std::env::var(name).unwrap());
        let (source, root) = (Source::new(&format!("{letter}:")), format!("{letter}:\\"));
        let follow = || {
            let mut by_journal = Follower::open(&source, start(&source).unwrap()).unwrap();
            by_journal.read().unwrap();
            let watch = Watch::start(Path::new(&root)).unwrap();
            let mut by_folder = watch.follow(walk(Path::new(&root), 2).unwrap().known.unwrap());
            by_folder.read().unwrap();
            (by_journal, by_folder)
        };
        // This is what followers would do if nobody told them.
        let volume = source.open().unwrap();
        println!("While the volume is open: {}", take_out(&disk).expect_err("the volume is still open"));
        drop(volume);
        let path = format!("{root}in-use");
        let file = File::create(&path).unwrap();
        let _followers = follow();
        let refused = take_out(&disk).expect_err("a file is still open");
        println!("While a file is open: {refused}");
        drop(file);
        // It is still there, so that it can be followed again.
        let (mut by_journal, mut by_folder) = follow();
        take_out(&disk).unwrap();
        assert!(!Path::new(&path).exists());
        assert_eq!(Problem::of(&by_journal.read().unwrap_err()), Some(Problem::Removed));
        let end = loop {
            if let Err(e) = by_folder.read() {
                break e;
            }
        };
        assert_eq!(Problem::of(&end), Some(Problem::Removed), "{end}");
    }
}
