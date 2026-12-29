//! Starting the helper with administrator rights, and the pipes between the two.
//!
//! Neither side trusts the pipe's name alone. The app checks that the process
//! at the other end is the one it started, and the helper that it is the same
//! program as itself, with the process number it was given.

use crate::{HELPER, Session};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_PIPE_CONNECTED, HANDLE, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, SECURITY_IDENTIFICATION,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// How long the helper may take to report after the user has agreed. Virus
/// scanners like to look at a program that starts with administrator rights.
const PATIENCE: Duration = Duration::from_secs(30);

/// Enough for a few pieces, so that neither side has to wait for the other all the time.
const PIPE_BYTES: u32 = 1 << 20;

/// With the zero at the end that Windows expects.
fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Whether [`start_helper`] failed because the user said no.
pub fn was_declined(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_CANCELLED as i32)
}

/// Asks for administrator rights and starts the helper. `window` is the handle
/// of the window that asks, so that Windows shows its question in front of it.
pub fn start_helper(window: isize) -> io::Result<Session> {
    let id = random_id()?;
    let [command_name, reply_name] = pipe_names(&id);
    let commands = create_pipe(&command_name, PIPE_ACCESS_OUTBOUND)?;
    let replies = create_pipe(&reply_name, PIPE_ACCESS_INBOUND)?;
    // SAFETY: takes no arguments.
    let me = unsafe { GetCurrentProcessId() };
    let helper = run_as_admin(window, &format!("{HELPER} {id} {me}"))?;

    let start = Instant::now();
    let connected = std::thread::scope(|s| {
        let (send, receive) = channel();
        s.spawn(|| {
            let send = send;
            let _ = send.send(connect(&commands).and_then(|()| connect(&replies)));
        });
        loop {
            match receive.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("no answer")),
                Err(RecvTimeoutError::Timeout) => {}
            }
            // SAFETY: the handle is open.
            let ended = unsafe { WaitForSingleObject(helper.as_raw_handle() as _, 0) } == WAIT_OBJECT_0;
            if ended || start.elapsed() > PATIENCE {
                // Connecting from here ends the wait in the other thread.
                let _ = (open_pipe(&command_name, false), open_pipe(&reply_name, true));
                let why = if ended { "the helper ended early" } else { "the helper does not answer" };
                return Err(io::Error::new(io::ErrorKind::TimedOut, why));
            }
        }
    });
    connected?;
    // SAFETY: the handle is open.
    let expected = unsafe { GetProcessId(helper.as_raw_handle() as _) };
    for pipe in [&commands, &replies] {
        let mut found = 0;
        // SAFETY: the handle is open and `found` is valid for writing.
        check(unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle() as _, &mut found) })?;
        if expected == 0 || found != expected {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "another program took the helper's place",
            ));
        }
    }
    Ok(Session::new(commands, replies))
}

/// What a process started with [`HELPER`] does, given the arguments after it.
/// Returns when the app has ended.
pub fn helper_main(arguments: &[String]) -> io::Result<()> {
    // Nothing next to the program may be loaded into this process.
    // SAFETY: takes a constant only.
    check(unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) })?;
    let refuse = |why| Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    let [id, app] = arguments else { return refuse("wrong arguments") };
    let (true, Ok(app)) = (is_id(id), app.parse::<u32>()) else { return refuse("wrong arguments") };
    let [commands, replies] = pipe_names(id);
    let (commands, replies) = (open_pipe(&commands, false)?, open_pipe(&replies, true)?);
    for pipe in [&commands, &replies] {
        let mut server = 0;
        // SAFETY: the handle is open and `server` is valid for writing.
        check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle() as _, &mut server) })?;
        if server != app {
            return refuse("the pipe belongs to another process");
        }
    }
    // SAFETY: takes no arguments.
    if program_of(app)? != program_of(unsafe { GetCurrentProcessId() })? {
        return refuse("started by another program");
    }
    crate::serve(commands, replies, |drive, sink| {
        crate::scan_volume(&fx_volume::Source::new(&format!("{drive}:")), sink)
    })
}

fn random_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: `bytes` is valid for the length given. The system's own generator needs no handle.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!("no random numbers: {status:#x}")));
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn is_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Two, because reading from a pipe would hold up writing to it.
fn pipe_names(id: &str) -> [String; 2] {
    ["commands", "replies"].map(|which| format!(r"\\.\pipe\files-explorer-{id}-{which}"))
}

fn create_pipe(name: &str, direction: u32) -> io::Result<File> {
    // Only the user who runs the app, and administrators, in case the helper
    // has to run as one of those.
    let rights = wide("D:P(A;;GA;;;OW)(A;;GA;;;BA)");
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the string ends in a zero, and `descriptor` is valid for writing.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    })?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.cast(),
        bInheritHandle: 0,
    };
    let name = wide(name);
    // SAFETY: the name ends in a zero, and the attributes are complete and outlive the call.
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            direction | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BYTES,
            PIPE_BYTES,
            0,
            &attributes,
        )
    };
    let result = if handle as isize == -1 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: the handle is new and belongs to nobody else.
        Ok(unsafe { File::from_raw_handle(handle as _) })
    };
    // SAFETY: allocated by the conversion above, and not used after this.
    unsafe { LocalFree(descriptor.cast()) };
    result
}

/// Waits for the other side.
fn connect(pipe: &File) -> io::Result<()> {
    // SAFETY: the handle is open, and without OVERLAPPED the call waits.
    match check(unsafe { ConnectNamedPipe(pipe.as_raw_handle() as _, std::ptr::null_mut()) }) {
        // It was quicker.
        Err(e) if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => Ok(()),
        result => result,
    }
}

fn open_pipe(name: &str, write: bool) -> io::Result<File> {
    // Without this, whoever made the pipe could act with the rights of who opens it.
    OpenOptions::new().read(!write).write(write).security_qos_flags(SECURITY_IDENTIFICATION).open(name)
}

/// Both ends of two pipes, the reading one first.
pub fn local_pipes() -> io::Result<((File, File), (File, File))> {
    let [commands, replies] = pipe_names(&random_id()?);
    let command_writer = create_pipe(&commands, PIPE_ACCESS_OUTBOUND)?;
    let reply_reader = create_pipe(&replies, PIPE_ACCESS_INBOUND)?;
    let (command_reader, reply_writer) = (open_pipe(&commands, false)?, open_pipe(&replies, true)?);
    connect(&command_writer)?;
    connect(&reply_reader)?;
    Ok(((command_reader, command_writer), (reply_reader, reply_writer)))
}

/// The full path of a running program.
fn program_of(process: u32) -> io::Result<String> {
    // SAFETY: takes numbers only.
    let handle: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is new and belongs to nobody else.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle as _) };
    let mut name = vec![0u16; 32768];
    let mut len = name.len() as u32;
    // SAFETY: the handle is open, and `name` is valid for the length given.
    check(unsafe {
        QueryFullProcessImageNameW(handle.as_raw_handle() as _, 0, name.as_mut_ptr(), &mut len)
    })?;
    Ok(String::from_utf16_lossy(&name[..len as usize]).to_lowercase())
}

/// Starts this program again with administrator rights. Windows asks the user first.
fn run_as_admin(window: isize, arguments: &str) -> io::Result<OwnedHandle> {
    let program = wide(std::env::current_exe()?);
    let (verb, arguments) = (wide("runas"), wide(arguments));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // The process is needed afterwards, and this thread has no message loop.
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: window as _,
        lpVerb: verb.as_ptr(),
        lpFile: program.as_ptr(),
        lpParameters: arguments.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // Windows may use COM to do it, and wants to have it ready on this thread.
    // SAFETY: the first argument has to be null. Undone below.
    let com = unsafe {
        CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32)
    };
    // SAFETY: the structure is complete, and its strings end in a zero and outlive the call.
    let started = check(unsafe { ShellExecuteExW(&mut info) });
    if com >= 0 {
        // SAFETY: goes with the successful call above, on the same thread.
        unsafe { CoUninitialize() };
    }
    started?;
    if info.hProcess.is_null() {
        return Err(io::Error::other("Windows did not start the helper"));
    }
    // SAFETY: asked for with SEE_MASK_NOCLOSEPROCESS, so it is ours to close.
    Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess as _) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn pipes_carry_data_and_know_who_is_there() {
        let id = random_id().unwrap();
        assert!(is_id(&id) && id != random_id().unwrap());
        assert!(!is_id("0") && !is_id(&id.to_uppercase().replace('0', "G")) && !is_id(&format!("{id}0")));
        let name = &pipe_names(&id)[0];
        let mut server = create_pipe(name, PIPE_ACCESS_OUTBOUND).unwrap();
        assert!(create_pipe(name, PIPE_ACCESS_OUTBOUND).is_err(), "a name can be taken only once");
        let mut client = open_pipe(name, false).unwrap();
        connect(&server).unwrap();
        let (mut a, mut b) = (0, 0);
        // SAFETY: both handles are open, and the numbers valid for writing.
        unsafe {
            check(GetNamedPipeClientProcessId(server.as_raw_handle() as _, &mut a)).unwrap();
            check(GetNamedPipeServerProcessId(client.as_raw_handle() as _, &mut b)).unwrap();
        }
        assert_eq!((a, b), (std::process::id(), std::process::id()));
        server.write_all(b"hello").unwrap();
        drop(server);
        let mut text = String::new();
        // The end of the pipe looks like the end of a file.
        client.read_to_string(&mut text).unwrap();
        assert_eq!(text, "hello");
    }

    #[test]
    fn programs_have_a_path() {
        let me = std::env::current_exe().unwrap().to_string_lossy().to_lowercase();
        let found = program_of(std::process::id()).unwrap();
        assert_eq!(found.rsplit('\\').next(), me.rsplit('\\').next());
    }

    #[test]
    fn a_helper_refuses_strangers() {
        let me = std::process::id().to_string();
        let id = random_id().unwrap();
        assert!(helper_main(&[]).is_err());
        assert!(helper_main(&["../../x".into(), me.clone()]).is_err());
        assert!(helper_main(&[id.clone(), me.clone()]).is_err(), "there is no such pipe");
        let [commands, replies] = pipe_names(&id);
        let _pipes = (
            create_pipe(&commands, PIPE_ACCESS_OUTBOUND).unwrap(),
            create_pipe(&replies, PIPE_ACCESS_INBOUND).unwrap(),
        );
        // Process 4 is Windows itself.
        assert_eq!(helper_main(&[id, "4".into()]).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
