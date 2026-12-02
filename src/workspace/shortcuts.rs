use std::collections::BTreeMap;

use super::navigation::*;
use super::*;
use anyhow::{Result, ensure};

pub(super) type Overrides = BTreeMap<String, Vec<String>>;

#[derive(Clone, Copy)]
pub(super) struct Shortcut {
    pub id: &'static str,
    pub label: &'static str,
    defaults: &'static [&'static str],
    action: fn() -> Box<dyn Action>,
}

macro_rules! shortcut {
    ($id:literal, $label:literal, $action:ident, $($keys:literal),+) => {
        Shortcut {
            id: $id,
            label: $label,
            defaults: &[$($keys),+],
            action: || Box::new($action),
        }
    };
}

pub(super) const SHORTCUTS: &[Shortcut] = &[
    shortcut!(
        "new_request",
        "New request",
        NewRequest,
        "secondary-n",
        "secondary-t"
    ),
    shortcut!("find_request", "Find request", FindRequest, "secondary-k"),
    shortcut!(
        "send_request",
        "Send request",
        SendRequest,
        "secondary-enter"
    ),
    shortcut!("save_request", "Save request", SaveRequest, "secondary-s"),
    shortcut!(
        "close_tab",
        "Close request tab",
        CloseRequestTab,
        "secondary-w"
    ),
    shortcut!("next_tab", "Next request tab", NextRequestTab, "ctrl-tab"),
    shortcut!(
        "previous_tab",
        "Previous request tab",
        PreviousRequestTab,
        "ctrl-shift-tab"
    ),
    shortcut!("focus_url", "Focus URL", FocusUrl, "secondary-l"),
    shortcut!(
        "focus_requests",
        "Focus collections",
        FocusRequests,
        "secondary-1"
    ),
    shortcut!("focus_body", "Focus request body", FocusBody, "secondary-2"),
    shortcut!(
        "focus_response",
        "Focus response",
        FocusResponse,
        "secondary-3"
    ),
    shortcut!(
        "open_settings",
        "Open settings",
        OpenSettings,
        "secondary-,"
    ),
];

impl Shortcut {
    pub fn keys(self, overrides: &Overrides) -> Vec<&str> {
        overrides.get(self.id).map_or_else(
            || self.defaults.to_vec(),
            |keys| keys.iter().map(String::as_str).collect(),
        )
    }

    pub fn edit(self, overrides: &mut Overrides, update: impl FnOnce(&mut Vec<String>)) {
        let keys = overrides
            .entry(self.id.to_owned())
            .or_insert_with(|| self.defaults.iter().map(|key| (*key).to_owned()).collect());
        update(keys);
    }

    fn from_action(action: &dyn Action) -> Option<Self> {
        SHORTCUTS
            .iter()
            .copied()
            .find(|shortcut| (shortcut.action)().name() == action.name())
    }
}

pub(super) fn display(keys: &str, cx: &App) -> String {
    let os = cx.platform_info().os;
    Keystroke::parse_with_os(keys, os)
        .map(|stroke| stroke.display(os).to_string())
        .unwrap_or_else(|_| keys.to_owned())
}

pub(super) fn record(shortcut: Shortcut, stroke: &Keystroke, cx: &App) -> Result<String> {
    let mods = stroke.modifiers;
    ensure!(
        mods.control || mods.platform || mods.alt || mods.function,
        "Hold Command, Control, Alt or Fn while pressing a key."
    );
    let os = cx.platform_info().os;
    let key = stroke.unparse(os);
    ensure!(
        valid_key(&key, os),
        "Choose a shortcut with one supported key."
    );
    for other in SHORTCUTS.iter().filter(|other| other.id != shortcut.id) {
        if other.defaults.iter().any(|key| {
            Keystroke::parse_with_os(key, os)
                .is_ok_and(|default| default.key == stroke.key && default.modifiers == mods)
        }) {
            anyhow::bail!("This is a default shortcut for {}.", other.label);
        }
    }
    if let Some(binding) = cx
        .key_bindings()
        .borrow()
        .all_bindings_for_input(std::slice::from_ref(stroke))
        .first()
    {
        if let Some(shortcut) = Shortcut::from_action(binding.action()) {
            anyhow::bail!("Already assigned to {}.", shortcut.label);
        }
        anyhow::bail!("This shortcut is already used by the app or editor.");
    }
    Ok(key)
}

fn valid_key(key: &str, os: OperatingSystem) -> bool {
    !key.contains(char::is_whitespace) && Keystroke::parse_with_os(key, os).is_ok()
}

pub(super) fn bind(overrides: &Overrides, cx: &mut App) {
    // Replace Prestman's editable bindings while keeping the toolkit's keymaps.
    let mut bindings = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|binding| Shortcut::from_action(binding.action()).is_none())
        .cloned()
        .collect::<Vec<_>>();
    let context = Rc::new(KeyBindingContextPredicate::parse(WORKSPACE_CONTEXT).unwrap());
    let os = cx.platform_info().os;
    for shortcut in SHORTCUTS {
        for key in shortcut.keys(overrides) {
            if valid_key(key, os)
                && let Ok(binding) = KeyBinding::load(
                    key,
                    (shortcut.action)(),
                    Some(context.clone()),
                    false,
                    None,
                    cx,
                )
            {
                bindings.push(binding);
            }
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui_kit::{Keystroke, OperatingSystem};

    use super::{Overrides, SHORTCUTS};

    #[test]
    fn desktop_defaults_are_valid_and_unique() {
        for os in [
            OperatingSystem::Mac,
            OperatingSystem::Windows,
            OperatingSystem::Linux,
        ] {
            let mut keys = HashSet::new();
            for shortcut in SHORTCUTS {
                for key in shortcut.defaults {
                    let stroke = Keystroke::parse_with_os(key, os).unwrap();
                    assert!(keys.insert(stroke.unparse(os)));
                }
            }
        }
    }

    #[test]
    fn shortcuts_preserve_other_bindings_and_allow_removing_every_key() {
        let new_request = SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.id == "new_request")
            .unwrap();
        let mut overrides = Overrides::new();
        new_request.edit(&mut overrides, |keys| {
            keys.remove(0);
        });
        assert_eq!(new_request.keys(&overrides), ["secondary-t"]);
        new_request.edit(&mut overrides, Vec::clear);
        assert!(new_request.keys(&overrides).is_empty());
        overrides.remove(new_request.id);
        assert_eq!(new_request.keys(&overrides), ["secondary-n", "secondary-t"]);
    }
}
