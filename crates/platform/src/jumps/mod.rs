//! The helper owns the shell objects until its menu closes. Only labels and the chosen index cross the pipes.
mod abi;
mod native;
mod resolver;
use resolver::Resolver;
use smooth_core::jumps::{add_target, local, read_request, Request, Row};
use std::io::{self, Read, Write};
use std::thread;

pub fn allow_foreground(pid: u32) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
    }
}

pub fn discover(req: &mut Request, extended: bool) -> Option<String> {
    // Resolve only in the worker. A real window ID is stronger than
    // the launcher's catalogue entry. An exact pin works with no open windows.
    let shell = extended.then(Resolver::new).flatten();
    let mut windows = vec![];
    if !req.window_id.is_empty() {
        windows.push(req.window_id.clone());
    }
    // An unresolved live window may belong to a different profile.
    // Never broaden the search to a host's history after a resolver failure.
    for &(handle, pid) in &req.windows {
        windows.push(shell.as_ref()?.live_window(handle, pid)?);
    }
    let mut shortcut_id = None;
    if local(&req.shortcut, "lnk") {
        if req.pin.is_empty() {
            shortcut_id = shell.as_ref().and_then(|s| s.shortcut(&req.shortcut));
        }
        if req.program.is_empty() {
            if let Some(path) = resolver::shortcut_target(&req.shortcut) {
                add_target(&mut req.targets, &path);
            }
        }
    }
    req.select(&windows, shortcut_id.as_deref(), || {
        if !local(&req.program, "exe") {
            return None;
        }
        shell.as_ref()?.program(&req.program)
    })
}

fn handle(mut req: Request, extended: bool) -> Option<()> {
    let items = discover(&mut req, extended).map(|id| native::read(&id, &req, extended)).unwrap_or_default();
    let rows: Vec<_> = items.iter().map(|e| &e.row).collect();
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &rows).ok()?;
    output.write_all(b"\n").ok()?;
    output.flush().ok()?;
    if items.is_empty() {
        return Some(());
    }
    let index = wait_for_choice()?;
    items.get(index)?.invoke().ok()
}

// Keep dispatching STA messages while an app menu is open. Waiting in ReadFile
// on the COM thread would stall callers of any hidden shell windows.
fn wait_for_choice() -> Option<usize> {
    let reader = thread::Builder::new()
        .spawn(|| {
            let mut pick = [0u8];
            io::stdin().read_exact(&mut pick).ok()?;
            Some(pick[0] as usize)
        })
        .ok()?;
    wait_for_reader(reader)
}

fn wait_for_reader(reader: thread::JoinHandle<Option<usize>>) -> Option<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        System::{Com::*, Threading::INFINITE},
    };
    unsafe {
        let done = HANDLE(reader.as_raw_handle());
        CoWaitForMultipleHandles(COWAIT_DEFAULT.0 as u32, INFINITE, &[done]).ok()?;
    }
    reader.join().ok()?
}

pub fn serve(extended: bool) -> ! {
    use windows::Win32::System::Com::*;
    unsafe {
        if crate::wins::elevated(std::process::id()) {
            std::process::exit(1);
        }
        // Probe specific IIDs in the child. Windows build numbers do not
        // guarantee an interface, and the public path needs no private ABI.
        let extended = extended && cfg!(target_arch = "x86_64") && crate::util::win11();
        // A helper is started before its menu and may wait here for minutes. It holds no COM
        // until a request arrives, and ends when Smooth does, because the pipe then closes.
        let Some(req) = read_request(io::stdin().lock()) else {
            std::process::exit(1);
        };
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            std::process::exit(1);
        }
        let ok = handle(req, extended).is_some();
        CoUninitialize();
        std::process::exit(if ok { 0 } else { 1 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helper_sta_waits_for_the_click_after_delivering_rows() {
        use windows::Win32::System::Com::*;
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        }
        let reader = thread::spawn(|| {
            thread::sleep(std::time::Duration::from_millis(40));
            Some(5)
        });
        let pick = wait_for_reader(reader);
        unsafe {
            CoUninitialize();
        }
        assert_eq!(pick, Some(5));
    }
}
