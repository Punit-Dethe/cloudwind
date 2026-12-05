//! Platform-neutral per-app clipboard capture routing rules.
//!
//! Rules are evaluated in order at capture time; the first enabled rule whose `app_key` and
//! optional `kind` match the captured item determines the target category and whether the item
//! also remains visible in History.
//!
//! Matching is allocation-free so clipboard capture stays fast and memory-light.

use serde::{Deserialize, Serialize};

use crate::{
    error::{Result, ShelfError},
    library::TypeFilter,
    model::{CategoryId, Kind, NewItem, Payload},
};

/// Pseudo-identity matching clipboard updates whose source application could not be established
/// (the neutral `"Clipboard"` source — best-effort for background or `OpenClipboard(NULL)` writers).
pub const UNKNOWN_CLIPBOARD_KEY: &str = "clipboard:unknown";

/// Friendly label for [`UNKNOWN_CLIPBOARD_KEY`].
pub const UNKNOWN_CLIPBOARD_NAME: &str = "Clipboard (unknown app)";

/// Upper bound on stored capture rules (bounds config size and capture-time scan cost).
pub const MAX_CAPTURE_RULES: usize = 64;

const MAX_KEY_BYTES: usize = 512;
const MAX_NAME_BYTES: usize = 128;

fn default_true() -> bool {
    true
}

/// One ordered rule for local clipboard captures.
///
/// - `kind: None` matches every item kind.
/// - `keep_in_history: false` (default) routes the item straight to `category` without cluttering History.
/// - `enabled: false` skips the rule (set automatically if `category` is deleted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRule {
    /// Stable normalized app identity (e.g. `exe:c:\...`, `aumid:...`, or [`UNKNOWN_CLIPBOARD_KEY`]).
    pub app_key: String,
    /// Human-readable display name shown in settings UI.
    pub app_name: String,
    /// Optional kind filter (`None` = any kind).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TypeFilter>,
    /// Destination category id.
    pub category: CategoryId,
    /// Whether matched items also appear in History (default `false`).
    #[serde(default)]
    pub keep_in_history: bool,
    /// Whether the rule is active (default `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl CaptureRule {
    /// Whether this rule targets the best-effort neutral `"Clipboard"` source.
    pub fn is_unknown_clipboard(&self) -> bool {
        self.app_key.eq_ignore_ascii_case(UNKNOWN_CLIPBOARD_KEY)
    }

    /// Allocation-free match against a captured item's source key, kind, and payload.
    pub fn matches_parts(&self, app_key: Option<&str>, kind: Kind, payload: &Payload) -> bool {
        if !self.enabled {
            return false;
        }
        let candidate = app_key
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .unwrap_or(UNKNOWN_CLIPBOARD_KEY);
        if !self.app_key.eq_ignore_ascii_case(candidate) {
            return false;
        }
        self.kind
            .is_none_or(|filter| filter.matches_payload(kind, payload))
    }

    /// Allocation-free match against a [`NewItem`].
    pub fn matches(&self, item: &NewItem) -> bool {
        let key = item.origin.app.as_ref().and_then(|app| app.key.as_deref());
        self.matches_parts(key, item.kind, &item.payload)
    }
}

/// First enabled matching rule in `rules` wins.
pub fn match_capture_rule<'a>(
    rules: &'a [CaptureRule],
    app_key: Option<&str>,
    kind: Kind,
    payload: &Payload,
) -> Option<&'a CaptureRule> {
    rules
        .iter()
        .find(|rule| rule.matches_parts(app_key, kind, payload))
}

/// Disable every enabled rule targeting `deleted`. Returns `true` if any rule changed.
pub fn disable_rules_for_category(rules: &mut [CaptureRule], deleted: &CategoryId) -> bool {
    let mut changed = false;
    for rule in rules {
        if rule.enabled && rule.category == *deleted {
            rule.enabled = false;
            changed = true;
        }
    }
    changed
}

/// Canonicalize a rule app key for storage (trimmed; lowercased for case-insensitive schemes).
pub fn normalize_app_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case(UNKNOWN_CLIPBOARD_KEY) {
        return UNKNOWN_CLIPBOARD_KEY.to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("exe:") || lower.starts_with("aumid:") || lower.starts_with("bundle:") {
        lower
    } else {
        trimmed.to_owned()
    }
}

/// Trim/normalize and validate a rule list before persisting it in settings.
pub fn normalize_and_validate_rules(rules: &mut [CaptureRule]) -> Result<()> {
    if rules.len() > MAX_CAPTURE_RULES {
        return Err(ShelfError::InvalidInput(format!(
            "at most {MAX_CAPTURE_RULES} capture rules are supported"
        )));
    }
    for (idx, rule) in rules.iter_mut().enumerate() {
        rule.app_key = normalize_app_key(&rule.app_key);
        if rule.app_key.is_empty()
            || rule.app_key.len() > MAX_KEY_BYTES
            || rule.app_key.chars().any(char::is_control)
        {
            return Err(ShelfError::InvalidInput(format!(
                "capture rule #{} has an invalid app identity",
                idx + 1
            )));
        }
        let name = rule.app_name.trim();
        if name.is_empty() {
            if rule.is_unknown_clipboard() {
                rule.app_name = UNKNOWN_CLIPBOARD_NAME.to_owned();
            } else {
                return Err(ShelfError::InvalidInput(format!(
                    "capture rule #{} is missing an app display name",
                    idx + 1
                )));
            }
        } else if name.len() > MAX_NAME_BYTES || name.chars().any(char::is_control) {
            return Err(ShelfError::InvalidInput(format!(
                "capture rule #{} has an invalid app name",
                idx + 1
            )));
        } else {
            rule.app_name = name.to_owned();
        }
        let cat = rule.category.0.trim();
        if cat.is_empty() || cat.len() > MAX_NAME_BYTES || cat.chars().any(char::is_control) {
            return Err(ShelfError::InvalidInput(format!(
                "capture rule #{} is missing a target category",
                idx + 1
            )));
        }
        rule.category = CategoryId(cat.to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Lane, Origin, SourceApp};

    fn rule(
        app_key: &str,
        kind: Option<TypeFilter>,
        category: &str,
        keep_in_history: bool,
    ) -> CaptureRule {
        CaptureRule {
            app_key: app_key.into(),
            app_name: "App".into(),
            kind,
            category: CategoryId(category.into()),
            keep_in_history,
            enabled: true,
        }
    }

    fn text_item(key: Option<&str>, text: &str) -> NewItem {
        let app = key.map(|k| SourceApp {
            name: "App".into(),
            key: Some(k.into()),
            icon_png: None,
        });
        NewItem::from_text(Lane::Clipboard, text, Origin::pc(app), 100)
    }

    #[test]
    fn first_enabled_match_wins_and_kind_filters_work() {
        let zen = r"exe:c:\program files\zen browser\zen.exe";
        let rules = vec![
            rule(zen, Some(TypeFilter::Link), "cat-links", false),
            rule(zen, Some(TypeFilter::Code), "cat-code", true),
            rule(zen, Some(TypeFilter::Color), "cat-colors", false),
            rule(zen, None, "cat-all-zen", false),
        ];

        let link = text_item(Some(zen), "https://example.com/post");
        assert_eq!(
            match_capture_rule(&rules, Some(zen), link.kind, &link.payload)
                .map(|r| r.category.as_str()),
            Some("cat-links")
        );

        let code = text_item(Some(zen), "fn main() {\n    println!(\"hi\");\n}");
        assert_eq!(
            match_capture_rule(&rules, Some(zen), code.kind, &code.payload)
                .map(|r| (r.category.as_str(), r.keep_in_history)),
            Some(("cat-code", true))
        );

        let color = text_item(Some(zen), "#0a84ff");
        assert_eq!(
            match_capture_rule(&rules, Some(zen), color.kind, &color.payload)
                .map(|r| r.category.as_str()),
            Some("cat-colors")
        );

        let plain = text_item(Some(zen), "just a sentence");
        assert_eq!(
            match_capture_rule(&rules, Some(zen), plain.kind, &plain.payload)
                .map(|r| r.category.as_str()),
            Some("cat-all-zen")
        );

        // Case-insensitive app key match.
        let upper = r"EXE:C:\PROGRAM FILES\ZEN BROWSER\ZEN.EXE";
        assert_eq!(
            match_capture_rule(&rules, Some(upper), plain.kind, &plain.payload)
                .map(|r| r.category.as_str()),
            Some("cat-all-zen")
        );

        // Image and file kinds.
        let image = NewItem::from_file(
            Lane::Clipboard,
            "/tmp/shot.png",
            128,
            "image/png",
            None,
            Origin::pc(Some(SourceApp {
                name: "Zen".into(),
                key: Some(zen.into()),
                icon_png: None,
            })),
            100,
        );
        let img_rules = vec![
            rule(zen, Some(TypeFilter::File), "cat-files", false),
            rule(zen, Some(TypeFilter::Image), "cat-images", false),
        ];
        assert_eq!(
            match_capture_rule(&img_rules, Some(zen), image.kind, &image.payload)
                .map(|r| r.category.as_str()),
            Some("cat-images")
        );
    }

    #[test]
    fn unknown_clipboard_pseudo_identity_matches_neutral_source() {
        let rules = vec![rule(UNKNOWN_CLIPBOARD_KEY, Some(TypeFilter::Text), "cat-stt", false)];
        let neutral = NewItem::from_text(
            Lane::Clipboard,
            "transcribed voice note",
            Origin::pc(Some(SourceApp {
                name: "Clipboard".into(),
                key: None,
                icon_png: None,
            })),
            100,
        );
        assert!(rules[0].is_unknown_clipboard());
        assert!(rules[0].matches(&neutral));

        let no_app = NewItem::from_text(Lane::Clipboard, "no app", Origin::pc(None), 100);
        assert!(rules[0].matches(&no_app));

        let known = text_item(Some(r"exe:c:\windows\notepad.exe"), "from notepad");
        assert!(!rules[0].matches(&known));
    }

    #[test]
    fn disable_rules_for_deleted_category_skips_disabled_rules() {
        let mut rules = vec![
            rule("exe:a.exe", None, "cat-stt", false),
            rule("exe:a.exe", None, "cat-backup", true),
        ];
        assert!(disable_rules_for_category(&mut rules, &CategoryId("cat-stt".into())));
        assert!(!rules[0].enabled);
        assert!(rules[1].enabled);
        assert!(!disable_rules_for_category(&mut rules, &CategoryId("cat-stt".into())));

        let item = text_item(Some("exe:a.exe"), "hello");
        assert_eq!(
            match_capture_rule(&rules, Some("exe:a.exe"), item.kind, &item.payload)
                .map(|r| r.category.as_str()),
            Some("cat-backup")
        );
    }

    #[test]
    fn validation_and_serde_defaults() {
        let json = r#"{"app_key":"CLIPBOARD:UNKNOWN","app_name":"","category":"cat-1"}"#;
        let mut parsed: CaptureRule = serde_json::from_str(json).unwrap();
        assert!(!parsed.keep_in_history);
        assert!(parsed.enabled);
        assert_eq!(parsed.kind, None);
        normalize_and_validate_rules(std::slice::from_mut(&mut parsed)).unwrap();
        assert_eq!(parsed.app_key, UNKNOWN_CLIPBOARD_KEY);
        assert_eq!(parsed.app_name, UNKNOWN_CLIPBOARD_NAME);

        let mut bad = vec![rule("", None, "cat-1", false)];
        assert!(normalize_and_validate_rules(&mut bad).is_err());

        let mut too_many: Vec<_> = (0..=MAX_CAPTURE_RULES)
            .map(|i| rule(&format!("exe:app{i}.exe"), None, "cat-1", false))
            .collect();
        assert!(normalize_and_validate_rules(&mut too_many).is_err());
    }
}
