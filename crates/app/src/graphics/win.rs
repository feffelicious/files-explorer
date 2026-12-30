//! Opens the graphics cards ahead of time, and does what winit does not do for the window.

use std::sync::mpsc::{Receiver, channel};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Graphics::Dxgi::IDXGIFactory1;
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GCLP_HICON, GCLP_HICONSM, GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR,
    LoadImageW, PostMessageW, SM_CXICON, SM_CXSMICON, SendMessageW, SetClassLongPtrW, WM_CLOSE,
    WM_ENDSESSION, WM_SETICON,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCSTR, PCWSTR, s, w};

type Any = unsafe extern "system" fn() -> isize;
type CreateFactory = unsafe extern "system" fn(*const GUID, *mut *mut std::ffi::c_void) -> HRESULT;
type CreateDevice = unsafe extern "system" fn(
    *mut std::ffi::c_void,
    D3D_FEATURE_LEVEL,
    *const GUID,
    *mut *mut std::ffi::c_void,
) -> HRESULT;

/// Closes the window when Windows ends the app: before an installer replaces the
/// program, and when the user signs out. winit ignores that. Call it on the thread
/// of the window.
pub fn close_when_asked(window: isize) {
    // SAFETY: the function stays where it is, and gets no data of ours.
    let _ = unsafe { SetWindowSubclass(HWND(window as *mut _), Some(listen), 1, 0) };
}

unsafe extern "system" fn listen(
    window: HWND,
    message: u32,
    really: WPARAM,
    why: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    // SAFETY: both get what Windows passed on, and the window exists while it gets messages.
    unsafe {
        if message == WM_ENDSESSION && really.0 != 0 {
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        DefSubclassProc(window, message, really, why)
    }
}

/// Shows the icon of the program file in the title bar and in the taskbar, each in the
/// size that they need, so that nothing is made larger or smaller.
pub fn set_icon(window: isize) {
    let window = HWND(window as *mut _);
    for (which, class, side) in [(ICON_SMALL, GCLP_HICONSM, SM_CXSMICON), (ICON_BIG, GCLP_HICON, SM_CXICON)] {
        // SAFETY: `build.rs` gives the icon the number 1. The window may use it for as
        // long as it is open, so it is never thrown away.
        unsafe {
            let size = GetSystemMetrics(side);
            let program = GetModuleHandleW(None).unwrap_or_default();
            let name = PCWSTR(std::ptr::without_provenance(1));
            if let Ok(icon) = LoadImageW(Some(program.into()), name, IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            {
                let (which, icon) = (WPARAM(which as usize), LPARAM(icon.0 as isize));
                // The taskbar asks the window, but takes the one of its class if the
                // window is too busy to answer. winit gives the class none.
                SetClassLongPtrW(window, class, icon.0);
                SendMessageW(window, WM_SETICON, Some(which), Some(icon));
            }
        }
    }
}

/// Looks up a function that would otherwise make Windows load the library at
/// every start, also for the helper, and from the app's own folder first.
fn function(library: PCWSTR, name: PCSTR) -> Option<Any> {
    // SAFETY: both texts end in a zero, and the library is never unloaded.
    unsafe { GetProcAddress(LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?, name) }
}

/// Opens every graphics card, each in a thread of its own. Calls `each` with
/// the name of one that is open, and `done` when all are.
///
/// wgpu opens them one after the other. Windows has only one device per card in a
/// process, so while these exist, wgpu gets them at once.
pub fn open_all(
    each: impl Fn(String) + Send + Sync + 'static,
    done: impl FnOnce() + Send + 'static,
) -> Receiver<ID3D12Device> {
    let (send, receive) = channel();
    std::thread::spawn(move || {
        let (Some(factory), Some(device)) = (
            function(w!("dxgi.dll"), s!("CreateDXGIFactory1")),
            function(w!("d3d12.dll"), s!("D3D12CreateDevice")),
        ) else {
            return;
        };
        // SAFETY: these are the signatures of the two functions.
        let (create_factory, create_device) = unsafe {
            (
                std::mem::transmute::<Any, CreateFactory>(factory),
                std::mem::transmute::<Any, CreateDevice>(device),
            )
        };
        let mut raw = std::ptr::null_mut();
        // SAFETY: on success the pointer is an owned reference of the type asked for.
        let factory = unsafe {
            if create_factory(&IDXGIFactory1::IID, &mut raw).is_err() || raw.is_null() {
                return;
            }
            IDXGIFactory1::from_raw(raw)
        };
        std::thread::scope(|threads| {
            // SAFETY: the factory is valid, and the list ends with an error.
            for card in (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()) {
                let (send, each) = (send.clone(), &each);
                threads.spawn(move || {
                    // SAFETY: the card is valid.
                    let name = unsafe { card.GetDesc1() }.map_or(String::new(), |d| {
                        let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                        String::from_utf16_lossy(&d.Description[..end])
                    });
                    let mut raw = std::ptr::null_mut();
                    // SAFETY: the card is valid, and on success the pointer is an
                    // owned reference of the type asked for.
                    unsafe {
                        let card = card.cast::<IUnknown>().map_or(std::ptr::null_mut(), |c| c.into_raw());
                        let result =
                            create_device(card, D3D_FEATURE_LEVEL_11_0, &ID3D12Device::IID, &mut raw);
                        if !card.is_null() {
                            drop(IUnknown::from_raw(card));
                        }
                        if result.is_ok() && !raw.is_null() {
                            each(name);
                            let _ = send.send(ID3D12Device::from_raw(raw));
                        }
                    }
                });
            }
        });
        done();
    });
    receive
}
