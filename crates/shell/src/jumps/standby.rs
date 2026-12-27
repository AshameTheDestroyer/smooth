//! One helper started ahead of the next app menu. After the PC has been idle, starting Smooth's
//! program again can take a second or two, while a helper that is already running answers at once.
use std::process::Child;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(super) struct Standby(Mutex<Option<Child>>);

impl Standby {
    pub(super) const fn new() -> Self {
        Standby(Mutex::new(None))
    }

    fn slot(&self) -> MutexGuard<'_, Option<Child>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The waiting helper, unless it has ended in the meantime.
    pub(super) fn take(&self) -> Option<Child> {
        let child = self.slot().take()?;
        alive(child)
    }

    /// Starts one unless one is waiting. A menu never waits for this: it starts its own instead.
    pub(super) fn fill(&self, start: impl FnOnce() -> Option<Child>) {
        {
            let mut slot = self.slot();
            if let Some(child) = slot.take() {
                *slot = alive(child);
            }
            if slot.is_some() {
                return;
            }
        }
        let Some(child) = start() else { return };
        let mut slot = self.slot();
        if slot.is_none() {
            *slot = Some(child);
        } else {
            drop(slot);
            end(child);
        }
    }

    pub(super) fn clear(&self) {
        let waiting = self.slot().take();
        if let Some(child) = waiting {
            end(child);
        }
    }
}

fn alive(mut child: Child) -> Option<Child> {
    if matches!(child.try_wait(), Ok(None)) {
        Some(child)
    } else {
        end(child);
        None
    }
}

fn end(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// Waits on its input like a helper does.
    fn waiting() -> Option<Child> {
        Command::new("findstr").arg("x").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().ok()
    }

    fn crashed() -> Option<Child> {
        let mut child = Command::new("cmd").args(["/c", "exit 3"]).stdin(Stdio::piped()).spawn().ok()?;
        child.wait().ok()?;
        Some(child)
    }

    #[test]
    fn one_helper_waits_and_each_menu_takes_it_once() {
        let s = Standby::new();
        s.fill(waiting);
        let pid = s.slot().as_ref().unwrap().id();
        s.fill(|| panic!("one is already waiting"));
        let taken = s.take().unwrap();
        assert_eq!(taken.id(), pid);
        assert!(s.take().is_none());
        end(taken);
        s.fill(waiting);
        s.clear();
        assert!(s.slot().is_none());
    }

    #[test]
    fn a_helper_that_ended_is_never_handed_to_a_menu_and_is_replaced() {
        let s = Standby::new();
        s.fill(crashed);
        assert!(s.take().is_none());
        s.fill(crashed);
        s.fill(waiting);
        assert!(s.take().is_some_and(|c| {
            end(c);
            true
        }));
    }

    #[test]
    fn a_waiting_helper_ends_by_itself_once_its_input_closes() {
        let mut child = waiting().unwrap();
        drop(child.stdin.take());
        let start = std::time::Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            assert!(start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
