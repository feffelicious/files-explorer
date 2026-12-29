//! The only place that calls Windows directly.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::System::IO::DeviceIoControl;

/// Runs a synchronous device control request. Returns the number of bytes written to `output`.
///
/// `output` should be aligned to 8 bytes, which file system requests expect.
pub fn ioctl(file: &File, code: u32, input: &[u32], output: &mut [u8]) -> io::Result<usize> {
    let mut returned = 0u32;
    // SAFETY: the handle is open for the duration of the call, both pointers are
    // valid for the lengths given, and without OVERLAPPED the call does not
    // return until the kernel is done with them.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as _,
            code,
            input.as_ptr().cast(),
            size_of_val(input) as u32,
            output.as_mut_ptr().cast(),
            u32::try_from(output.len()).unwrap_or(u32::MAX),
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(returned as usize) }
}

/// Model and connection of the disk behind a volume, for benchmark reports.
/// The serial number is deliberately not read.
pub fn disk(file: &File) -> io::Result<(String, String)> {
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    let mut out = crate::AlignedBuf::new(4096);
    let n = ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, &[0, 0, 0], out.as_mut())?;
    let d = &out.as_mut()[..n];
    let field = |at: usize| {
        let start = fx_ntfs::u32_at(d, at).filter(|&o| o != 0)? as usize;
        let text = d.get(start..)?.split(|&b| b == 0).next()?;
        Some(String::from_utf8_lossy(text).trim().to_owned())
    };
    let model = [field(12), field(16)].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let bus = match fx_ntfs::u32_at(d, 28) {
        Some(1) => "SCSI".into(),
        Some(7) => "USB".into(),
        Some(8) => "RAID".into(),
        Some(10) => "SAS".into(),
        Some(11) => "SATA".into(),
        Some(14 | 15) => "virtual".into(),
        Some(16) => "Storage Spaces".into(),
        Some(17) => "NVMe".into(),
        other => format!("bus type {other:?}"),
    };
    Ok((model.trim().to_owned(), bus))
}

/// Starts this program again with administrator rights. Windows asks the user first.
pub fn run_as_admin(arguments: &str) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    let program = wide(std::env::current_exe()?.as_os_str());
    let (verb, arguments) = (wide("runas".as_ref()), wide(arguments.as_ref()));
    // SAFETY: all strings end in a zero and outlive the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            program.as_ptr(),
            arguments.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Documented: values above 32 mean success.
    if result as isize > 32 { Ok(()) } else { Err(io::Error::last_os_error()) }
}
