//! Pure kind detection for text-like content.

use crate::library::looks_like_code;
use crate::model::Kind;

const MAX_SHARED_URL_SURROUNDING_CHARS: usize = 300;
const MAX_SHARED_URL_SURROUNDING_LINES: usize = 3;

/// Classify a piece of text (clipboard text, a received text message, a dropped string).
///
/// - `#RGB`, `#RRGGBB`, `#RRGGBBAA` or integer `rgb(...)` => [`Kind::Color`]
/// - a single `http://` or `https://` token (scheme case-insensitive, surrounding whitespace ignored,
///   no inner whitespace, something after `://`) => [`Kind::Link`]
/// - anything else (including a URL followed by other words) => [`Kind::Text`]
pub fn detect_kind(s: &str) -> Kind {
    if normalize_color(s).is_some() {
        return Kind::Color;
    }
    if is_single_http_url(s.trim()) {
        return Kind::Link;
    }
    Kind::Text
}

/// Extract a single `http://` or `https://` URL from text shared by a mobile browser or app
/// (for example `"https://example.com"` or Chrome's `"Page Title\nhttps://example.com"`).
///
/// Returns `Some(url)` only when the text contains exactly one valid `http://`/`https://` URL
/// and either:
/// - the whole trimmed text is that URL (optionally wrapped in `<…>`, `(…)`, or quotes), or
/// - the text does not look like code and the surrounding text is short share-wrapper text
///   (at most 3 non-empty lines and 300 characters).
pub fn extract_shared_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_valid_http_url(trimmed) {
        return Some(trimmed.to_owned());
    }

    let mut found: Option<(usize, usize, String)> = None;
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // ASCII prefixes can only start on a UTF-8 char boundary.
        let scheme_len = if bytes[i..].get(..8).is_some_and(|s| s.eq_ignore_ascii_case(b"https://")) {
            8
        } else if bytes[i..].get(..7).is_some_and(|s| s.eq_ignore_ascii_case(b"http://")) {
            7
        } else {
            i += 1;
            continue;
        };

        let preceded_by_word = raw[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        if preceded_by_word {
            i += scheme_len;
            continue;
        }

        let mut end = i + scheme_len;
        for (rel, ch) in raw[i + scheme_len..].char_indices() {
            if is_url_stop(ch) {
                end = i + scheme_len + rel;
                break;
            }
            end = i + scheme_len + rel + ch.len_utf8();
        }

        let candidate = trim_trailing_url_punct(&raw[i..end]);
        if is_valid_http_url(candidate) {
            if found.is_some() {
                // Multiple URLs: keep as plain text so nothing is lost.
                return None;
            }
            let cand_end = i + candidate.len();
            found = Some((i, cand_end, candidate.to_owned()));
        }
        i = end.max(i + scheme_len);
    }

    let (start, end, url) = found?;
    let before = raw[..start].trim();
    let after = raw[end..].trim();
    if is_simple_url_wrapper(before, after) {
        return Some(url);
    }
    if looks_like_code(raw) {
        return None;
    }
    let non_empty_lines = before
        .lines()
        .chain(after.lines())
        .filter(|l| !l.trim().is_empty())
        .count();
    let surrounding_chars = before.chars().count() + after.chars().count();
    if non_empty_lines <= MAX_SHARED_URL_SURROUNDING_LINES
        && surrounding_chars <= MAX_SHARED_URL_SURROUNDING_CHARS
    {
        Some(url)
    } else {
        None
    }
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn is_url_stop(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(ch, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '^' | '\\')
}

fn trim_trailing_url_punct(mut s: &str) -> &str {
    loop {
        let Some(last) = s.chars().next_back() else {
            break;
        };
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | '}' | '…' | '”' | '’' | '»'
            | '›' => true,
            ')' => s.matches(')').count() > s.matches('(').count(),
            ']' => s.matches(']').count() > s.matches('[').count(),
            _ => false,
        };
        if strip {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

fn is_simple_url_wrapper(before: &str, after: &str) -> bool {
    matches!(
        (before, after),
        ("", "")
            | ("<", ">")
            | ("(", ")")
            | ("[", "]")
            | ("\"", "\"")
            | ("'", "'")
            | ("“", "”")
    )
}

fn is_valid_http_url(t: &str) -> bool {
    if !is_single_http_url(t) {
        return false;
    }
    let rest = if starts_with_ignore_ascii_case(t, "https://") {
        &t[8..]
    } else {
        &t[7..]
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.bytes().any(|b| b.is_ascii_alphanumeric())
}

fn is_single_http_url(t: &str) -> bool {
    if t.is_empty() || t.chars().any(char::is_whitespace) {
        return false;
    }
    let lower_prefix = |p: &str| {
        t.len() > p.len() && t.is_char_boundary(p.len()) && t[..p.len()].eq_ignore_ascii_case(p)
    };
    let rest = if lower_prefix("https://") {
        &t[8..]
    } else if lower_prefix("http://") {
        &t[7..]
    } else {
        return false;
    };
    // Needs a host: the part before any '/', '?' or '#' must be non-empty.
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
}

/// Normalise a hex color: `#RGB` -> `#RRGGBB`, `#RRGGBB` / `#RRGGBBAA` kept; always uppercase.
/// Surrounding whitespace is ignored. Returns `None` if `s` is not one of those forms.
pub fn normalize_hex(s: &str) -> Option<String> {
    let t = s.trim();
    let digits = t.strip_prefix('#')?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let up = digits.to_ascii_uppercase();
    match up.len() {
        3 => {
            let mut out = String::with_capacity(7);
            out.push('#');
            for c in up.chars() {
                out.push(c);
                out.push(c);
            }
            Some(out)
        }
        6 | 8 => Some(format!("#{up}")),
        _ => None,
    }
}

/// Normalise a category pill colour to `#RRGGBB` (uppercase). Accepts `#RGB` or `#RRGGBB`
/// (ignoring surrounding whitespace) and rejects alpha channels or invalid input so stored
/// values stay compatible with shared-category sync.
pub fn normalize_category_color(s: &str) -> Option<String> {
    let hex = normalize_hex(s)?;
    (hex.len() == 7).then_some(hex)
}

pub(crate) fn normalize_color(s: &str) -> Option<String> {
    normalize_hex(s).or_else(|| {
        let [r, g, b] = parse_rgb(s.trim())?;
        Some(format!("#{r:02X}{g:02X}{b:02X}"))
    })
}

fn parse_rgb(s: &str) -> Option<[u8; 3]> {
    let body = s.strip_prefix("rgb(")?.strip_suffix(')')?;
    fn channels<'a>(mut parts: impl Iterator<Item = &'a str>) -> Option<[u8; 3]> {
        let mut rgb = [0; 3];
        for channel in &mut rgb {
            *channel = parts.next()?.parse().ok()?;
        }
        parts.next().is_none().then_some(rgb)
    }
    if body.contains(',') {
        channels(body.split(',').map(str::trim))
    } else {
        channels(body.split_ascii_whitespace())
    }
}

// Join independent phrases using the same field separator as SQLite search. Each
// modifier can be searched on its own or immediately followed by a family name.
pub(crate) const SEARCH_SEP: char = '\u{1f}';

pub(crate) fn color_search_terms(value: &str) -> Option<String> {
    let hex = normalize_color(value)?;
    let channel = |i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f32 / 255.0;
    let (r, g, b) = (channel(1), channel(3), channel(5));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let chroma = max - min;
    let lightness = (max + min) * 0.5;
    let saturation = if chroma == 0.0 {
        0.0
    } else {
        chroma / (1.0 - (2.0 * lightness - 1.0).abs())
    };
    let hue = if chroma == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / chroma).rem_euclid(6.0) * 60.0
    } else if max == g {
        ((b - r) / chroma + 2.0) * 60.0
    } else {
        ((r - g) / chroma + 4.0) * 60.0
    };
    let families: &[&str] = if max <= 0.10 {
        &["black"]
    } else if min >= 0.93 {
        &["white"]
    } else if chroma <= 0.055 || saturation <= 0.12 {
        &["grey", "gray"]
    } else if (12.0..55.0).contains(&hue) && lightness < 0.40 {
        &["brown"]
    } else {
        &[match hue {
            h if !(15.0..345.0).contains(&h) && lightness >= 0.72 => "pink",
            h if !(15.0..345.0).contains(&h) => "red",
            h if h < 44.0 => "orange",
            h if h < 70.0 => "yellow",
            h if h < 155.0 => "green",
            h if h < 190.0 && lightness < 0.45 => "teal",
            h if h < 198.0 => "cyan",
            h if h < 255.0 => "blue",
            h if h < 315.0 => "purple",
            _ => "pink",
        }]
    };
    let is_extreme_neutral = matches!(families[0], "black" | "white");
    let shade = if is_extreme_neutral {
        ""
    } else if lightness >= 0.69 {
        "light"
    } else if lightness <= 0.35 {
        "dark"
    } else {
        ""
    };
    let intensity: &[&str] = if families.len() > 1 || is_extreme_neutral {
        &[]
    } else if lightness >= 0.72 {
        &["pale", "pastel"]
    } else if saturation >= 0.72 && lightness >= 0.35 {
        &["vivid"]
    } else {
        &[]
    };
    let mut terms = String::new();
    for family in families {
        for modifier in std::iter::once(shade).chain(intensity.iter().copied()) {
            if !terms.is_empty() {
                terms.push(SEARCH_SEP);
            }
            if !modifier.is_empty() {
                terms.push_str(modifier);
                terms.push(' ');
            }
            terms.push_str(family);
        }
    }
    Some(terms)
}

/// Kind of a file-backed item from its MIME type, falling back to the file extension.
pub fn kind_for_file(mime: &str, name: &str) -> Kind {
    let mime = mime.trim().to_ascii_lowercase();
    if mime.starts_with("image/") {
        return Kind::Image;
    }
    if mime.starts_with("video/") {
        return Kind::Video;
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "avif" | "tif"
        | "tiff" => Kind::Image,
        "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "3gp" | "wmv" => Kind::Video,
        _ => Kind::File,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_search_families_and_modifiers() {
        for (value, expected) in [
            ("#000", &["black"][..]),
            ("#fff", &["white"][..]),
            ("#808080", &["grey", "gray"][..]),
            ("#d3d3d3", &["light grey", "light gray"][..]),
            ("#ff0000", &["red", "vivid red"][..]),
            ("#00008b", &["dark blue"][..]),
            ("#98fb98", &["light green", "pale green", "pastel green"][..]),
            ("#008080", &["dark teal"][..]),
            ("#ffa500", &["orange", "vivid orange"][..]),
            ("#8b4513", &["dark brown"][..]),
            ("#1e1e2e", &["dark blue"][..]),
            ("rgb(211, 211, 211)", &["light grey", "light gray"][..]),
        ] {
            let terms = color_search_terms(value).unwrap();
            assert_eq!(terms.split(SEARCH_SEP).collect::<Vec<_>>(), expected, "{value}");
        }
        assert_eq!(detect_kind("rgb(211 211 211)"), Kind::Color);
        assert_eq!(detect_kind("rgb(211, 256, 211)"), Kind::Text);
    }

    #[test]
    fn colors() {
        for s in [
            "#fff",
            "#FFF",
            "#0080ff",
            "#0080FF",
            "  #0080ff\n",
            "#11223344",
            "\t#aBc ",
        ] {
            assert_eq!(detect_kind(s), Kind::Color, "{s:?}");
        }
    }

    #[test]
    fn not_colors() {
        for s in [
            "#12345",
            "#1234",
            "#1234567",
            "#123456789",
            "#ggg",
            "0080ff",
            "#",
            "# fff",
            "#fff #000",
            "color #fff",
        ] {
            assert_eq!(detect_kind(s), Kind::Text, "{s:?}");
        }
    }

    #[test]
    fn links() {
        for s in [
            "https://example.com",
            "http://example.com/path?q=1#frag",
            "  https://example.com/a  \n",
            "HTTPS://EXAMPLE.COM",
            "Http://x.y",
            "https://localhost:8080",
        ] {
            assert_eq!(detect_kind(s), Kind::Link, "{s:?}");
        }
    }

    #[test]
    fn not_links() {
        for s in [
            "see https://example.com",
            "https://example.com and more words",
            "https://a.com https://b.com",
            "https://",
            "https:///path",
            "ftp://example.com",
            "example.com",
            "mailto:a@b.c",
            "https:// example.com",
        ] {
            assert_eq!(detect_kind(s), Kind::Text, "{s:?}");
        }
    }

    #[test]
    fn plain_text() {
        for s in ["", "   ", "hello", "hello world", "日本語", "🎉"] {
            assert_eq!(detect_kind(s), Kind::Text, "{s:?}");
        }
    }

    #[test]
    fn normalize() {
        assert_eq!(normalize_hex("#abc").as_deref(), Some("#AABBCC"));
        assert_eq!(normalize_hex(" #0080ff ").as_deref(), Some("#0080FF"));
        assert_eq!(normalize_hex("#11223344").as_deref(), Some("#11223344"));
        assert_eq!(normalize_hex("#aabbccdd").as_deref(), Some("#AABBCCDD"));
        assert_eq!(normalize_hex("#12345"), None);
        assert_eq!(normalize_hex("abc"), None);
        assert_eq!(normalize_hex("#xyz"), None);
        assert_eq!(normalize_hex("#ＡＢＣ"), None); // full-width letters are not hex
    }

    #[test]
    fn file_kinds() {
        assert_eq!(kind_for_file("image/png", "a.bin"), Kind::Image);
        assert_eq!(kind_for_file("Video/MP4", "a"), Kind::Video);
        assert_eq!(
            kind_for_file("application/octet-stream", "clip.MOV"),
            Kind::Video
        );
        assert_eq!(kind_for_file("", "photo.HEIC"), Kind::Image);
        assert_eq!(kind_for_file("application/pdf", "doc.pdf"), Kind::File);
        assert_eq!(kind_for_file("", "noext"), Kind::File);
    }

    #[test]
    fn shared_url_extraction() {
        assert_eq!(
            extract_shared_url("https://example.com/a?b=1#c").as_deref(),
            Some("https://example.com/a?b=1#c")
        );
        assert_eq!(
            extract_shared_url("  HTTPS://EXAMPLE.COM/page  \n").as_deref(),
            Some("HTTPS://EXAMPLE.COM/page")
        );
        assert_eq!(
            extract_shared_url("Article Title\nhttps://example.com/article").as_deref(),
            Some("https://example.com/article")
        );
        assert_eq!(
            extract_shared_url("日本語タイトル 🎉\r\nhttps://example.com/jp").as_deref(),
            Some("https://example.com/jp")
        );
        assert_eq!(
            extract_shared_url("\"Cool Title\" - https://example.com/post.").as_deref(),
            Some("https://example.com/post")
        );
        assert_eq!(
            extract_shared_url("See (https://en.wikipedia.org/wiki/Rust_(programming_language)).").as_deref(),
            Some("https://en.wikipedia.org/wiki/Rust_(programming_language)")
        );
        assert_eq!(
            extract_shared_url("<https://example.com/wrapped>").as_deref(),
            Some("https://example.com/wrapped")
        );
        assert_eq!(
            extract_shared_url("https://example.com/foo\nShared via Chrome").as_deref(),
            Some("https://example.com/foo")
        );

        // Non-links / multi-link / code / long notes stay plain text.
        assert_eq!(extract_shared_url("Remember to buy milk"), None);
        assert_eq!(extract_shared_url("#0080ff"), None);
        assert_eq!(extract_shared_url("Compare https://a.com and https://b.com"), None);
        assert_eq!(extract_shared_url("ftp://example.com"), None);
        assert_eq!(extract_shared_url("https://"), None);
        assert_eq!(extract_shared_url("https://..."), None);
        assert_eq!(extract_shared_url("foohttps://example.com"), None);
        assert_eq!(extract_shared_url("git clone https://example.com/repo.git"), None);
        assert_eq!(
            extract_shared_url("fn main() {\n    // https://example.com\n    let x = 1;\n}"),
            None
        );
        let long_note = format!("{} https://example.com", "word ".repeat(80));
        assert_eq!(extract_shared_url(&long_note), None);
        let many_lines = "line1\nline2\nline3\nline4\nhttps://example.com";
        assert_eq!(extract_shared_url(many_lines), None);
    }
}
