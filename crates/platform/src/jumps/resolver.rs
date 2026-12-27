//! Ask the shell for its grouping identity, including implicit IDs created
//! for unpackaged apps. Private IApplicationResolver2 ABI, see
//! github.com/winsiderss/systeminformer/blob/master/phlib/include/appresolverp.h
//! All calls stay in the disposable STA, never on the taskbar thread.
use crate::util::take;
use std::{ffi::c_void, ptr::null_mut};
use windows::core::*;
use windows::Win32::{
    Foundation::HWND,
    System::Com::*,
    UI::Shell::{IShellItem, SHCreateItemFromParsingName},
};

type Raw = *mut c_void;
type Flag = *mut BOOL;
windows_core::imp::define_interface!(Resolver, ResolverVtbl, 0xde25675a_72de_44b4_9373_05170450c140);
#[repr(C)]
pub struct ResolverVtbl {
    base: IUnknown_Vtbl,
    shortcut: unsafe extern "system" fn(Raw, Raw, *mut PWSTR) -> HRESULT,
    shortcut_object: usize,
    window: unsafe extern "system" fn(Raw, HWND, *mut PWSTR, Flag, Flag, Flag) -> HRESULT,
    process: unsafe extern "system" fn(Raw, u32, *mut PWSTR, Flag, Flag, Flag) -> HRESULT,
    shortcut_for_process: usize,
    shortcut_for_id: usize,
    program: unsafe extern "system" fn(Raw, PCWSTR, *mut Raw, *mut PWSTR) -> HRESULT,
}

impl Resolver {
    pub(super) fn new() -> Option<Self> {
        const CLASS: GUID = GUID::from_u128(0x660b90c8_73a9_4b58_8cae_355b7f55341b);
        unsafe { CoCreateInstance(&CLASS, None, CLSCTX_INPROC_SERVER).ok() }
    }

    fn resolve(call: impl FnOnce(*mut PWSTR) -> HRESULT) -> Option<String> {
        let mut id = PWSTR::null();
        call(&mut id).ok().ok()?;
        let id = take(id);
        (!id.is_empty()).then_some(id)
    }

    pub(super) fn live_window(&self, handle: isize, expected: u32) -> Option<String> {
        let mut pid = 0;
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND(handle as _), Some(&mut pid));
        }
        if pid == 0 || pid != expected {
            return None;
        }
        self.window(handle).or_else(|| self.process(pid))
    }

    pub(super) fn window(&self, handle: isize) -> Option<String> {
        Self::resolve(|out| unsafe { (self.vtable().window)(self.as_raw(), HWND(handle as _), out, null_mut(), null_mut(), null_mut()) })
    }

    pub(super) fn process(&self, pid: u32) -> Option<String> {
        Self::resolve(|out| unsafe { (self.vtable().process)(self.as_raw(), pid, out, null_mut(), null_mut(), null_mut()) })
    }

    pub(super) fn shortcut(&self, file: &str) -> Option<String> {
        let item: IShellItem = unsafe { SHCreateItemFromParsingName(&HSTRING::from(file), None).ok()? };
        Self::resolve(|out| unsafe { (self.vtable().shortcut)(self.as_raw(), item.as_raw(), out) })
    }

    pub(super) fn program(&self, exe: &str) -> Option<String> {
        let path = HSTRING::from(exe);
        let mut shortcut = null_mut();
        let id = Self::resolve(|out| unsafe { (self.vtable().program)(self.as_raw(), PCWSTR(path.as_ptr()), &mut shortcut, out) });
        if !shortcut.is_null() {
            drop(unsafe { IShellItem::from_raw(shortcut) });
        }
        id
    }
}

pub(super) fn shortcut_target(file: &str) -> Option<String> {
    use windows::Win32::{Storage::EnhancedStorage::PKEY_Link_TargetParsingPath, UI::Shell::IShellItem2};
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(file), None).ok()?;
        item.GetString(&PKEY_Link_TargetParsingPath).ok().map(take)
    }
}
