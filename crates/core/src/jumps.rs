//! Evidence from one taskbar button. Its grouping key can differ from the Windows app ID.
use crate::tasks::Shortcut;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Section {
    Pinned,
    Recent,
    Frequent,
    Custom(String),
    Tasks,
}

pub type Row = (Section, String);
pub const LIMIT: usize = 96;

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && !id.contains(':') && !id.chars().any(char::is_control)
}

// The parent supplies evidence local to one button, never the whole application list.
// Do not send window titles, arguments, or the contents of any Jump List.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub catalog: String,
    pub window_id: String,
    pub pin: String,
    pub shortcut: String,
    pub program: String,
    pub windows: Vec<(isize, u32)>,
    pub shared: bool,
    pub targets: Vec<String>,
    pub package: String,
}

/// The one line a helper waits for. Smooth closing the pipe before sending it ends the helper.
pub fn read_request(input: impl std::io::BufRead) -> Option<Request> {
    use std::io::BufRead;
    let mut line = String::new();
    input.take(16384).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

pub fn same(a: &str, b: &str) -> bool {
    !a.is_empty() && a.eq_ignore_ascii_case(b)
}

pub fn local(path: &str, extension: &str) -> bool {
    let p = Path::new(path);
    p.is_absolute() && !path.starts_with(r"\\") && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

pub fn shell_id(id: &str) -> bool {
    valid_id(id) || (local(id, "exe") && id.len() <= 512 && !id.chars().any(char::is_control))
}

fn unique<'a>(ids: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut ids = ids;
    let first = ids.next()?;
    (shell_id(first) && ids.all(|s| shell_id(s) && same(first, s))).then_some(first)
}

pub fn add_target(targets: &mut Vec<String>, path: &str) {
    if local(path, "exe") && targets.len() < 6 && !targets.iter().any(|t| same(t, path)) {
        targets.push(path.to_owned());
    }
}

impl Request {
    pub fn pin(&mut self, s: &Shortcut) {
        if valid_id(&s.id) {
            self.pin = s.id.clone();
        }
        if local(&s.file, "lnk") {
            self.shortcut = s.file.clone();
        }
        if self.program.is_empty() && local(&s.program, "exe") {
            self.program = s.program.clone();
        }
    }

    // Pick ONE identity, independently of how many rows a list contains. A
    // profile with an empty history should never get its host's recent files.
    pub fn select(&self, windows: &[String], shortcut: Option<&str>, program: impl FnOnce() -> Option<String>) -> Option<String> {
        if !windows.is_empty() {
            return unique(windows.iter().map(String::as_str)).map(str::to_owned);
        }
        if !self.pin.is_empty() {
            return shell_id(&self.pin).then(|| self.pin.clone());
        }
        if let Some(id) = shortcut.filter(|s| shell_id(s)) {
            return Some(id.to_string());
        }
        if !self.shortcut.is_empty() && self.catalog.is_empty() {
            return None;
        }
        // A concrete catalogue AUMID (including a package ID) is already
        // authoritative. Paths relative to a known folder are only launch keys.
        if valid_id(&self.catalog) && !self.catalog.contains('\\') {
            return Some(self.catalog.clone());
        }
        if self.shared {
            return None;
        }
        program().filter(|id| shell_id(id)).or_else(|| {
            if valid_id(&self.catalog) {
                Some(self.catalog.clone())
            } else if local(&self.program, "exe") {
                Some(self.program.clone())
            } else {
                None
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_helper_reads_one_request_and_gives_up_when_the_pipe_closes() {
        let line = serde_json::to_string(&Request { catalog: "Acme.Notes".into(), ..Default::default() }).unwrap() + "\n";
        assert_eq!(read_request(line.as_bytes()).unwrap().catalog, "Acme.Notes");
        assert!(read_request(&b""[..]).is_none());
        assert!(read_request(&b"{\"catalog\":"[..]).is_none());
        let long = serde_json::to_string(&Request { catalog: "a".repeat(20000), ..Default::default() }).unwrap() + "\n";
        assert!(read_request(long.as_bytes()).is_none());
    }

    #[test]
    fn choose_the_owner_before_looking_at_its_list() {
        let mut request = Request { catalog: r"{Apps}\Acme\Start.exe".into(), program: r"C:\Acme\Start.exe".into(), ..Default::default() };
        let profile = "Acme.Drawing.Work";
        assert_eq!(request.select(&[profile.into()], None, || panic!()).as_deref(), Some(profile));
        assert_eq!(request.select(&[], Some(profile), || panic!()).as_deref(), Some(profile));
        assert_eq!(request.select(&[], None, || Some(profile.into())).as_deref(), Some(profile));
        request.shared = true;
        assert!(request.select(&[], None, || panic!()).is_none());
        assert!(request.select(&[profile.into(), "Acme.Drawing.Home".into()], None, || panic!()).is_none());
        assert!(request.select(&[profile.into(), "invalid:id".into()], None, || panic!()).is_none());
    }
}
