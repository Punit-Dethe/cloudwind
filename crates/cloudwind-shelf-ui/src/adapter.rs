//! Model adapter: converts `cloudwind-shelf-core` models into Slint UI structs, manages
//! virtualized horizontal window slicing, multi-select state, and empty-state messaging.

use std::collections::HashSet;

use cloudwind_shelf_core::{
    Category, Counts, Device, DeviceId, DeviceType, Item, ItemId, Kind, Lane, Payload, Query,
    SendProgress, SendState,
};
use slint::{Color, Image, SharedString};

use crate::{
    format::{
        extract_domain, file_extension_badge, format_relative_time, format_size,
        format_ttl_countdown, item_primary_text, parse_hex_rgba, source_badge_info,
        use_dark_text_on_color,
    },
    placeholder::ThumbnailCache,
    CardData, CardKind, CategoryOption, DeviceChipData, SendStatusData, TabChipData,
};

/// Which tab is active in Normal mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveTab {
    Favorites,
    All,
    QuickSend,
    History,
    Category(String),
}

impl ActiveTab {
    pub fn from_tab_id(id: &str) -> Self {
        match id {
            "favorites" => Self::Favorites,
            "all" => Self::All,
            "quick-send" => Self::QuickSend,
            "history" => Self::History,
            other => Self::Category(other.to_owned()),
        }
    }

    pub fn tab_id(&self) -> String {
        match self {
            Self::Favorites => "favorites".to_owned(),
            Self::All => "all".to_owned(),
            Self::QuickSend => "quick-send".to_owned(),
            Self::History => "history".to_owned(),
            Self::Category(id) => id.clone(),
        }
    }

    pub fn to_query(&self, search_query: &str) -> Query {
        let trimmed = search_query.trim();
        if !trimmed.is_empty() {
            return Query::Search(trimmed.to_owned());
        }
        match self {
            Self::Favorites => Query::Favorites,
            Self::All => Query::All,
            Self::QuickSend => Query::Lane(Lane::QuickSend),
            Self::History => Query::Lane(Lane::Clipboard),
            Self::Category(id) => Query::Category(id.as_str().into()),
        }
    }
}

/// Computes the half-open slice range `[start, end)` to materialize for horizontal virtualization.
///
/// Always includes a 2-card overscan buffer on each side so rapid scrolling never flashes blanks,
/// while keeping the materialized Slint model tiny (typically <= 14 items even for 500+ items).
pub fn virtualized_window(
    total: usize,
    first_visible: usize,
    visible_count: usize,
) -> (usize, usize) {
    if total == 0 {
        return (0, 0);
    }
    let overscan = 2;
    let clamped_first = first_visible.min(total.saturating_sub(1));
    let start = clamped_first.saturating_sub(overscan);
    let count = visible_count.max(1);
    let end = (clamped_first + count + overscan).min(total);
    (start, end)
}

/// Build the tab chips list (`History` + user categories; Favorites, All, and Quick Send are
/// dedicated leading icon/lane chips in the Slint header).
pub fn build_tab_chips(
    counts: &Counts,
    categories: &[Category],
    active: &ActiveTab,
    searching: bool,
) -> Vec<TabChipData> {
    let mut chips = Vec::with_capacity(1 + categories.len());
    chips.push(TabChipData {
        id: "history".into(),
        label: "History".into(),
        count: counts.clipboard.min(i32::MAX as u32) as i32,
        active: !searching && *active == ActiveTab::History,
        is_category: false,
    });
    for cat in categories {
        let is_active =
            !searching && matches!(active, ActiveTab::Category(cid) if cid == cat.id.as_str());
        chips.push(TabChipData {
            id: cat.id.as_str().into(),
            label: cat.name.as_str().into(),
            count: counts.category(&cat.id).min(i32::MAX as u32) as i32,
            active: is_active,
            is_category: true,
        });
    }
    chips
}

/// Build the category options used by both the Move-to-category popup and Drag-mode drop slots.
pub fn build_category_options(counts: &Counts, categories: &[Category]) -> Vec<CategoryOption> {
    categories
        .iter()
        .map(|cat| CategoryOption {
            id: cat.id.as_str().into(),
            name: cat.name.as_str().into(),
            count: counts.category(&cat.id).min(i32::MAX as u32) as i32,
        })
        .collect()
}

/// Build device chips for the Quick Send drop box and select a reachable or queueable target.
pub fn build_device_chips(
    devices: &[Device],
    selected_id: Option<&DeviceId>,
) -> (Vec<DeviceChipData>, Option<DeviceId>, String) {
    let resolved_selected = selected_id
        .filter(|id| devices.iter().any(|d| &d.id == *id && d.can_send()))
        .cloned()
        .or_else(|| devices.iter().find(|d| d.online).map(|d| d.id.clone()))
        .or_else(|| devices.iter().find(|d| d.can_send()).map(|d| d.id.clone()));

    let mut selected_alias = String::new();
    let chips = devices
        .iter()
        .map(|d| {
            let is_selected = resolved_selected.as_ref() == Some(&d.id);
            if is_selected {
                selected_alias = d.alias.clone();
            }
            DeviceChipData {
                id: d.id.0.as_str().into(),
                alias: d.alias.as_str().into(),
                model: d.model.as_deref().unwrap_or("").into(),
                device_type: match d.device_type {
                    DeviceType::Mobile => "mobile",
                    DeviceType::Desktop => "desktop",
                    DeviceType::Web => "web",
                    DeviceType::Headless => "headless",
                    DeviceType::Server => "server",
                }
                .into(),
                online: d.online,
                sendable: d.can_send(),
                trusted: d.trusted,
                selected: is_selected,
            }
        })
        .collect();

    (chips, resolved_selected, selected_alias)
}

/// Convert a [`SendProgress`] snapshot into a Slint [`SendStatusData`].
pub fn build_send_status(target_alias: &str, progress: &SendProgress) -> SendStatusData {
    let (state_label, is_error, is_done) = match &progress.state {
        SendState::Pending => (format!("Connecting to {target_alias}..."), false, false),
        SendState::Queued => ("Waiting for phone".to_owned(), false, false),
        SendState::AwaitingAccept => (format!("Waiting for {target_alias}..."), false, false),
        SendState::NeedsPin => (format!("Enter PIN for {target_alias}"), false, false),
        SendState::Sending => (format!("Sending to {target_alias}..."), false, false),
        SendState::Done => (format!("Sent to {target_alias}"), false, true),
        SendState::Rejected => (format!("{target_alias} declined"), true, false),
        SendState::Cancelled => ("Transfer cancelled".to_owned(), false, false),
        SendState::Expired => ("Transfer expired".to_owned(), false, false),
        SendState::Failed(err) => (format!("Failed: {err}"), true, false),
    };

    let detail = if progress.bytes_total > 0 {
        format!(
            "{} / {}  ·  {}/{} items",
            format_size(progress.bytes_sent),
            format_size(progress.bytes_total),
            progress.items_done,
            progress.items_total.max(1)
        )
    } else {
        format!(
            "{}/{} items",
            progress.items_done,
            progress.items_total.max(1)
        )
    };

    SendStatusData {
        active: true,
        state_label: state_label.into(),
        target_alias: target_alias.into(),
        progress: if progress.state == SendState::Queued && progress.bytes_total == 0 {
            0.0
        } else {
            progress.fraction()
        },
        detail: detail.into(),
        is_error,
        is_done,
        finished: progress.state.is_finished(),
        needs_pin: progress.state == SendState::NeedsPin,
        queued: progress.state == SendState::Queued,
    }
}

pub fn empty_send_status() -> SendStatusData {
    SendStatusData {
        active: false,
        state_label: SharedString::default(),
        target_alias: SharedString::default(),
        progress: 0.0,
        detail: SharedString::default(),
        is_error: false,
        is_done: false,
        finished: false,
        needs_pin: false,
        queued: false,
    }
}

/// Tailored empty-state title and subtitle for the current tab or search query.
pub fn empty_state_copy(
    active: &ActiveTab,
    search_query: &str,
    categories: &[Category],
) -> (String, String) {
    let q = search_query.trim();
    if !q.is_empty() {
        return (
            format!("No matches for \"{q}\""),
            "Try searching by filename, URL, text snippet, or source app.".to_owned(),
        );
    }
    match active {
        ActiveTab::Favorites => (
            "No favorites yet".to_owned(),
            "Star any card to pin it permanently and exempt it from expiry.".to_owned(),
        ),
        ActiveTab::All => (
            "Your shelf is empty".to_owned(),
            "Copy something on this PC or send a file from your phone to get started.".to_owned(),
        ),
        ActiveTab::QuickSend => (
            "No Quick Send items".to_owned(),
            "Files and notes sent from your phone appear here with automatic expiry.".to_owned(),
        ),
        ActiveTab::History => (
            "History is empty".to_owned(),
            "Copied text, links, colors, images, and files will show up here.".to_owned(),
        ),
        ActiveTab::Category(cid) => {
            let name = categories
                .iter()
                .find(|c| c.id.as_str() == cid)
                .map(|c| c.name.as_str())
                .unwrap_or("this category");
            (
                format!("No items in {name}"),
                "Move cards here or drop files onto this category in Drag Mode to keep them forever."
                    .to_owned(),
            )
        }
    }
}

/// Convert a single [`Item`] into a Slint [`CardData`].
pub fn item_to_card_data(
    item: &Item,
    model_index: usize,
    now: u64,
    selected: bool,
    focused: bool,
    card_bg_rgb: (u8, u8, u8),
    thumbs: &mut ThumbnailCache,
) -> CardData {
    let kind = match item.kind {
        Kind::Image => CardKind::Image,
        Kind::Video => CardKind::Video,
        Kind::File => CardKind::File,
        Kind::Text => CardKind::Text,
        Kind::Link => CardKind::Link,
        Kind::Color => CardKind::Color,
    };

    let (title, subtitle, body_text, size_text, file_ext, file_ext_color, has_preview_image) =
        match (&item.kind, &item.payload) {
            (Kind::Image | Kind::Video, Payload::File { name, size, .. }) => (
                name.clone(),
                String::new(),
                String::new(),
                format_size(*size),
                String::new(),
                Color::from_rgb_u8(59, 130, 246),
                true,
            ),
            (Kind::File, Payload::File { name, size, .. }) => {
                let ext = file_extension_badge(name);
                let ext_color = color_for_extension(&ext);
                (
                    name.clone(),
                    String::new(),
                    String::new(),
                    format_size(*size),
                    ext,
                    ext_color,
                    false,
                )
            }
            (Kind::Text, Payload::Text(t)) => (
                item_primary_text(item),
                String::new(),
                t.trim().to_owned(),
                String::new(),
                String::new(),
                Color::from_rgb_u8(59, 130, 246),
                false,
            ),
            (Kind::Link, Payload::Url(url)) => {
                let domain = extract_domain(url);
                let meta_title = item
                    .link_meta
                    .as_ref()
                    .and_then(|m| m.title.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let has_preview = meta_title.is_some()
                    || item.link_meta.as_ref().is_some_and(|m| m.image.is_some());
                if has_preview {
                    (
                        meta_title.unwrap_or(&domain).to_owned(),
                        domain,
                        String::new(),
                        String::new(),
                        String::new(),
                        Color::from_rgb_u8(10, 132, 255),
                        true,
                    )
                } else {
                    // Domain-only fallback (no link preview opted in / fetched)
                    let path_part = url
                        .trim()
                        .split_once(&domain)
                        .map(|(_, rest)| rest.trim_start_matches('/'))
                        .filter(|s| !s.is_empty())
                        .unwrap_or(url.as_str());
                    (
                        domain,
                        path_part.to_owned(),
                        String::new(),
                        String::new(),
                        String::new(),
                        Color::from_rgb_u8(10, 132, 255),
                        false,
                    )
                }
            }
            (Kind::Color, Payload::Hex(hex)) => (
                hex.clone(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                Color::from_rgb_u8(10, 132, 255),
                false,
            ),
            _ => (
                item_primary_text(item),
                String::new(),
                item_primary_text(item),
                String::new(),
                String::new(),
                Color::from_rgb_u8(10, 132, 255),
                false,
            ),
        };

    let (swatch_color, swatch_dark_text) = match &item.payload {
        Payload::Hex(hex) => {
            let rgba = parse_hex_rgba(hex).unwrap_or((0, 128, 255, 255));
            let dark_text = use_dark_text_on_color(rgba, card_bg_rgb);
            (
                Color::from_argb_u8(rgba.3, rgba.0, rgba.1, rgba.2),
                dark_text,
            )
        }
        _ => (Color::from_argb_u8(0, 0, 0, 0), false),
    };

    let thumbnail = if has_preview_image {
        thumbs.get_or_load(item).unwrap_or_default()
    } else {
        Image::default()
    };

    let (source_name, source_monogram, (sr, sg, sb)) = source_badge_info(&item.origin);
    let source_icon = item
        .origin
        .app
        .as_ref()
        .and_then(|a| a.icon_png.as_deref().map(|b| (a.name.as_str(), b)))
        .and_then(|(name, bytes)| thumbs.get_or_decode_icon(name, bytes));
    let has_source_icon = source_icon.is_some();

    let ttl_text = if item.lane == Lane::QuickSend {
        // Compact form for the card footer pill: "expires in 3h" -> "3h left".
        format_ttl_countdown(item, now)
            .map(|t| match t.strip_prefix("expires in ") {
                Some(rest) => format!("{rest} left"),
                None => t,
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    CardData {
        model_index: model_index as i32,
        id: item.id.as_str().into(),
        kind,
        is_quick_send: item.lane == Lane::QuickSend,
        can_save: item.lane == Lane::QuickSend && item.expires_at.is_some(),
        title: title.into(),
        subtitle: subtitle.into(),
        body_text: body_text.into(),
        has_preview_image,
        thumbnail,
        swatch_color,
        swatch_dark_text,
        file_ext: file_ext.into(),
        file_ext_color,
        size_text: size_text.into(),
        relative_time: format_relative_time(item.created_at, now).into(),
        ttl_text: ttl_text.into(),
        source_name: source_name.into(),
        source_monogram: source_monogram.into(),
        source_badge_color: Color::from_rgb_u8(sr, sg, sb),
        has_source_icon,
        source_icon: source_icon.unwrap_or_default(),
        favorite: item.favorite,
        category_id: item
            .category
            .as_ref()
            .map(|c| c.as_str())
            .unwrap_or("")
            .into(),
        selected,
        focused,
    }
}

fn color_for_extension(ext: &str) -> Color {
    match ext {
        "PDF" => Color::from_rgb_u8(220, 38, 38),
        "XLS" | "XLSX" | "CSV" => Color::from_rgb_u8(22, 163, 74),
        "DOC" | "DOCX" | "TXT" | "MD" => Color::from_rgb_u8(37, 99, 235),
        "ZIP" | "7Z" | "TAR" | "GZ" | "RAR" => Color::from_rgb_u8(217, 119, 6),
        "M4A" | "MP3" | "WAV" | "FLAC" | "OGG" => Color::from_rgb_u8(147, 51, 234),
        "RS" | "TS" | "JS" | "PY" | "JSON" | "TOML" => Color::from_rgb_u8(14, 165, 233),
        _ => Color::from_rgb_u8(71, 85, 105),
    }
}

/// Manages single-click, Ctrl-click toggle, and Shift-click range selection across the current list.
#[derive(Debug, Default)]
pub struct SelectionState {
    pub selected: HashSet<ItemId>,
    pub anchor_index: Option<usize>,
    pub focused_index: usize,
}

impl SelectionState {
    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor_index = None;
    }

    /// Prune selections that are no longer in `items` and clamp `focused_index`.
    pub fn sync_with_items(&mut self, items: &[Item]) {
        let valid: HashSet<&ItemId> = items.iter().map(|i| &i.id).collect();
        self.selected.retain(|id| valid.contains(id));
        if items.is_empty() {
            self.focused_index = 0;
            self.anchor_index = None;
        } else {
            self.focused_index = self.focused_index.min(items.len() - 1);
            if let Some(a) = self.anchor_index {
                self.anchor_index = Some(a.min(items.len() - 1));
            }
        }
    }

    pub fn click(&mut self, items: &[Item], index: usize, ctrl: bool, shift: bool) {
        let Some(clicked) = items.get(index) else {
            return;
        };
        if shift {
            let anchor = self
                .anchor_index
                .unwrap_or(self.focused_index)
                .min(items.len() - 1);
            let (lo, hi) = if anchor <= index {
                (anchor, index)
            } else {
                (index, anchor)
            };
            if !ctrl {
                self.selected.clear();
            }
            for item in &items[lo..=hi] {
                self.selected.insert(item.id.clone());
            }
            self.focused_index = index;
        } else if ctrl {
            if !self.selected.remove(&clicked.id) {
                self.selected.insert(clicked.id.clone());
            }
            self.anchor_index = Some(index);
            self.focused_index = index;
        } else {
            self.selected.clear();
            self.selected.insert(clicked.id.clone());
            self.anchor_index = Some(index);
            self.focused_index = index;
        }
    }

    pub fn move_focus(&mut self, items: &[Item], delta: i32) -> Option<usize> {
        if items.is_empty() {
            return None;
        }
        let next =
            (self.focused_index as i64 + delta as i64).clamp(0, (items.len() - 1) as i64) as usize;
        self.focused_index = next;
        self.selected.clear();
        self.selected.insert(items[next].id.clone());
        self.anchor_index = Some(next);
        Some(next)
    }

    pub fn jump_focus(&mut self, items: &[Item], to_end: bool) -> Option<usize> {
        if items.is_empty() {
            return None;
        }
        let next = if to_end { items.len() - 1 } else { 0 };
        self.focused_index = next;
        self.selected.clear();
        self.selected.insert(items[next].id.clone());
        self.anchor_index = Some(next);
        Some(next)
    }

    /// Selected item IDs in list order, falling back to the focused item if none explicitly selected.
    pub fn ordered_selected_ids(&self, items: &[Item]) -> Vec<ItemId> {
        let mut out: Vec<ItemId> = items
            .iter()
            .filter(|i| self.selected.contains(&i.id))
            .map(|i| i.id.clone())
            .collect();
        if out.is_empty() {
            if let Some(focused) = items.get(self.focused_index) {
                out.push(focused.id.clone());
            }
        }
        out
    }
}
