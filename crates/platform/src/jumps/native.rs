//! COM objects never leave the helper's STA. Never turn display names into commands.
use super::{abi, Request, Row};
use crate::util::{reg_u32, take};
use abi::Group;
use smooth_core::jumps::{Section, LIMIT};
use windows::core::*;
use windows::Win32::{
    Foundation::{E_ABORT, PROPERTYKEY},
    Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_AppUserModel_IsDestListSeparator, PKEY_Title},
    System::{
        Com::{StructuredStorage::*, *},
        Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
        SystemServices::SFGAO_FOLDER,
    },
    UI::{
        Shell::{Common::IObjectArray, PropertiesSystem::IPropertyStore, *},
        WindowsAndMessaging::*,
    },
};

pub(super) fn history() -> bool {
    let settings = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
    let policy = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    reg_u32(HKEY_CURRENT_USER, settings, "Start_TrackDocs") != Some(0)
        && [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().all(|key| ["NoRecentDocsHistory", "NoRecentDocsMenu"].iter().all(|name| reg_u32(key, policy, name).unwrap_or(0) == 0))
}

fn prop(store: &IPropertyStore, key: &PROPERTYKEY) -> String {
    unsafe {
        let Ok(mut p) = store.GetValue(key) else { return String::new() };
        let text = PropVariantToStringAlloc(&p).map(take).unwrap_or_default();
        let _ = PropVariantClear(&mut p);
        text
    }
}

fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}')).take(128).collect::<String>().trim().to_owned()
}

pub(super) struct Entry {
    pub row: Row,
    action: Action,
}
enum Action {
    Folder(IShellItem),
    File(IAssocHandler, IDataObject),
    PackageFile(String, IShellItemArray),
    Link(String, String),
    Packaged(String, String),
}
const ACTIVATION: PROPERTYKEY = PROPERTYKEY { fmtid: PKEY_AppUserModel_ID.fmtid, pid: 20 };

fn describe(obj: IUnknown, id: &str, req: &Request, handlers: &mut Handlers) -> Option<(String, String, Action)> {
    unsafe {
        if let Ok(link) = obj.cast::<IShellLinkW>() {
            let store = link.cast::<IPropertyStore>().ok()?;
            let separator = prop(&store, &PKEY_AppUserModel_IsDestListSeparator);
            if separator.eq_ignore_ascii_case("true") || separator == "1" {
                return None;
            }
            let mut title = clean(&prop(&store, &PKEY_Title));
            if title.is_empty() {
                let mut buf = [0u16; 512];
                if link.GetDescription(&mut buf).is_ok() {
                    title = clean(&crate::util::text(&buf));
                }
            }
            let owner = prop(&store, &PKEY_AppUserModel_ID);
            let args = prop(&store, &ACTIVATION);
            if id.contains('!') && id.eq_ignore_ascii_case(&owner) && !args.is_empty() && !title.is_empty() {
                return Some((title, action_key(&owner, &args), Action::Packaged(owner, args)));
            }
            // Ask for the expanded path, without Resolve (which can prompt or search).
            let mut path = vec![0u16; 32768];
            link.GetPath(&mut path, std::ptr::null_mut(), 0).ok()?;
            let path = crate::util::text(&path);
            // Don't invoke the shell link's default verb. It may resolve an entirely
            // different target, select elevation, or consult an installer.
            let mut args = vec![0u16; 32768];
            link.GetArguments(&mut args).ok()?;
            let args = crate::util::text(&args);
            if args.encode_utf16().count() >= 32767 {
                return None;
            }
            if allowed_target(&path, id, req) && !title.is_empty() {
                return Some((title, action_key(&path, &args), Action::Link(path, args)));
            }
            // A shortcut to a document is a destination, not a program.
            if !args.is_empty() || !safe_item(&path) {
                return None;
            }
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(&path), None).ok()?;
            return destination(item, id, req, handlers);
        }
        destination(obj.cast::<IShellItem>().ok()?, id, req, handlers)
    }
}

fn action_key(target: &str, args: &str) -> String {
    format!("{}\0{args}", target.to_ascii_lowercase())
}

type Handlers = std::collections::HashMap<String, Option<IAssocHandler>>;

fn destination(item: IShellItem, id: &str, req: &Request, handlers: &mut Handlers) -> Option<(String, String, Action)> {
    unsafe {
        let title = clean(&take(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?));
        let path = take(item.GetDisplayName(SIGDN_FILESYSPATH).ok()?);
        if title.is_empty() || !safe_item(&path) {
            return None;
        }
        let folder = item.GetAttributes(SFGAO_FOLDER).ok()?.contains(SFGAO_FOLDER);
        if folder && id.eq_ignore_ascii_case(smooth_core::tasks::EXPLORER) {
            return Some((title, path, Action::Folder(item)));
        }
        // A packaged app can support file activation without exposing an
        // executable through Open With. Explicitly bind the original owner.
        if !folder && id.contains('!') && !req.package.is_empty() {
            let array: IShellItemArray = SHCreateShellItemArrayFromShellItem(&item).ok()?;
            return Some((title, path, Action::PackageFile(id.to_owned(), array)));
        }
        let ext = if folder { "Directory".to_owned() } else { std::path::Path::new(&path).extension()?.to_str()?.to_ascii_lowercase() };
        let handler = handlers.entry(ext.clone()).or_insert_with(|| handler_for(&ext, id, req)).as_ref()?;
        let data: IDataObject = item.BindToHandler(None, &BHID_DataObject).ok()?;
        Some((title, path, Action::File(handler.clone(), data)))
    }
}

fn safe_item(path: &str) -> bool {
    // A document can have the same display label as a program or a shortcut.
    // Only accept local filesystem destinations. Do not hand a URL or verb to the shell.
    let p = std::path::Path::new(path);
    if !p.is_absolute() || path.starts_with(r"\\") || path.get(2..).is_none_or(|rest| rest.contains(':')) {
        return false;
    }
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or_default().trim_end().to_ascii_lowercase();
    !matches!(
        ext.as_str(),
        "exe" | "com" | "cmd" | "bat" | "ps1" | "lnk" | "url" | "vbs" | "vbe" | "js" | "jse" | "hta" | "wsf" | "wsh" | "scr" | "msi" | "msp" | "cpl" | "msc" | "reg" | "pif" | "scf"
    )
}

fn handler_for(ext: &str, id: &str, req: &Request) -> Option<IAssocHandler> {
    if ext.is_empty() || ext.len() > 32 {
        return None;
    }
    unsafe {
        let key = if ext == "Directory" { ext.into() } else { format!(".{ext}") };
        let all = SHAssocEnumHandlers(&HSTRING::from(key), ASSOC_FILTER_NONE).ok()?;
        for _ in 0..64 {
            let mut found = [None];
            all.Next(&mut found, None).ok()?;
            let handler = found[0].take()?;
            let Some(name) = handler.GetName().ok().map(take) else {
                continue;
            };
            if allowed_target(&name, id, req) || (id.contains('!') && id.eq_ignore_ascii_case(&name)) {
                return Some(handler);
            }
        }
        None
    }
}

fn allowed_target(path: &str, id: &str, req: &Request) -> bool {
    let path = path.to_ascii_lowercase();
    if path.get(2..).is_none_or(|s| s.contains(':')) || !path.ends_with(".exe") || !std::path::Path::new(&path).is_absolute() || path.starts_with(r"\\") {
        return false;
    }
    let name = path.rsplit('\\').next().unwrap_or("");
    if matches!(name, "cmd.exe" | "powershell.exe" | "pwsh.exe" | "wscript.exe" | "cscript.exe" | "mshta.exe" | "rundll32.exe" | "regsvr32.exe") {
        return false;
    }
    req.targets.iter().any(|known| path.eq_ignore_ascii_case(known))
        || (id.contains('!')
            && !req.package.is_empty()
            && path.contains(r"\windowsapps\")
            && !path.split('\\').any(|part| part == "." || part == "..")
            && std::path::Path::new(&path).starts_with(req.package.to_ascii_lowercase()))
}

fn standard(id: &HSTRING, kind: APPDOCLISTTYPE) -> Option<IObjectArray> {
    unsafe {
        let docs: IApplicationDocumentLists = CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER).ok()?;
        docs.SetAppID(id).ok()?;
        docs.GetList(kind, 24).ok()
    }
}

pub(super) fn read(key: &str, req: &Request, extended: bool) -> Vec<Entry> {
    let id = HSTRING::from(key);
    let history = history();
    let mut result = Vec::new();
    let mut handlers = Handlers::new();
    let mut seen = std::collections::HashSet::new();
    let max_items = reg_u32(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "JumpListItems_Maximum").unwrap_or(12).clamp(1, 48) as usize;
    let automatic = |kind| {
        let list = if extended { abi::automatic(&id, kind) } else { None };
        list.or_else(|| match kind {
            abi::List::Recent => standard(&id, ADLT_RECENT),
            abi::List::Frequent => standard(&id, ADLT_FREQUENT),
            abi::List::Pinned => None,
        })
    };
    let mut add = |section: Section, list: Option<IObjectArray>| {
        let Some(list) = list else { return };
        let count = unsafe { list.GetCount() }.unwrap_or(0);
        let mut added = 0;
        let cap = if matches!(section, Section::Recent | Section::Frequent) { max_items } else { 64 };
        // Leave room for tasks when the app also publishes a long custom section.
        let end = if section == Section::Tasks { LIMIT } else { LIMIT - 24 };
        for i in 0..count.min(128) {
            if added >= cap || result.len() >= end {
                break;
            }
            let Ok(obj) = (unsafe { list.GetAt::<IUnknown>(i) }) else { continue };
            let Some((title, key, action)) = describe(obj, key, req, &mut handlers) else { continue };
            if section != Section::Tasks && !key.is_empty() && !seen.insert(key) {
                continue;
            }
            result.push(Entry { row: (section.clone(), title), action });
            added += 1;
        }
    };
    if extended && history {
        add(Section::Pinned, automatic(abi::List::Pinned));
    }
    let groups = if extended { abi::groups(&id).unwrap_or_default() } else { vec![] };
    if history && groups.is_empty() {
        let list = automatic(abi::List::Recent);
        if list.as_ref().is_some_and(|l| unsafe { l.GetCount() }.unwrap_or(0) > 0) {
            add(Section::Recent, list);
        } else {
            add(Section::Frequent, automatic(abi::List::Frequent));
        }
    }
    for g in groups {
        match g {
            Group::Recent if history => add(Section::Recent, automatic(abi::List::Recent)),
            Group::Frequent if history => add(Section::Frequent, automatic(abi::List::Frequent)),
            Group::Named(name, list) if history => {
                let title = clean(&name);
                add(Section::Custom(if title.starts_with('@') { String::new() } else { title }), Some(list))
            }
            Group::Tasks(list) => add(Section::Tasks, Some(list)),
            _ => {}
        }
    }
    result
}

impl Entry {
    pub fn invoke(&self) -> Result<()> {
        if self.row.0 != Section::Tasks && !history() {
            return Err(Error::from_hresult(E_ABORT));
        }
        unsafe {
            match &self.action {
                Action::File(handler, data) => handler.Invoke(data),
                Action::PackageFile(id, array) => {
                    let manager: IApplicationActivationManager = CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
                    let _ = CoAllowSetForegroundWindow(&manager, None);
                    manager.ActivateForFile(&HSTRING::from(id), array, w!("open")).map(|_| ())
                }
                Action::Folder(item) => {
                    let path = take(item.GetDisplayName(SIGDN_FILESYSPATH)?);
                    if !safe_item(&path) || !std::path::Path::new(&path).is_dir() {
                        return Err(Error::from_hresult(E_ABORT));
                    }
                    let pidl = SHGetIDListFromObject(item)?;
                    let mut info = SHELLEXECUTEINFOW {
                        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                        fMask: SEE_MASK_IDLIST | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
                        lpIDList: pidl.cast(),
                        lpVerb: w!("open"),
                        nShow: SW_SHOWNORMAL.0,
                        ..Default::default()
                    };
                    let result = ShellExecuteExW(&mut info);
                    CoTaskMemFree(Some(pidl.cast()));
                    result
                }
                Action::Packaged(id, args) => {
                    let manager: IApplicationActivationManager = CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
                    let _ = CoAllowSetForegroundWindow(&manager, None);
                    manager.ActivateApplication(&HSTRING::from(id), &HSTRING::from(args), AO_NONE).map(|_| ())
                }
                Action::Link(path, args) => {
                    use std::os::windows::process::CommandExt;
                    let exe = std::path::Path::new(path);
                    if !exe.is_file() {
                        return Err(Error::from_hresult(E_ABORT));
                    }
                    let mut cmd = std::process::Command::new(exe);
                    cmd.raw_arg(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
                    if let Some(dir) = exe.parent() {
                        cmd.current_dir(dir);
                    }
                    cmd.spawn().map(|_| ()).map_err(|_| Error::from_hresult(E_ABORT))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unregistered_app_can_supply_a_task_only_for_its_own_program() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            {
                let path = std::env::current_exe().unwrap();
                let mut req = Request::default();
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(&HSTRING::from(path.as_os_str())).unwrap();
                link.SetDescription(w!("Open a draft")).unwrap();
                link.SetArguments(w!("--new-draft")).unwrap();
                let mut handlers = Handlers::new();
                let id = "Example.Unregistered";
                assert!(describe(link.cast().unwrap(), id, &req, &mut handlers).is_none());
                req.targets.push(path.to_string_lossy().into_owned());
                let (title, _, action) = describe(link.cast().unwrap(), id, &req, &mut handlers).unwrap();
                assert_eq!(title, "Open a draft");
                assert!(matches!(action, Action::Link(_, ref args) if args == "--new-draft"));
            }
            CoUninitialize();
        }
    }

    #[test]
    fn only_matching_local_apps_can_handle_link_tasks() {
        let mut req = Request::default();
        req.targets.push(r"C:\Suite\app.exe".into());
        assert!(allowed_target(r"c:\SUITE\APP.EXE", "example", &req));
        assert!(!allowed_target(r"C:\Suite\other.exe", "example", &req));
        for path in [r"\\server\share\app.exe", r"C:\Windows\System32\cmd.exe", r"C:\Suite\tool.bat", "local.exe"] {
            req.targets.push(path.to_string());
            assert!(!allowed_target(path, "example", &req));
        }
    }

    #[test]
    fn reject_launchers_disguised_as_documents() {
        for path in [r"\\server\some\thing", r"C:\abc\doc.docx.LNK", r"C:\abc\link.URL", "file:///C:/abc", r"C:\docs\test.docx:data"] {
            assert!(!safe_item(path));
        }
        assert!(safe_item(r"C:\Users\Example\Desktop"));
        assert!(safe_item(r"D:\photos\旅行.png"));
    }

    #[test]
    fn repeated_links_share_a_key_only_with_identical_arguments() {
        assert_eq!(action_key("Reader.EXE", "file A"), action_key("reader.exe", "file A"));
        assert_ne!(action_key("reader.exe", "file A"), action_key("reader.exe", "file B"));
    }

    #[test]
    fn labels_are_plain_bounded_text() {
        assert_eq!(clean("  \t週末\u{202e}\n\u{2066} "), "週末");
        assert_eq!(clean(&"📌".repeat(256)).chars().count(), 128);
    }
}
