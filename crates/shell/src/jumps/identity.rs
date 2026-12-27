//! Collect the window and shortcut evidence for just the button being clicked.
use super::{Request, State};
use smooth_core::jumps::{add_target, local, same, shell_id, valid_id};
use smooth_core::tasks::Shortcut;
use std::path::Path;

pub(super) fn for_button(st: &State, id: &str) -> Option<Request> {
    if !st.cfg.general.jump_lists {
        return None;
    }
    let windows: Vec<_> = st.wins.iter().filter(|w| st.owner.get(&w.hwnd).is_some_and(|owner| owner == id)).collect();
    let app = st.app(id);
    let mut req = Request::default();
    if let Some(app) = app {
        req.package = app.place.clone();
        if local(&app.target, "exe") {
            req.program = app.target.clone();
        }
    }
    if valid_id(id) {
        req.catalog = id.into();
    }
    if local(id, "exe") {
        req.program = id.into();
    }
    if local(id, "lnk") {
        req.shortcut = id.into();
    }

    let mut win_ids = windows.iter().map(|w| w.aumid.as_str()).filter(|s| !s.is_empty());
    if let Some(first) = win_ids.next() {
        // A grouped host can own several distinct browser profiles.
        if !shell_id(first) || win_ids.any(|other| !same(first, other)) {
            return None;
        }
        req.window_id = first.into();
    }
    let exact = st.shortcuts.iter().find(|s| same(id, &s.id) || same(id, &s.file));
    if let Some(s) = exact {
        req.pin(s);
    } else if !req.program.is_empty() && (req.catalog.is_empty() || req.catalog.contains('\\')) {
        // mend() replaces a plain pin by its catalogue entry. Recover that
        // connection by exact executable only, never by directory or basename.
        // Shortcut.program is only set by the shell reader for a pin
        // without arguments. Never infer a browser profile from its host.
        let matches = |s: &&Shortcut| same(&s.program, &req.program);
        let mut pins = st.shortcuts.iter().filter(matches);
        if let Some(first) = pins.next() {
            let ambiguous = pins.any(|s| !same(&first.id, &s.id));
            if ambiguous {
                req.shared = true;
            } else {
                req.pin(first);
            }
        }
    }
    if !req.program.is_empty() {
        req.shared |= st.apps.iter().any(|a| same(&a.target, &req.program) && !same(&a.id, id));
        add_target(&mut req.targets, &req.program);
    }
    if windows.is_empty() {
        if let Some(observed) = st.pin_owners.lookup(id, &req.program) {
            add_target(&mut req.targets, observed);
        }
    }
    for w in &windows {
        add_target(&mut req.targets, &w.exe);
        if w.aumid.is_empty() {
            if req.windows.len() >= 128 {
                return None;
            }
            req.windows.push((w.hwnd, w.pid));
        }
    }
    if req.catalog.is_empty() && req.window_id.is_empty() && req.pin.is_empty() && req.shortcut.is_empty() && req.program.is_empty() && req.windows.is_empty() {
        return None;
    }
    Some(req)
}

// A pin may point at a launcher rather than the executable publishing tasks.
// Remember only a program actually observed for this exact pinned app on this
// run, never titles or arguments. Invalidate on unpin or catalogue changes.
#[derive(Default)]
pub(crate) struct PinOwners(std::collections::HashMap<String, (String, String)>);

impl PinOwners {
    pub(crate) fn observe(&mut self, apps: &[smooth_platform::apps::App], pins: &[String], wins: &[smooth_platform::wins::Win], owners: &std::collections::HashMap<isize, String>) {
        self.0.retain(|key, (launcher, _)| pins.contains(key) && apps.iter().any(|app| app.id == *key && same(launcher, &app.target)));
        for w in wins {
            let Some(id) = owners.get(&w.hwnd) else { continue };
            if !pins.contains(id) || !same(&w.aumid, id) || !local(&w.exe, "exe") {
                continue;
            }
            let Some(app) = apps.iter().find(|a| a.id == *id) else { continue };
            if !local(&app.target, "exe") || same(&app.target, &w.exe) {
                continue;
            }
            let dir = |path: &str| Path::new(path).parent().and_then(|d| d.to_str()).unwrap_or_default().to_ascii_lowercase();
            if dir(&app.target) == dir(&w.exe) {
                self.0.insert(id.clone(), (app.target.clone(), w.exe.clone()));
            }
        }
    }

    fn lookup(&self, id: &str, program: &str) -> Option<&str> {
        self.0.get(id).filter(|(launcher, _)| same(launcher, program)).map(|(_, exe)| exe.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_core::tasks::Shortcut;
    use smooth_platform::{apps::App, wins::Win};

    fn state() -> State {
        let look = smooth_platform::util::SystemLook { dark: true, transparency: true, animations: true, h24: true, language: "en", accent: None };
        State::new(Default::default(), look)
    }

    fn catalog(st: &mut State) -> String {
        let id = r"{KnownFolder}\Editor\Start.exe".to_string();
        st.apps.push(App { id: id.clone(), target: r"C:\Editor\Start.exe".into(), ..Default::default() });
        id
    }

    fn window(st: &mut State, key: &str, model: &str, hwnd: isize) {
        st.wins.push(Win { hwnd, title: String::new(), aumid: model.into(), exe: r"C:\Editor\Editor.exe".into(), pid: 1, minimized: false, monitor: hwnd });
        st.owner.insert(hwnd, key.to_owned());
    }

    #[test]
    fn the_same_list_survives_a_launcher_and_a_closed_window() {
        let mut st = state();
        let key = catalog(&mut st);
        let app = "Vendor.RandomEditor";
        st.shortcuts.push(Shortcut { id: app.into(), program: r"c:\editor\start.exe".into(), file: r"C:\Pins\Editor.lnk".into() });
        window(&mut st, &key, app, 1);
        let mut q = for_button(&st, &key).unwrap();
        assert_eq!(smooth_platform::jumps::discover(&mut q, false).as_deref(), Some(app));
        st.wins.clear();
        let q = for_button(&st, &key).unwrap();
        assert_eq!(q.select(&[], None, || panic!()).as_deref(), Some(app));
        st.shortcuts.clear();
        let q = for_button(&st, &key).unwrap();
        assert_eq!(q.select(&[], None, || Some(app.into())).as_deref(), Some(app));
        assert_eq!(q.select(&[], None, || None).as_deref(), Some(key.as_str()));
    }

    #[test]
    fn a_live_id_precedes_the_pin_and_an_empty_list_never_probes_another_profile() {
        let mut st = state();
        let key = catalog(&mut st);
        window(&mut st, &key, "Vendor.Editor.Profile", 1);
        st.shortcuts.push(Shortcut { id: "Vendor.Editor".into(), program: r"C:\Editor\Start.exe".into(), file: String::new() });
        let mut q = for_button(&st, &key).unwrap();
        assert_eq!(smooth_platform::jumps::discover(&mut q, false).as_deref(), Some("Vendor.Editor.Profile"));
        window(&mut st, &key, "Vendor.Editor.Other", 2);
        assert!(for_button(&st, &key).is_none());
        assert_eq!(q.select(&["One".into(), "Two".into()], None, || panic!()), None);
    }

    #[test]
    fn a_profile_pin_cannot_replace_the_registered_apps_own_list() {
        let mut st = state();
        let key = "Org.Editor";
        st.apps.push(App { id: key.into(), target: r"C:\Editor\Start.exe".into(), ..Default::default() });
        st.shortcuts.push(Shortcut { id: "Org.Editor.Profile".into(), program: r"C:\Editor\Start.exe".into(), file: r"C:\Pins\Profile.lnk".into() });
        let mut q = for_button(&st, key).unwrap();
        assert_eq!(smooth_platform::jumps::discover(&mut q, false).as_deref(), Some(key));
        window(&mut st, key, "", 1);
        assert!(smooth_platform::jumps::discover(&mut for_button(&st, key).unwrap(), false).is_none());
        window(&mut st, key, "unresolved:profile", 2);
        assert!(for_button(&st, key).is_none());
        assert_eq!(q.select(&["Host".into(), "invalid:id".into()], None, || panic!()), None);
    }

    #[test]
    fn two_pins_to_one_executable_must_not_be_guessed() {
        let mut st = state();
        let key = catalog(&mut st);
        for n in ["Work", "Home"] {
            st.shortcuts.push(Shortcut { id: n.into(), program: r"C:\Editor\Start.exe".into(), file: format!(r"C:\Pins\{n}.lnk") });
        }
        let q = for_button(&st, &key).unwrap();
        assert!(q.select(&[], None, || panic!()).is_none());
        let q = for_button(&st, r"C:\Pins\Work.lnk").unwrap();
        assert_eq!(q.select(&[], None, || panic!()).as_deref(), Some("Work"));
    }

    #[test]
    fn unlisted_shortcuts_use_their_own_identity_and_never_the_hosts() {
        let mut st = state();
        let path = r"D:\Portable\My Editor.exe";
        let q = for_button(&st, path).unwrap();
        assert_eq!(q.select(&[], None, || Some(path.into())).as_deref(), Some(path));
        let q = for_button(&st, r"D:\Pins\Profile.lnk").unwrap();
        assert!(q.select(&[], None, || panic!()).is_none());
        assert_eq!(q.select(&[], Some("Profile.One"), || panic!()).as_deref(), Some("Profile.One"));
        st.cfg.general.jump_lists = false;
        assert!(for_button(&st, path).is_none());
    }
    #[test]
    fn an_unrelated_window_cannot_supply_a_closed_pins_target() {
        let mut st = state();
        let key = catalog(&mut st);
        let pins = vec![key.clone()];
        window(&mut st, &key, &key, 1);
        st.pin_owners.observe(&st.apps, &pins, &st.wins, &st.owner);
        let saved = std::mem::take(&mut st.wins);
        let q = for_button(&st, &key).unwrap();
        assert_eq!(q.targets.len(), 2);
        st.pin_owners.observe(&st.apps, &[], &st.wins, &st.owner);
        st.wins = saved;
        st.wins[0].aumid = "Unrelated.App".into();
        st.pin_owners.observe(&st.apps, &pins, &st.wins, &st.owner);
        st.wins.clear();
        assert_eq!(for_button(&st, &key).unwrap().targets.len(), 1);
    }
}
