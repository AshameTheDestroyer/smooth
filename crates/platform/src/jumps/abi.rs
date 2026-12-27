//! Read-only Windows 11 extension to IApplicationDocumentLists. These IIDs and slot
//! layouts are not a public contract. Only probe the known interfaces in the short-lived
//! helper. Reference: Open-Shell, Src/StartMenu/StartMenuDLL/JumpLists.cpp.
use std::ffi::c_void;
use windows::core::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::{
    Common::{IObjectArray, IObjectCollection},
    DestinationList,
};

type Raw = *mut c_void;
type Out = *mut Raw;

#[repr(C)]
#[derive(Default)]
struct Category {
    kind: i32,
    data: usize, // allocated PWSTR for custom groups, integer for a known category
    count: i32,
    reserved: [i32; 32],
}

windows_core::imp::define_interface!(Categories, CategoriesVtbl, 0x507101cd_f6ad_46c8_8e20_eeb9e6bac47f);
#[repr(C)]
pub struct CategoriesVtbl {
    base: IUnknown_Vtbl,
    unused0: usize,
    set_app: unsafe extern "system" fn(Raw, PCWSTR) -> HRESULT,
    unused2: usize,
    count: unsafe extern "system" fn(Raw, *mut u32) -> HRESULT,
    get: unsafe extern "system" fn(Raw, u32, i32, *mut Category) -> HRESULT,
    unused5: usize,
    objects: unsafe extern "system" fn(Raw, u32, *const GUID, Out) -> HRESULT,
}

windows_core::imp::define_interface!(Automatic, AutomaticVtbl, 0xe9c5ef8d_fd41_4f72_ba87_eb03bad5817c);
#[repr(C)]
pub struct AutomaticVtbl {
    base: IUnknown_Vtbl,
    init: unsafe extern "system" fn(Raw, PCWSTR, PCWSTR, PCWSTR) -> HRESULT,
    unused1: usize,
    list: unsafe extern "system" fn(Raw, i32, u32, u32, *const GUID, Out) -> HRESULT,
}

unsafe fn collection(call: impl FnOnce(*const GUID, Out) -> HRESULT) -> Option<IObjectArray> {
    let mut p = std::ptr::null_mut();
    call(&IObjectCollection::IID, &mut p).ok().ok()?;
    if p.is_null() {
        return None;
    }
    IObjectCollection::from_raw(p).cast().ok()
}

#[repr(i32)]
#[derive(Clone, Copy)]
pub(super) enum List {
    Pinned = 0,
    Recent = 1,
    Frequent = 2,
}

pub(super) fn automatic(id: &HSTRING, kind: List) -> Option<IObjectArray> {
    const CLASS: GUID = GUID::from_u128(0xf0ae1542_f497_484b_a175_a20db09144ba);
    unsafe {
        let a: Automatic = CoCreateInstance(&CLASS, None, CLSCTX_INPROC_SERVER).ok()?;
        (a.vtable().init)(a.as_raw(), PCWSTR(id.as_ptr()), PCWSTR::null(), PCWSTR::null()).ok().ok()?;
        collection(|iid, out| (a.vtable().list)(a.as_raw(), kind as i32, 64, 1, iid, out))
    }
}

pub(super) enum Group {
    Named(String, IObjectArray),
    Frequent,
    Recent,
    Tasks(IObjectArray),
}

pub(super) fn groups(id: &HSTRING) -> Result<Vec<Group>> {
    unsafe {
        let c: Categories = CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        (c.vtable().set_app)(c.as_raw(), PCWSTR(id.as_ptr())).ok()?;
        let mut count = 0;
        (c.vtable().count)(c.as_raw(), &mut count).ok()?;
        let mut groups = vec![];
        for i in 0..count.min(12) {
            let mut info = Category::default();
            if (c.vtable().get)(c.as_raw(), i, 1, &mut info).is_err() {
                continue;
            }
            let objects = || collection(|iid, out| (c.vtable().objects)(c.as_raw(), i, iid, out));
            match info.kind {
                0 => {
                    let title = crate::util::take(PWSTR(info.data as *mut u16));
                    if let Some(items) = objects() {
                        groups.push(Group::Named(title, items))
                    }
                }
                1 if info.data as u32 == 1 => groups.push(Group::Frequent),
                1 if info.data as u32 == 2 => groups.push(Group::Recent),
                2 => {
                    if let Some(items) = objects() {
                        groups.push(Group::Tasks(items))
                    }
                }
                _ => {}
            }
        }
        Ok(groups)
    }
}
