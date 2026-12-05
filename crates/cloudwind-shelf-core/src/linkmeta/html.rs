//! A tiny, forgiving extractor for the few `<head>` tags link previews need.
//!
//! Not an HTML parser: it scans tags left to right, skips comments and raw-text elements
//! (`<script>`, `<style>`, ...), and stops at `</head>` or `<body>`. It handles attribute order,
//! single/double/unquoted values, case-insensitive tag and attribute names, and the common
//! character references. Input is assumed to be UTF-8 (invalid bytes become U+FFFD).

/// Longest title kept (in chars); longer ones are cut and end with an ellipsis.
pub const MAX_TITLE_CHARS: usize = 300;
/// Longest attribute value considered for an image URL (bytes).
const MAX_URL_LEN: usize = 4096;

/// What the extractor found in a page's `<head>`. Every field is the first occurrence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HtmlMeta {
    /// `<title>` text, decoded and whitespace-collapsed.
    pub title: Option<String>,
    pub og_title: Option<String>,
    pub twitter_title: Option<String>,
    pub description: Option<String>,
    pub og_description: Option<String>,
    pub twitter_description: Option<String>,
    pub og_image: Option<String>,
    pub og_image_secure_url: Option<String>,
    pub og_image_url: Option<String>,
    pub twitter_image: Option<String>,
    /// A declared `<link rel="icon">` for pages without a social preview image.
    pub icon: Option<String>,
    /// `<base href>`, for resolving relative URLs.
    pub base_href: Option<String>,
}

impl HtmlMeta {
    /// `og:title`, else `<title>`, else `twitter:title`.
    pub fn best_title(&self) -> Option<&str> {
        self.og_title
            .as_deref()
            .or(self.title.as_deref())
            .or(self.twitter_title.as_deref())
    }

    pub fn best_description(&self) -> Option<&str> {
        self.og_description.as_deref()
            .or(self.twitter_description.as_deref())
            .or(self.description.as_deref())
    }

    /// `og:image`, else `og:image:secure_url`, else `og:image:url`, else `twitter:image`
    /// (unresolved; may be relative).
    pub fn best_image(&self) -> Option<&str> {
        self.og_image
            .as_deref()
            .or(self.og_image_secure_url.as_deref())
            .or(self.og_image_url.as_deref())
            .or(self.twitter_image.as_deref())
    }
}

/// Extract preview metadata from (the start of) an HTML document.
pub fn extract(html: &[u8]) -> HtmlMeta {
    let text = String::from_utf8_lossy(html);
    let s: &str = &text;
    let mut meta = HtmlMeta::default();
    let mut i = 0;
    while let Some(off) = s[i..].find('<') {
        let p = i + off;
        let rest = &s[p..];
        if rest.starts_with("<!--") {
            i = match s[p + 4..].find("-->") {
                Some(e) => p + 4 + e + 3,
                None => break,
            };
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            i = skip_past_gt(s, p + 2);
            continue;
        }
        if let Some(after) = rest.strip_prefix("</") {
            let name = tag_name(after);
            if name == "head" {
                break;
            }
            i = skip_past_gt(s, p + 2);
            continue;
        }
        let name = tag_name(&rest[1..]);
        if name.is_empty() {
            i = p + 1;
            continue;
        }
        let (attrs, end) = parse_attrs(s, p + 1 + name.len());
        i = end;
        match name.as_str() {
            "body" => break,
            "title" => {
                let (inner, next) = raw_text(s, end, "title");
                if meta.title.is_none() {
                    meta.title = clean_text(&decode_entities(inner));
                }
                i = next;
            }
            "script" | "style" | "template" | "textarea" | "xmp" | "noframes" => {
                i = raw_text(s, end, &name).1;
            }
            "meta" => apply_meta(&mut meta, &attrs),
            "link" if meta.icon.is_none() => {
                if attr(&attrs, "rel").is_some_and(|rel| {
                    rel.split_ascii_whitespace()
                        .any(|token| token.eq_ignore_ascii_case("icon"))
                }) {
                    meta.icon = attr(&attrs, "href").and_then(clean_url);
                }
            }
            "base" if meta.base_href.is_none() => {
                meta.base_href = attr(&attrs, "href").and_then(clean_url);
            }
            _ => {}
        }
    }
    meta
}

fn apply_meta(meta: &mut HtmlMeta, attrs: &[(String, String)]) {
    let Some(key) = attr(attrs, "property").or_else(|| attr(attrs, "name")) else {
        return;
    };
    let Some(content) = attr(attrs, "content") else {
        return;
    };
    let key = key.trim().to_ascii_lowercase();
    let (slot, is_url) = match key.as_str() {
        "og:title" => (&mut meta.og_title, false),
        "twitter:title" => (&mut meta.twitter_title, false),
        "description" => (&mut meta.description, false),
        "og:description" => (&mut meta.og_description, false),
        "twitter:description" => (&mut meta.twitter_description, false),
        "og:image" => (&mut meta.og_image, true),
        "og:image:secure_url" => (&mut meta.og_image_secure_url, true),
        "og:image:url" => (&mut meta.og_image_url, true),
        "twitter:image" | "twitter:image:src" => (&mut meta.twitter_image, true),
        _ => return,
    };
    if slot.is_none() {
        *slot = if is_url {
            clean_url(content)
        } else {
            clean_text(content)
        };
    }
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// Lower-cased tag name at the start of `s` (`[A-Za-z][A-Za-z0-9:-]*`), or empty.
fn tag_name(s: &str) -> String {
    let b = s.as_bytes();
    if b.first().is_none_or(|c| !c.is_ascii_alphabetic()) {
        return String::new();
    }
    let n = b
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == b'-' || **c == b':')
        .count();
    s[..n].to_ascii_lowercase()
}

/// Index just past the next `>` at or after `from` (or the end of input).
fn skip_past_gt(s: &str, from: usize) -> usize {
    s[from..].find('>').map_or(s.len(), |e| from + e + 1)
}

/// Parse attributes from `from` up to the closing `>`; values are entity-decoded, names are
/// lower-cased. Returns the attributes and the index just past `>`.
fn parse_attrs(s: &str, from: usize) -> (Vec<(String, String)>, usize) {
    let b = s.as_bytes();
    let mut attrs = Vec::new();
    let mut i = from;
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            return (attrs, b.len());
        }
        if b[i] == b'>' {
            return (attrs, i + 1);
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let name = s[start..i].to_ascii_lowercase();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let mut value = String::new();
        if j < b.len() && b[j] == b'=' {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let q = b[j];
                let vs = j + 1;
                let ve = b[vs..]
                    .iter()
                    .position(|c| *c == q)
                    .map_or(b.len(), |e| vs + e);
                value = decode_entities(&s[vs..ve]);
                j = (ve + 1).min(b.len());
            } else {
                let vs = j;
                while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
                value = decode_entities(&s[vs..j]);
            }
            i = j;
        }
        if !name.is_empty() && attrs.len() < 64 {
            attrs.push((name, value));
        }
    }
}

/// Text from `from` up to `</name` (case-insensitive), and the index past that end tag.
fn raw_text<'a>(s: &'a str, from: usize, name: &str) -> (&'a str, usize) {
    let needle = format!("</{name}");
    match find_ci(s.as_bytes(), from, needle.as_bytes()) {
        Some(e) => (&s[from..e], skip_past_gt(s, e + needle.len())),
        None => (&s[from..], s.len()),
    }
}

/// Case-insensitive search for an ASCII, lower-case `needle` in `hay[from..]`. Matches always
/// start on a char boundary because ASCII bytes never occur inside multi-byte UTF-8 sequences.
pub(crate) fn find_ci(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&k| {
        hay[k..k + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
    })
}

/// Collapse runs of whitespace to one space, trim, cap the length; `None` if empty.
pub(super) fn clean_text(s: &str) -> Option<String> {
    let mut collapsed: String = s
        .split_whitespace()
        .enumerate()
        .flat_map(|(index, word)| (index > 0).then_some(' ').into_iter().chain(word.chars()))
        .take(MAX_TITLE_CHARS + 1)
        .collect();
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() > MAX_TITLE_CHARS {
        collapsed.pop();
        collapsed.pop();
        collapsed.push('…');
    }
    Some(collapsed)
}

/// Trim a URL-ish attribute value; `None` if empty or absurdly long.
fn clean_url(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty() && t.len() <= MAX_URL_LEN).then(|| t.to_owned())
}

/// Decode `&amp; &lt; &gt; &quot; &apos; &nbsp;` and numeric references (`&#39;`, `&#x27;`).
/// Unknown or unterminated references are kept as written.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let tail = &rest[p..];
        let semi = tail.as_bytes().iter().take(12).position(|c| *c == b';');
        let decoded = semi.and_then(|e| decode_one(&tail[1..e]).map(|c| (c, e + 1)));
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &tail[used..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_one(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse::<u32>().ok()?,
        };
        return Some(match char::from_u32(code) {
            Some(c) if code != 0 => c,
            _ => char::REPLACEMENT_CHARACTER,
        });
    }
    Some(match name {
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ => return None,
    })
}
