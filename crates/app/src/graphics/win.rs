//! Opens the graphics cards ahead of time.

use std::sync::mpsc::{Receiver, channel};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Graphics::Dxgi::IDXGIFactory1;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCSTR, PCWSTR, s, w};

type Any = unsafe extern "system" fn() -> isize;
type CreateFactory = unsafe extern "system" fn(*const GUID, *mut *mut std::ffi::c_void) -> HRESULT;
type CreateDevice = unsafe extern "system" fn(
    *mut std::ffi::c_void,
    D3D_FEATURE_LEVEL,
    *const GUID,
    *mut *mut std::ffi::c_void,
) -> HRESULT;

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
