//! Hand each app menu to a disposable shell worker. The next one waits in advance, holding no
//! shell objects until its menu opens.
mod identity;
mod standby;
use crate::{
    jobs::{Link, Msg},
    state::State,
};
pub(crate) use identity::PinOwners;
pub(crate) use smooth_core::jumps::Row;
use smooth_core::jumps::{Request, Section, LIMIT};
use std::io::{self, BufRead, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

static STANDBY: standby::Standby = standby::Standby::new();

#[derive(Default)]
pub struct Snapshot {
    pub ticket: u64,
    pub pid: u32,
    pub rows: Vec<Row>,
    arrived: Option<Instant>,
}

impl Snapshot {
    pub fn reset(&mut self) {
        self.rows.clear();
        self.arrived = None;
        self.pid = 0;
        self.ticket = self.ticket.wrapping_add(1);
    }

    pub fn accept(&mut self, ticket: u64, rows: Vec<Row>) -> bool {
        if self.ticket != ticket || !self.rows.is_empty() {
            return false;
        }
        self.rows = rows;
        self.arrived = Some(Instant::now());
        true
    }

    pub fn armed(&self) -> bool {
        self.arrived.is_some_and(|t| t.elapsed() >= Duration::from_millis(250))
    }

    pub fn contains(&self, ticket: u64, index: usize) -> bool {
        self.ticket == ticket && index < self.rows.len()
    }
}

pub fn start(st: &State, id: &str, link: Link) -> Option<Sender<usize>> {
    let request = identity::for_button(st, id)?;
    let ticket = st.jumps.ticket;
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("app menu".into())
        .spawn(move || {
            if smooth_platform::wins::elevated(std::process::id()) {
                return;
            }
            // An incompatible shell extension must only cost this one menu.
            // A failure in one program cannot disable other apps' lists.
            for extended in [true, false] {
                if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    break;
                }
                match session(&request, extended, &rx, ticket, &link) {
                    Some(true) => break,
                    Some(false) => {
                        link.send(Msg::JumpFailed);
                        break;
                    }
                    None => continue,
                }
            }
        })
        .ok()?;
    Some(tx)
}

// The reader may be blocked inside COM or a shell extension. Never leave a
// helper waiting for a click after its menu has gone away.
struct Helper(Child, bool);
impl Drop for Helper {
    fn drop(&mut self) {
        if !self.1 {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn read_rows(output: impl Read) -> Option<Vec<Row>> {
    let mut line = String::new();
    io::BufReader::new(output.take(256 * 1024)).read_line(&mut line).ok()?;
    if !line.ends_with('\n') {
        return None;
    }
    let rows: Vec<Row> = serde_json::from_str(&line).ok()?;
    (rows.len() <= LIMIT && rows.iter().all(|(section, title)| !title.is_empty() && title.len() <= 512 && !matches!(section, Section::Custom(name) if name.len() > 512))).then_some(rows)
}

fn launch(extended: bool) -> Option<Child> {
    let mut cmd = Command::new(std::env::current_exe().ok()?);
    cmd.arg("--jump-list");
    if !extended {
        cmd.arg("--public");
    }
    cmd.creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()
}

/// Has a helper started before the next app menu needs one.
pub fn prepare() {
    let _ = thread::Builder::new().name("app menu standby".into()).spawn(|| {
        if !smooth_platform::wins::elevated(std::process::id()) {
            STANDBY.fill(|| launch(true));
        }
    });
}

pub fn dismiss() {
    STANDBY.clear();
}

fn hand_over(child: Child, line: &[u8]) -> Option<(Helper, ChildStdin, ChildStdout)> {
    let mut helper = Helper(child, false);
    let mut stdin = helper.0.stdin.take()?;
    let stdout = helper.0.stdout.take()?;
    stdin.write_all(line).ok()?;
    Some((helper, stdin, stdout))
}

// None only before a snapshot was shown. Never retry an action.
fn session(req: &Request, extended: bool, rx: &Receiver<usize>, ticket: u64, link: &Link) -> Option<bool> {
    let mut line = serde_json::to_vec(req).ok()?;
    if line.len() > 4000 {
        return Some(true);
    }
    line.push(b'\n');
    let waiting = if extended { STANDBY.take() } else { None };
    if extended {
        prepare();
    }
    // A helper that died while waiting costs this menu only the time to start another.
    let (mut helper, mut stdin, stdout) = match waiting.and_then(|c| hand_over(c, &line)) {
        Some(started) => started,
        None => hand_over(launch(extended)?, &line)?,
    };
    let child = &mut helper.0;
    let (tx, data) = mpsc::channel();
    thread::Builder::new()
        .name("app menu pipe".into())
        .spawn(move || {
            let _ = tx.send(read_rows(stdout));
        })
        .ok()?;
    let start = Instant::now();
    let rows = loop {
        if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            return Some(true);
        }
        match data.recv_timeout(Duration::from_millis(20)) {
            Ok(rows) => break rows?,
            Err(mpsc::RecvTimeoutError::Timeout) if start.elapsed() < Duration::from_secs(3) => {}
            _ => return None,
        }
    };
    let count = rows.len();
    if count == 0 {
        return Some(true);
    }
    link.send(Msg::JumpRows(ticket, child.id(), rows));
    let Ok(index) = rx.recv() else { return Some(true) };
    if index >= count {
        return Some(false);
    }
    if stdin.write_all(&[index as u8]).is_err() {
        return Some(false);
    }
    drop(stdin);
    // Never kill a requested activation or retry it just because the app is slow.
    helper.1 = true;
    Some(child.wait().is_ok_and(|status| status.success()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_core::jumps::valid_id;

    #[test]
    fn stale_replies_and_clicks_do_not_cross_app_menus() {
        let row = || vec![(Section::Tasks, "Open".into())];
        let mut s = Snapshot::default();
        let old = s.ticket;
        s.reset();
        assert!(!s.accept(old, row()));
        assert!(s.accept(s.ticket, row()));
        assert!(!s.armed());
        s.arrived = Some(Instant::now() - Duration::from_millis(300));
        assert!(s.armed());
        assert!(!s.accept(s.ticket, row()));
        assert!(!s.contains(old, 0));
        assert!(!s.contains(s.ticket, 1));
        assert!(s.contains(s.ticket, 0));
        s.reset();
        assert!(s.rows.is_empty());
        assert!(!s.armed());
        assert!(!s.contains(s.ticket, 0));
    }

    #[test]
    fn pipes_only_accept_a_complete_bounded_list() {
        let data = "[[{\"Custom\":\"Chats\"},\"私のメモ\"]]\n";
        assert_eq!(read_rows(data.as_bytes()).unwrap()[0].1, "私のメモ");
        for bad in [data.trim(), "broken\n", "[[\"Pinned\",\"\"]]\n", "[[\"Unknown\",\"b\"]]\n"] {
            assert!(read_rows(bad.as_bytes()).is_none());
        }
        assert!(!valid_id("launch:1234"));
        assert!(!valid_id("test\0b"));
        assert!(!valid_id(r"C:\Program Files\Example\app.exe"));
        assert!(valid_id("Example_123!App"));
    }
}
