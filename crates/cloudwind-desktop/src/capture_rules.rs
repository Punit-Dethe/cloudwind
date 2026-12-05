//! Capture routing rules controller for the desktop Settings page.
//!
//! Keeps all rule-list, recent-source-app icon caching, category lookup, and inline editor state
//! self-contained so `settings.rs` stays minimal.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    thread,
};

use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel, Weak};

use crate::{
    api::Api,
    CaptureRuleView, CaptureRulesState, MainWindow, RuleCategoryOption, SettingsState,
    SourceAppOption,
};

pub const UNKNOWN_CLIPBOARD_KEY: &str = "clipboard:unknown";
pub const UNKNOWN_CLIPBOARD_NAME: &str = "Clipboard (unknown app)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureRuleDto {
    pub app_key: String,
    pub app_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub category: String,
    #[serde(default)]
    pub keep_in_history: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct SourceAppDto {
    key: String,
    name: String,
    #[serde(default)]
    has_icon: bool,
    #[serde(default)]
    icon_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct OverviewDto {
    #[serde(default)]
    categories: Vec<CategoryDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct CategoryDto {
    id: String,
    name: String,
}

#[derive(Default)]
struct RulesCache {
    rules: Vec<CaptureRuleDto>,
    source_apps: Vec<SourceAppDto>,
    categories: Vec<CategoryDto>,
    icons: HashMap<String, Image>,
    icon_requests: HashMap<String, bool>,
}

thread_local! {
    static CACHE: RefCell<Rc<RefCell<RulesCache>>> = RefCell::new(Rc::new(RefCell::new(RulesCache::default())));
}

fn cache() -> Rc<RefCell<RulesCache>> {
    CACHE.with(|c| c.borrow().clone())
}

pub fn attach(window: &MainWindow, api: Api) {
    let weak = window.as_weak();
    let s = window.global::<CaptureRulesState>();

    {
        let weak = weak.clone();
        s.on_open_add_editor(move || {
            let Some(w) = weak.upgrade() else { return };
            let st = w.global::<CaptureRulesState>();
            let c = cache();
            let guard = c.borrow();
            let (first_key, first_name) = guard
                .source_apps
                .first()
                .map(|a| (a.key.clone(), a.name.clone()))
                .unwrap_or_else(|| {
                    (
                        UNKNOWN_CLIPBOARD_KEY.to_owned(),
                        UNKNOWN_CLIPBOARD_NAME.to_owned(),
                    )
                });
            let first_cat = guard
                .categories
                .first()
                .map(|c| c.id.clone())
                .unwrap_or_default();
            drop(guard);
            st.set_editing_index(-1);
            st.set_draft_app_key(first_key.into());
            st.set_draft_app_name(first_name.into());
            st.set_draft_kind("".into());
            st.set_draft_category_id(first_cat.into());
            st.set_draft_keep_in_history(false);
            st.set_draft_enabled(true);
            st.set_editor_open(true);
        });
    }

    {
        let weak = weak.clone();
        s.on_open_edit_editor(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let c = cache();
            let guard = c.borrow();
            let Some(rule) = guard.rules.get(idx.max(0) as usize).cloned() else {
                return;
            };
            let fallback_cat = guard
                .categories
                .first()
                .map(|cat| cat.id.clone())
                .unwrap_or_default();
            let cat_exists = guard.categories.iter().any(|cat| cat.id == rule.category);
            drop(guard);

            let st = w.global::<CaptureRulesState>();
            st.set_editing_index(idx);
            st.set_draft_app_key(rule.app_key.into());
            st.set_draft_app_name(rule.app_name.into());
            st.set_draft_kind(rule.kind.unwrap_or_default().into());
            st.set_draft_category_id(if cat_exists { rule.category } else { fallback_cat }.into());
            st.set_draft_keep_in_history(rule.keep_in_history);
            st.set_draft_enabled(if cat_exists { rule.enabled } else { true });
            st.set_editor_open(true);
            // Ensure the rule's app appears in the picker even if not in recent items.
            sync_ui(&w);
        });
    }

    {
        let weak = weak.clone();
        s.on_cancel_editor(move || {
            if let Some(w) = weak.upgrade() {
                w.global::<CaptureRulesState>().set_editor_open(false);
            }
        });
    }

    {
        let weak = weak.clone();
        s.on_select_draft_app(move |key, name| {
            if let Some(w) = weak.upgrade() {
                let st = w.global::<CaptureRulesState>();
                st.set_draft_app_key(key);
                st.set_draft_app_name(name);
            }
        });
    }

    {
        let weak = weak.clone();
        s.on_select_draft_kind(move |kind| {
            if let Some(w) = weak.upgrade() {
                w.global::<CaptureRulesState>().set_draft_kind(kind);
            }
        });
    }

    {
        let weak = weak.clone();
        s.on_select_draft_category(move |cat_id| {
            if let Some(w) = weak.upgrade() {
                w.global::<CaptureRulesState>().set_draft_category_id(cat_id);
            }
        });
    }

    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_editor(move || {
            let Some(w) = weak.upgrade() else { return };
            let st = w.global::<CaptureRulesState>();
            let app_key = st.get_draft_app_key().to_string();
            let app_name = st.get_draft_app_name().to_string();
            let kind_raw = st.get_draft_kind().to_string();
            let category = st.get_draft_category_id().to_string();
            if app_key.trim().is_empty() || category.trim().is_empty() {
                set_feedback(&weak, "Pick a source app and a target category", true);
                return;
            }
            let new_rule = CaptureRuleDto {
                app_key,
                app_name,
                kind: (!kind_raw.trim().is_empty()).then_some(kind_raw),
                category,
                keep_in_history: st.get_draft_keep_in_history(),
                enabled: st.get_draft_enabled(),
            };
            let editing = st.get_editing_index();
            let mut next = cache().borrow().rules.clone();
            if editing >= 0 && (editing as usize) < next.len() {
                next[editing as usize] = new_rule;
            } else {
                next.push(new_rule);
            }
            st.set_editor_open(false);
            save_rules(weak.clone(), api.clone(), next, "Capture routing rule saved");
        });
    }

    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_toggle_rule_enabled(move |idx, enabled| {
            let mut next = cache().borrow().rules.clone();
            if let Some(rule) = next.get_mut(idx.max(0) as usize) {
                rule.enabled = enabled;
                save_rules(
                    weak.clone(),
                    api.clone(),
                    next,
                    if enabled {
                        "Capture rule enabled"
                    } else {
                        "Capture rule disabled"
                    },
                );
            }
        });
    }

    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_move_rule_up(move |idx| {
            let i = idx.max(0) as usize;
            let mut next = cache().borrow().rules.clone();
            if i > 0 && i < next.len() {
                next.swap(i - 1, i);
                save_rules(weak.clone(), api.clone(), next, "Capture rule order updated");
            }
        });
    }

    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_move_rule_down(move |idx| {
            let i = idx.max(0) as usize;
            let mut next = cache().borrow().rules.clone();
            if i + 1 < next.len() {
                next.swap(i, i + 1);
                save_rules(weak.clone(), api.clone(), next, "Capture rule order updated");
            }
        });
    }

    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_delete_rule(move |idx| {
            let i = idx.max(0) as usize;
            let mut next = cache().borrow().rules.clone();
            if i < next.len() {
                next.remove(i);
                save_rules(weak.clone(), api.clone(), next, "Capture rule removed");
            }
        });
    }
}

/// Apply rules received inside `/api/settings`.
pub fn apply_rules(w: &MainWindow, rules: Vec<CaptureRuleDto>) {
    let changed = {
        let c = cache();
        let mut g = c.borrow_mut();
        if g.rules == rules {
            false
        } else {
            g.rules = rules;
            true
        }
    };
    if changed {
        sync_ui(w);
    }
}

/// Fetch recent source apps and existing categories in the background without touching editor drafts.
pub fn refresh_metadata(weak: Weak<MainWindow>, api: Api) {
    thread::spawn(move || {
        let apps: anyhow::Result<Vec<SourceAppDto>> = api.get("/api/shelf/source-apps");
        let overview: anyhow::Result<OverviewDto> = api.get("/api/shelf/overview");
        let api_icons = api.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut changed = false;
            let mut to_fetch: Vec<(String, String)> = Vec::new();
            {
                let c = cache();
                let mut g = c.borrow_mut();
                if let Ok(apps) = apps {
                    for app in &apps {
                        if let Some(url) = app.icon_url.as_ref() {
                            if !g.icons.contains_key(&app.key)
                                && !g.icon_requests.contains_key(&app.key)
                            {
                                g.icon_requests.insert(app.key.clone(), true);
                                to_fetch.push((app.key.clone(), url.clone()));
                            }
                        }
                    }
                    if g.source_apps != apps {
                        g.source_apps = apps;
                        changed = true;
                    }
                }
                if let Ok(ov) = overview {
                    if g.categories != ov.categories {
                        g.categories = ov.categories;
                        changed = true;
                    }
                }
            }
            if changed {
                sync_ui(&w);
            }
            if !to_fetch.is_empty() {
                fetch_icons(weak, api_icons, to_fetch);
            }
        });
    });
}

fn fetch_icons(weak: Weak<MainWindow>, api: Api, items: Vec<(String, String)>) {
    thread::spawn(move || {
        let mut decoded: Vec<(String, u32, u32, Vec<u8>)> = Vec::new();
        for (key, url) in items {
            if let Ok(bytes) = api.get_bytes(&url) {
                if let Ok(img) = image::load_from_memory(&bytes) {
                    let rgba = img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    decoded.push((key, w, h, rgba.into_raw()));
                }
            }
        }
        if decoded.is_empty() {
            return;
        }
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            {
                let c = cache();
                let mut g = c.borrow_mut();
                for (key, width, height, rgba) in decoded {
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, width, height);
                    g.icons.insert(key, Image::from_rgba8(buf));
                }
            }
            sync_ui(&w);
        });
    });
}

fn save_rules(weak: Weak<MainWindow>, api: Api, rules: Vec<CaptureRuleDto>, ok_msg: &'static str) {
    thread::spawn(move || {
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            shelf: Option<ShelfRulesOnly>,
        }
        #[derive(Deserialize)]
        struct ShelfRulesOnly {
            #[serde(default)]
            capture_rules: Vec<CaptureRuleDto>,
        }

        let res: anyhow::Result<Resp> = api.post(
            "/api/settings",
            &serde_json::json!({ "shelf": { "capture_rules": rules } }),
        );
        let _ = slint::invoke_from_event_loop(move || match res {
            Ok(resp) => {
                if let Some(w) = weak.upgrade() {
                    if let Some(shelf) = resp.shelf {
                        apply_rules(&w, shelf.capture_rules);
                    }
                }
                set_feedback(&weak, ok_msg, false);
            }
            Err(err) => {
                set_feedback(&weak, &format!("{err}"), true);
            }
        });
    });
}

fn kind_label(kind: Option<&str>) -> &'static str {
    match kind {
        Some("text") => "Text",
        Some("link") => "Links",
        Some("image") => "Images",
        Some("file") => "Files",
        Some("color") => "Colors",
        Some("code") => "Code",
        _ => "Any type",
    }
}

fn sync_ui(w: &MainWindow) {
    let c = cache();
    let g = c.borrow();
    let st = w.global::<CaptureRulesState>();

    let rule_views: Vec<CaptureRuleView> = g
        .rules
        .iter()
        .map(|r| {
            let cat = g.categories.iter().find(|c| c.id == r.category);
            let category_missing = !g.categories.is_empty() && cat.is_none();
            let category_name = cat
                .map(|c| c.name.clone())
                .unwrap_or_else(|| r.category.clone());
            let icon = g.icons.get(&r.app_key).cloned();
            CaptureRuleView {
                app_key: r.app_key.as_str().into(),
                app_name: r.app_name.as_str().into(),
                kind: r.kind.as_deref().unwrap_or("").into(),
                kind_label: kind_label(r.kind.as_deref()).into(),
                category_id: r.category.as_str().into(),
                category_name: category_name.into(),
                category_missing,
                keep_in_history: r.keep_in_history,
                enabled: r.enabled,
                is_unknown_clipboard: r.app_key.eq_ignore_ascii_case(UNKNOWN_CLIPBOARD_KEY),
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
            }
        })
        .collect();
    st.set_rules(ModelRc::new(VecModel::from(rule_views)));

    let mut app_options: Vec<SourceAppOption> = g
        .source_apps
        .iter()
        .map(|a| {
            let icon = g.icons.get(&a.key).cloned();
            SourceAppOption {
                key: a.key.as_str().into(),
                name: a.name.as_str().into(),
                is_unknown_clipboard: false,
                has_icon: icon.is_some(),
                icon: icon.unwrap_or_default(),
            }
        })
        .collect();

    // Include any app already referenced by a draft/existing rule if not yet in recent apps.
    let draft_key = st.get_draft_app_key().to_string();
    let draft_name = st.get_draft_app_name().to_string();
    if !draft_key.is_empty()
        && !draft_key.eq_ignore_ascii_case(UNKNOWN_CLIPBOARD_KEY)
        && !app_options.iter().any(|a| a.key.as_str() == draft_key)
    {
        let icon = g.icons.get(&draft_key).cloned();
        app_options.push(SourceAppOption {
            key: draft_key.into(),
            name: if draft_name.is_empty() { "Custom app".into() } else { draft_name.into() },
            is_unknown_clipboard: false,
            has_icon: icon.is_some(),
            icon: icon.unwrap_or_default(),
        });
    }

    // Always append the built-in best-effort "Clipboard (unknown app)" option.
    app_options.push(SourceAppOption {
        key: UNKNOWN_CLIPBOARD_KEY.into(),
        name: UNKNOWN_CLIPBOARD_NAME.into(),
        is_unknown_clipboard: true,
        has_icon: false,
        icon: Image::default(),
    });
    st.set_source_apps(ModelRc::new(VecModel::from(app_options)));

    let cat_options: Vec<RuleCategoryOption> = g
        .categories
        .iter()
        .map(|c| RuleCategoryOption {
            id: c.id.as_str().into(),
            name: c.name.as_str().into(),
        })
        .collect();
    st.set_categories(ModelRc::new(VecModel::from(cat_options)));
}

fn set_feedback(weak: &Weak<MainWindow>, msg: &str, is_error: bool) {
    if let Some(w) = weak.upgrade() {
        let s = w.global::<SettingsState>();
        s.set_feedback(msg.into());
        s.set_feedback_error(is_error);
    }
}
