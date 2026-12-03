//! Pure kind detection for text-like content.

use crate::model::Kind;

/// Classify a piece of text (clipboard text, a LocalSend text message, a dropped string).
///
/// - `#RGB`, `#RRGGBB`, `#RRGGBBAA` (case-insensitive, surrounding whitespace ignored) => [`Kind::Color`]
/// - a single `http://` or `https://` token (scheme case-insensitive, surrounding whitespace ignored,
///   no inner whitespace, something after `://`) => [`Kind::Link`]
/// - anything else (including a URL followed by other words) => [`Kind::Text`]
pub fn detect_kind(s: &str) -> Kind {
    if normalize_hex(s).is_some() {
        return Kind::Color;
    }
    if is_single_http_url(s.trim()) {
        return Kind::Link;
    }
    Kind::Text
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
}
