//! Pure parsing of hotkey specs like `"Ctrl+Shift+V"`.
//!
//! Grammar: tokens separated by `+`, case-insensitive, surrounding whitespace ignored.
//! Modifiers: `Ctrl`/`Control`, `Shift`, `Alt`/`Option`, `Win`/`Super`/`Meta`/`Cmd`.
//! Exactly one key: `A`-`Z`, `0`-`9`, `F1`-`F24`, or one of `Space Tab Enter Esc Backspace Delete
//! Insert Home End PageUp PageDown Up Down Left Right Backquote Minus Equal Comma Period Slash
//! Semicolon Quote BracketLeft BracketRight Backslash`.
//! At least one modifier is required, except for function keys.

use std::fmt;

use crate::PlatformError;

const NAMED_KEYS: &[&str] = &[
    "Space",
    "Tab",
    "Enter",
    "Esc",
    "Backspace",
    "Delete",
    "Insert",
    "Home",
    "End",
    "PageUp",
    "PageDown",
    "Up",
    "Down",
    "Left",
    "Right",
    "Backquote",
    "Minus",
    "Equal",
    "Comma",
    "Period",
    "Slash",
    "Semicolon",
    "Quote",
    "BracketLeft",
    "BracketRight",
    "Backslash",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
}

impl Modifiers {
    pub fn any(&self) -> bool {
        self.ctrl || self.shift || self.alt || self.win
    }
}

/// A parsed hotkey. `key` is canonical: an uppercase letter or digit, `F1`..`F24`, or a name
/// from the list in the module docs (in its canonical spelling).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HotkeySpec {
    pub modifiers: Modifiers,
    pub key: String,
}

impl HotkeySpec {
    pub fn is_function_key(&self) -> bool {
        function_key_number(&self.key).is_some()
    }
}

impl fmt::Display for HotkeySpec {
    /// Canonical form, e.g. `Ctrl+Shift+V`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.modifiers;
        for (on, name) in [
            (m.ctrl, "Ctrl"),
            (m.shift, "Shift"),
            (m.alt, "Alt"),
            (m.win, "Win"),
        ] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&self.key)
    }
}

fn function_key_number(k: &str) -> Option<u8> {
    let n: u8 = k.strip_prefix('F')?.parse().ok()?;
    (1..=24).contains(&n).then_some(n)
}

fn canonical_key(token: &str) -> Option<String> {
    let mut chars = token.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return c
            .is_ascii_alphanumeric()
            .then(|| c.to_ascii_uppercase().to_string());
    }
    let upper = token.to_ascii_uppercase();
    if function_key_number(&upper).is_some() {
        return Some(upper);
    }
    let alias = match upper.as_str() {
        "ESCAPE" => "Esc",
        "RETURN" => "Enter",
        "DEL" => "Delete",
        "INS" => "Insert",
        "PGUP" => "PageUp",
        "PGDN" => "PageDown",
        _ => "",
    };
    if !alias.is_empty() {
        return Some(alias.to_owned());
    }
    NAMED_KEYS
        .iter()
        .find(|k| k.eq_ignore_ascii_case(token))
        .map(|k| (*k).to_owned())
}

/// Parse a hotkey spec (see module docs).
pub fn parse_hotkey(spec: &str) -> Result<HotkeySpec, PlatformError> {
    let bad = |why: &str| PlatformError::InvalidArgument(format!("hotkey {spec:?}: {why}"));
    let mut m = Modifiers::default();
    let mut key: Option<String> = None;
    for raw in spec.split('+') {
        let t = raw.trim();
        if t.is_empty() {
            return Err(bad("empty part"));
        }
        let flag = match t.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some(&mut m.ctrl),
            "shift" => Some(&mut m.shift),
            "alt" | "option" => Some(&mut m.alt),
            "win" | "super" | "meta" | "cmd" => Some(&mut m.win),
            _ => None,
        };
        match flag {
            Some(f) if *f => return Err(bad("modifier repeated")),
            Some(f) => *f = true,
            None => {
                if key.is_some() {
                    return Err(bad("more than one key"));
                }
                key = Some(canonical_key(t).ok_or_else(|| bad("unknown key"))?);
            }
        }
    }
    let key = key.ok_or_else(|| bad("no key"))?;
    let spec = HotkeySpec { modifiers: m, key };
    if !m.any() && !spec.is_function_key() {
        return Err(bad("needs a modifier"));
    }
    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> String {
        parse_hotkey(s)
            .unwrap_or_else(|e| panic!("{s}: {e}"))
            .to_string()
    }

    #[test]
    fn valid() {
        assert_eq!(ok("Ctrl+Shift+V"), "Ctrl+Shift+V");
        assert_eq!(ok(" shift + ctrl + v "), "Ctrl+Shift+V");
        assert_eq!(ok("Control+Alt+1"), "Ctrl+Alt+1");
        assert_eq!(ok("Win+space"), "Win+Space");
        assert_eq!(ok("super+escape"), "Win+Esc");
        assert_eq!(ok("F12"), "F12");
        assert_eq!(ok("alt+f4"), "Alt+F4");
        assert_eq!(ok("Ctrl+PgUp"), "Ctrl+PageUp");
        assert_eq!(ok("ctrl+backquote"), "Ctrl+Backquote");
        let s = parse_hotkey("Ctrl+Shift+V").unwrap();
        assert_eq!(
            s.modifiers,
            Modifiers {
                ctrl: true,
                shift: true,
                alt: false,
                win: false
            }
        );
        assert_eq!(s.key, "V");
    }

    #[test]
    fn invalid() {
        for s in [
            "",
            "V",
            "Ctrl",
            "Ctrl+",
            "Ctrl++V",
            "Ctrl+Ctrl+V",
            "Ctrl+V+B",
            "Ctrl+F25",
            "Ctrl+F0",
            "Ctrl+é",
            "Ctrl+Hyper",
            "Space",
        ] {
            assert!(parse_hotkey(s).is_err(), "{s:?} should fail");
        }
    }
}
