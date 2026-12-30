//! Keyboard-shortcut bindings and matching — the toolkit-neutral half.
//!
//! [`ShortcutResolver`] owns the binding table and answers "was this
//! action's shortcut pressed?" for a resolved key event
//! ([`KeyMatch`]). It knows nothing about the UI toolkit: the egui adapter
//! (`ui::input::ShortcutMatcher`) translates a live key event into a
//! [`KeyMatch`] and delegates here, so the table, display formatting, and
//! match policy stay replaceable with the toolkit.

use std::sync::Arc;

use crate::config::{KeyBinding, ShortcutAction};

/// One resolved key press, toolkit-neutral: the key's binding-table name
/// (same spelling `KeyBinding.key` stores, e.g. `"D"`, `"F1"`,
/// `"ArrowUp"`) plus modifier flags. The UI adapter builds this from its
/// toolkit's event type.
pub struct KeyMatch<'a> {
    pub key: &'a str,
    pub command: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Clone)]
pub struct ShortcutResolver {
    // Arc-wrapped so the per-frame `let sr = resolver.clone()` at render
    // call sites copies a pointer, not the binding table.
    bindings: Arc<Vec<KeyBinding>>,
}

impl ShortcutResolver {
    pub fn new(bindings: Vec<KeyBinding>) -> Self {
        Self {
            bindings: Arc::new(bindings),
        }
    }

    pub fn bindings(&self) -> &[KeyBinding] {
        &self.bindings
    }

    pub fn update_bindings(&mut self, bindings: Vec<KeyBinding>) {
        self.bindings = Arc::new(bindings);
    }

    /// True when `action`'s binding matches the resolved key event. The
    /// key names must come from the same table the bindings use; alias
    /// spellings that denote one physical key (`"9"`/`"Num9"`,
    /// `"LeftBracket"`/`"OpenBracket"`) compare equal — they resolve to
    /// one toolkit key, so they must match identically here.
    pub fn matches_input(&self, action: ShortcutAction, pressed: &KeyMatch<'_>) -> bool {
        let is_mac = cfg!(target_os = "macos");
        for binding in self.bindings.iter() {
            if binding.action != action || !same_key(&binding.key, pressed.key) {
                continue;
            }
            if modifier_pair_matches(
                (binding.command, binding.ctrl),
                (pressed.command, pressed.ctrl),
                is_mac,
            ) && binding.shift == pressed.shift
                && binding.alt == pressed.alt
            {
                return true;
            }
        }
        false
    }

    pub fn display_binding(binding: &KeyBinding) -> String {
        if cfg!(target_os = "macos") {
            Self::display_binding_mac(binding)
        } else {
            Self::display_binding_pc(binding)
        }
    }

    /// macOS: modifier glyphs, ⌘-last (platform menu convention).
    fn display_binding_mac(binding: &KeyBinding) -> String {
        let mut parts = Vec::new();
        if binding.ctrl {
            parts.push("\u{2303}");
        }
        if binding.alt {
            parts.push("\u{2325}");
        }
        if binding.shift {
            parts.push("\u{21e7}");
        }
        if binding.command {
            parts.push("\u{2318}");
        }
        let key_display = Self::display_key(binding);
        parts.push(key_display.as_str());
        parts.join("")
    }

    /// Windows/Linux: "Ctrl+Alt+Shift+Key" — and `command`/`ctrl` name the
    /// same physical key here (the adapter reports one Ctrl press in both),
    /// so the pair is folded into one "Ctrl" instead of printing it twice.
    fn display_binding_pc(binding: &KeyBinding) -> String {
        let mut parts = Vec::new();
        if binding.command || binding.ctrl {
            parts.push("Ctrl");
        }
        if binding.alt {
            parts.push("Alt");
        }
        if binding.shift {
            parts.push("Shift");
        }
        let key_display = Self::display_key(binding);
        parts.push(key_display.as_str());
        parts.join("+")
    }

    fn display_key(binding: &KeyBinding) -> String {
        let key_display = match binding.key.as_str() {
            "LeftBracket" | "OpenBracket" => "[".to_string(),
            "RightBracket" | "CloseBracket" => "]".to_string(),
            "Backslash" => "\\".to_string(),
            "Semicolon" => ";".to_string(),
            "Quote" => "'".to_string(),
            "Comma" => ",".to_string(),
            "Period" => ".".to_string(),
            "Slash" => "/".to_string(),
            "Backtick" => "`".to_string(),
            "Minus" => "-".to_string(),
            "Plus" => "+".to_string(),
            "Equals" => "=".to_string(),
            "Space" => "Space".to_string(),
            "ArrowUp" => "\u{2191}".to_string(),
            "ArrowDown" => "\u{2193}".to_string(),
            "ArrowLeft" => "\u{2190}".to_string(),
            "ArrowRight" => "\u{2192}".to_string(),
            other => other.to_string(),
        };
        key_display
    }

    /// Rendered label for `action`'s first binding, or `None` when unbound.
    pub fn display_for(&self, action: &ShortcutAction) -> Option<String> {
        self.bindings
            .iter()
            .find(|b| b.action == *action)
            .map(Self::display_binding)
    }
}

/// Whether two binding-table key names denote the same physical key. The
/// config historically stores alias spellings (`"Num0"`-style names next
/// to `"0"`, both bracket spellings) that resolve to one toolkit key.
fn same_key(a: &str, b: &str) -> bool {
    fn canonical(s: &str) -> &str {
        match s {
            "Num0" => "0",
            "Num1" => "1",
            "Num2" => "2",
            "Num3" => "3",
            "Num4" => "4",
            "Num5" => "5",
            "Num6" => "6",
            "Num7" => "7",
            "Num8" => "8",
            "Num9" => "9",
            "OpenBracket" => "LeftBracket",
            "CloseBracket" => "RightBracket",
            other => other,
        }
    }
    canonical(a) == canonical(b)
}

/// Whether the recorded (command, ctrl) pair matches the pressed pair. On
/// macOS ⌘ and ⌃ are distinct keys and compare exactly. On Windows/Linux
/// the adapter reports one physical Ctrl press in BOTH `command` and
/// `ctrl` (`command` is "Cmd on Mac, Ctrl elsewhere"), so factory bindings
/// written as ⌘-only (`command: true, ctrl: false`) would never match a
/// Windows Ctrl press under exact comparison — the two spellings are
/// folded into a single "platform primary modifier" there.
fn modifier_pair_matches(binding: (bool, bool), pressed: (bool, bool), is_mac: bool) -> bool {
    if is_mac {
        binding == pressed
    } else {
        (binding.0 || binding.1) == (pressed.0 || pressed.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(key: &str, ctrl: bool, alt: bool, shift: bool, command: bool) -> KeyBinding {
        KeyBinding {
            action: ShortcutAction::SplitHorizontal,
            key: key.into(),
            ctrl,
            alt,
            shift,
            command,
        }
    }

    #[test]
    fn mac_labels_use_modifier_glyphs() {
        // Factory default: ⌘D
        assert_eq!(
            ShortcutResolver::display_binding_mac(&binding("D", false, false, false, true)),
            "\u{2318}D"
        );
        // ⌘⇧D — Apple HIG glyph order is ⌃ ⌥ ⇧ ⌘, key last
        assert_eq!(
            ShortcutResolver::display_binding_mac(&binding("D", false, false, true, true)),
            "\u{21e7}\u{2318}D"
        );
        // Pure ⌃D stays distinct from ⌘D on macOS
        assert_eq!(
            ShortcutResolver::display_binding_mac(&binding("D", true, false, false, false)),
            "\u{2303}D"
        );
    }

    #[test]
    fn pc_labels_use_ctrl_text_and_fold_command_into_ctrl() {
        // Factory default (⌘D) renders as Ctrl+D — command IS Ctrl on
        // Windows/Linux.
        assert_eq!(
            ShortcutResolver::display_binding_pc(&binding("D", false, false, false, true)),
            "Ctrl+D"
        );
        // Recorded on Windows: both flags set for one physical key → still
        // one "Ctrl", never "Ctrl+Ctrl".
        assert_eq!(
            ShortcutResolver::display_binding_pc(&binding("D", true, false, false, true)),
            "Ctrl+D"
        );
        assert_eq!(
            ShortcutResolver::display_binding_pc(&binding("D", false, false, true, true)),
            "Ctrl+Shift+D"
        );
        // Alt comes before Shift (Windows menu convention).
        assert_eq!(
            ShortcutResolver::display_binding_pc(&binding("D", false, true, true, true)),
            "Ctrl+Alt+Shift+D"
        );
    }

    #[test]
    fn mac_matching_compares_command_and_ctrl_exactly() {
        // ⌘D binding vs a ⌘ press.
        assert!(modifier_pair_matches((true, false), (true, false), true));
        // ⌘D binding vs a ⌃ press: distinct keys, no match.
        assert!(!modifier_pair_matches((true, false), (false, true), true));
        // Recorded-on-mac ⌃D vs ⌃ press.
        assert!(modifier_pair_matches((false, true), (false, true), true));
    }

    #[test]
    fn pc_matching_folds_command_and_ctrl_together() {
        // Factory ⌘ binding (command only) must match a Ctrl press, which
        // the adapter reports as both flags.
        assert!(modifier_pair_matches((true, false), (true, true), false));
        // Recorded-on-Windows binding (both flags) matches too.
        assert!(modifier_pair_matches((true, true), (true, true), false));
        // A mac-synced ⌃-only binding also lands on Ctrl.
        assert!(modifier_pair_matches((false, true), (true, true), false));
        // No modifier binding must not fire on a plain Ctrl press.
        assert!(!modifier_pair_matches((false, false), (true, true), false));
        // ⌘ binding must not fire with no modifier held.
        assert!(!modifier_pair_matches((true, false), (false, false), false));
    }

    #[test]
    fn display_for_finds_the_action_binding() {
        // Only SplitHorizontal is bound here.
        let bindings = vec![binding("D", false, false, false, true)];
        let resolver = ShortcutResolver::new(bindings);
        assert!(resolver
            .display_for(&ShortcutAction::SplitHorizontal)
            .is_some());
        // No binding recorded for an action → None (caller shows "—").
        assert!(resolver
            .display_for(&ShortcutAction::ToggleBroadcast)
            .is_none());
    }

    #[test]
    fn matches_input_matches_key_and_modifiers() {
        let resolver = ShortcutResolver::new(vec![binding("D", false, false, false, true)]);
        let press =
            |key: &'static str, command: bool, ctrl: bool, shift: bool, alt: bool| KeyMatch {
                key,
                command,
                ctrl,
                shift,
                alt,
            };
        // ⌘D press fires the ⌘D binding (exact pair match on mac-likes;
        // this assert holds on both platforms since the pair is identical).
        assert!(resolver.matches_input(
            ShortcutAction::SplitHorizontal,
            &press("D", true, false, false, false)
        ));
        // Plain D without modifiers does not.
        assert!(!resolver.matches_input(
            ShortcutAction::SplitHorizontal,
            &press("D", false, false, false, false)
        ));
        // A different action's binding never fires for this action.
        assert!(!resolver.matches_input(
            ShortcutAction::ToggleBroadcast,
            &press("D", true, false, false, false)
        ));
    }

    #[test]
    fn matches_input_treats_alias_spellings_as_one_key() {
        // "9" and "Num9" resolve to one toolkit key, so either spelling of
        // the binding matches a press reported under the other spelling.
        let resolver = ShortcutResolver::new(vec![binding("Num9", false, false, false, true)]);
        let press = KeyMatch {
            key: "9",
            command: true,
            ctrl: false,
            shift: false,
            alt: false,
        };
        assert!(resolver.matches_input(ShortcutAction::SplitHorizontal, &press));
        // …and the brackets likewise.
        let brackets =
            ShortcutResolver::new(vec![binding("OpenBracket", false, false, false, true)]);
        assert!(brackets.matches_input(
            ShortcutAction::SplitHorizontal,
            &KeyMatch {
                key: "LeftBracket",
                command: true,
                ctrl: false,
                shift: false,
                alt: false
            }
        ));
    }
}
