//! HTML `<applet>`, `<object>`, `<embed>`, and `<param>` parser.
//!
//! Handles single-quoted, double-quoted, and unquoted attribute values, case-insensitive tag and
//! attribute names, HTML comments, basic entity decoding, and Java Plug-in `java_*` parameter
//! overrides.

use indexmap::IndexMap;
use std::path::Path;

/// Parsed description of a single Java applet embedded in an HTML page or launched directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppletDescriptor {
    /// Main applet class name (e.g. `MyApplet` or `com.example.MyApplet.class`).
    pub code: String,
    /// Optional serialized applet resource (`object` attribute).
    pub serialized_object: Option<String>,
    /// Optional `codebase` relative or absolute URL/path.
    pub codebase: Option<String>,
    /// Comma-separated archive JARs (`archive` attribute).
    pub archives: Vec<String>,
    /// Applet viewport width in pixels.
    pub width: u32,
    /// Applet viewport height in pixels.
    pub height: u32,
    /// Optional applet instance name (`name` attribute).
    pub name: Option<String>,
    /// Optional alternate text (`alt` attribute).
    pub alt: Option<String>,
    /// Optional alignment (`align` attribute).
    pub align: Option<String>,
    /// Optional horizontal spacing (`hspace` attribute).
    pub hspace: u32,
    /// Optional vertical spacing (`vspace` attribute).
    pub vspace: u32,
    /// Case-preserving parameter map (`<param name="..." value="...">`).
    pub parameters: IndexMap<String, String>,
    /// Original raw HTML tag snippet for the `AppletViewer` "Tag..." dialog.
    pub raw_tag: String,
}

impl AppletDescriptor {
    /// Creates a minimal descriptor for launching an applet class directly without HTML.
    #[must_use]
    pub fn for_class(code: impl Into<String>, width: u32, height: u32) -> Self {
        let code_str = code.into();
        let raw_tag =
            format!("<applet code=\"{code_str}\" width=\"{width}\" height=\"{height}\"></applet>");
        Self {
            code: code_str,
            serialized_object: None,
            codebase: None,
            archives: Vec::new(),
            width: width.max(64),
            height: height.max(48),
            name: None,
            alt: None,
            align: None,
            hspace: 0,
            vspace: 0,
            parameters: IndexMap::new(),
            raw_tag,
        }
    }

    /// Returns the normalized fully qualified Java class name (no `.class` suffix, `.` separators).
    #[must_use]
    pub fn normalized_class_name(&self) -> String {
        let trimmed = self.code.trim();
        let without_ext = trimmed
            .strip_suffix(".class")
            .or_else(|| trimmed.strip_suffix(".CLASS"))
            .unwrap_or(trimmed);
        without_ext.replace('/', ".")
    }
}

/// Parses all `<applet>`, Java `<object>`, and Java `<embed>` tags from an HTML document.
#[must_use]
pub fn parse_html(html: &str) -> Vec<AppletDescriptor> {
    let mut results = Vec::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        // Skip HTML comments <!-- ... -->
        if html.get(i..).is_some_and(|s| s.starts_with("<!--")) {
            if let Some(end) = html.get(i + 4..).and_then(|s| s.find("-->")) {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        if bytes.get(i) != Some(&b'<') {
            i += 1;
            continue;
        }

        let tag_start = i;
        let parsed = parse_tag(html, tag_start);
        let Some(tag) = parsed else {
            i += 1;
            continue;
        };
        i = tag.next_pos;

        if tag.is_closing {
            continue;
        }

        match tag.name.as_str() {
            "applet" => {
                let (params, end_pos) = if tag.is_self_closing {
                    (IndexMap::new(), i)
                } else {
                    collect_params_until_close(html, i, "applet")
                };
                let raw = html
                    .get(tag_start..end_pos)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                i = end_pos;
                if let Some(desc) = build_applet_descriptor(&tag.attrs, params, raw) {
                    results.push(desc);
                }
            }
            "object" => {
                let (params, end_pos) = if tag.is_self_closing {
                    (IndexMap::new(), i)
                } else {
                    collect_params_until_close(html, i, "object")
                };
                let raw = html
                    .get(tag_start..end_pos)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                i = end_pos;
                if is_java_object(&tag.attrs, &params)
                    && let Some(desc) = build_object_descriptor(&tag.attrs, params, raw)
                {
                    results.push(desc);
                }
            }
            "embed" => {
                let raw = html.get(tag_start..i).unwrap_or("").trim().to_string();
                if is_java_embed(&tag.attrs)
                    && let Some(desc) = build_embed_descriptor(&tag.attrs, raw)
                {
                    results.push(desc);
                }
            }
            _ => {}
        }
    }

    results
}

/// Parses an HTML file from disk.
///
/// # Errors
/// Returns an I/O error if the file cannot be read.
pub fn parse_html_file(path: &Path) -> std::io::Result<Vec<AppletDescriptor>> {
    let content = std::fs::read_to_string(path)?;
    Ok(parse_html(&content))
}

fn is_java_object(attrs: &IndexMap<String, String>, params: &IndexMap<String, String>) -> bool {
    if let Some(classid) = attrs.get("classid") {
        let lower = classid.to_ascii_lowercase();
        if lower.starts_with("java:") || lower.contains("8ad9c840-044e-11d1-b3e9-00805f499d93") {
            return true;
        }
    }
    if let Some(ty) = attrs.get("type") {
        let lower = ty.to_ascii_lowercase();
        if lower.starts_with("application/x-java-applet")
            || lower.starts_with("application/x-java-bean")
        {
            return true;
        }
    }
    params.keys().any(|k| {
        let lower = k.to_ascii_lowercase();
        lower == "code" || lower == "java_code" || lower == "object" || lower == "java_object"
    })
}

fn is_java_embed(attrs: &IndexMap<String, String>) -> bool {
    if let Some(ty) = attrs.get("type") {
        let lower = ty.to_ascii_lowercase();
        if lower.starts_with("application/x-java-applet")
            || lower.starts_with("application/x-java-bean")
        {
            return true;
        }
    }
    attrs.contains_key("code") || attrs.contains_key("java_code")
}

fn split_archives(val: &str) -> Vec<String> {
    val.split([',', ' ', '\t', '\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn parse_dim(val: Option<&String>, default: u32) -> u32 {
    val.and_then(|s| s.trim().trim_end_matches("px").parse::<u32>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(default)
}

fn build_applet_descriptor(
    attrs: &IndexMap<String, String>,
    params: IndexMap<String, String>,
    raw_tag: String,
) -> Option<AppletDescriptor> {
    let code = attrs
        .get("code")
        .or_else(|| get_param_ci(&params, "java_code"))
        .cloned()
        .unwrap_or_default();
    let serialized_object = attrs
        .get("object")
        .or_else(|| get_param_ci(&params, "java_object"))
        .cloned();
    if code.is_empty() && serialized_object.is_none() {
        return None;
    }
    let codebase = attrs
        .get("codebase")
        .or_else(|| get_param_ci(&params, "java_codebase"))
        .cloned();
    let archives = attrs
        .get("archive")
        .or_else(|| get_param_ci(&params, "java_archive"))
        .map_or_default(|s| split_archives(s));

    Some(AppletDescriptor {
        code,
        serialized_object,
        codebase,
        archives,
        width: parse_dim(attrs.get("width"), 400),
        height: parse_dim(attrs.get("height"), 300),
        name: attrs.get("name").cloned(),
        alt: attrs.get("alt").cloned(),
        align: attrs.get("align").cloned(),
        hspace: parse_dim(attrs.get("hspace"), 0),
        vspace: parse_dim(attrs.get("vspace"), 0),
        parameters: params,
        raw_tag,
    })
}

fn build_object_descriptor(
    attrs: &IndexMap<String, String>,
    params: IndexMap<String, String>,
    raw_tag: String,
) -> Option<AppletDescriptor> {
    let code = get_param_ci(&params, "java_code")
        .or_else(|| get_param_ci(&params, "code"))
        .cloned()
        .or_else(|| {
            attrs.get("classid").and_then(|cid| {
                cid.strip_prefix("java:")
                    .or_else(|| cid.strip_prefix("JAVA:"))
                    .map(ToString::to_string)
            })
        })
        .unwrap_or_default();
    let serialized_object = get_param_ci(&params, "java_object")
        .or_else(|| get_param_ci(&params, "object"))
        .cloned();
    if code.is_empty() && serialized_object.is_none() {
        return None;
    }
    let codebase = get_param_ci(&params, "java_codebase")
        .or_else(|| get_param_ci(&params, "codebase"))
        .or_else(|| attrs.get("codebase"))
        .cloned();
    let archives = get_param_ci(&params, "java_archive")
        .or_else(|| get_param_ci(&params, "archive"))
        .or_else(|| attrs.get("archive"))
        .map_or_default(|s| split_archives(s));

    Some(AppletDescriptor {
        code,
        serialized_object,
        codebase,
        archives,
        width: parse_dim(attrs.get("width"), 400),
        height: parse_dim(attrs.get("height"), 300),
        name: attrs.get("name").or_else(|| attrs.get("id")).cloned(),
        alt: attrs.get("alt").cloned(),
        align: attrs.get("align").cloned(),
        hspace: parse_dim(attrs.get("hspace"), 0),
        vspace: parse_dim(attrs.get("vspace"), 0),
        parameters: params,
        raw_tag,
    })
}

fn build_embed_descriptor(
    attrs: &IndexMap<String, String>,
    raw_tag: String,
) -> Option<AppletDescriptor> {
    let code = attrs
        .get("java_code")
        .or_else(|| attrs.get("code"))
        .cloned()
        .unwrap_or_default();
    let serialized_object = attrs
        .get("java_object")
        .or_else(|| attrs.get("object"))
        .cloned();
    if code.is_empty() && serialized_object.is_none() {
        return None;
    }
    let codebase = attrs
        .get("java_codebase")
        .or_else(|| attrs.get("codebase"))
        .cloned();
    let archives = attrs
        .get("java_archive")
        .or_else(|| attrs.get("archive"))
        .map_or_default(|s| split_archives(s));

    let mut params = IndexMap::new();
    for (k, v) in attrs {
        if !matches!(
            k.as_str(),
            "type"
                | "code"
                | "java_code"
                | "codebase"
                | "java_codebase"
                | "archive"
                | "java_archive"
                | "object"
                | "java_object"
                | "width"
                | "height"
                | "name"
                | "align"
                | "hspace"
                | "vspace"
                | "pluginspage"
        ) {
            params.insert(k.clone(), v.clone());
        }
    }

    Some(AppletDescriptor {
        code,
        serialized_object,
        codebase,
        archives,
        width: parse_dim(attrs.get("width"), 400),
        height: parse_dim(attrs.get("height"), 300),
        name: attrs.get("name").cloned(),
        alt: attrs.get("alt").cloned(),
        align: attrs.get("align").cloned(),
        hspace: parse_dim(attrs.get("hspace"), 0),
        vspace: parse_dim(attrs.get("vspace"), 0),
        parameters: params,
        raw_tag,
    })
}

fn get_param_ci<'a>(params: &'a IndexMap<String, String>, key: &str) -> Option<&'a String> {
    params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

fn collect_params_until_close(
    html: &str,
    start: usize,
    close_tag: &str,
) -> (IndexMap<String, String>, usize) {
    let mut params = IndexMap::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = start;
    let mut depth = 1usize;

    while i < len {
        if html.get(i..).is_some_and(|s| s.starts_with("<!--")) {
            if let Some(end) = html.get(i + 4..).and_then(|s| s.find("-->")) {
                i += 4 + end + 3;
                continue;
            }
            return (params, len);
        }
        if bytes.get(i) != Some(&b'<') {
            i += 1;
            continue;
        }
        let parsed = parse_tag(html, i);
        let Some(tag) = parsed else {
            i += 1;
            continue;
        };
        i = tag.next_pos;
        if tag.name == close_tag {
            if tag.is_closing {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (params, i);
                }
            } else if !tag.is_self_closing {
                depth += 1;
            }
        } else if !tag.is_closing
            && tag.name == "param"
            && let Some(pname) = tag.attrs.get("name")
        {
            let pval = tag.attrs.get("value").cloned().unwrap_or_default();
            params.insert(pname.clone(), pval);
        }
    }
    (params, len)
}

struct ParsedTag {
    name: String,
    is_closing: bool,
    is_self_closing: bool,
    attrs: IndexMap<String, String>,
    next_pos: usize,
}

fn skip_ascii_ws(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// Parses an HTML start or end tag starting at `start` (pointing at `'<'`).
fn parse_tag(html: &str, start: usize) -> Option<ParsedTag> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut i = skip_ascii_ws(bytes, start + 1);
    let &first = bytes.get(i)?;
    let is_closing = first == b'/';
    if is_closing {
        i = skip_ascii_ws(bytes, i + 1);
    }
    let name_start = i;
    while bytes
        .get(i)
        .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b':')
    {
        i += 1;
    }
    if i == name_start {
        return None;
    }
    let name = html.get(name_start..i)?.to_ascii_lowercase();
    let mut attrs = IndexMap::new();

    while i < len {
        i = skip_ascii_ws(bytes, i);
        let &cur = bytes.get(i)?;
        if cur == b'>' {
            return Some(ParsedTag {
                name,
                is_closing,
                is_self_closing: false,
                attrs,
                next_pos: i + 1,
            });
        }
        if cur == b'/' && bytes.get(i + 1) == Some(&b'>') {
            return Some(ParsedTag {
                name,
                is_closing,
                is_self_closing: true,
                attrs,
                next_pos: i + 2,
            });
        }
        let attr_start = i;
        while bytes
            .get(i)
            .is_some_and(|&b| !b.is_ascii_whitespace() && b != b'=' && b != b'>' && b != b'/')
        {
            i += 1;
        }
        if i == attr_start {
            i += 1;
            continue;
        }
        let attr_name = html.get(attr_start..i)?.to_ascii_lowercase();
        i = skip_ascii_ws(bytes, i);
        let attr_value = if bytes.get(i) == Some(&b'=') {
            i = skip_ascii_ws(bytes, i + 1);
            if let Some(&quote) = bytes.get(i).filter(|&&b| b == b'"' || b == b'\'') {
                i += 1;
                let val_start = i;
                while bytes.get(i).is_some_and(|&b| b != quote) {
                    i += 1;
                }
                let raw_val = html.get(val_start..i).unwrap_or_default();
                if i < len {
                    i += 1;
                }
                unescape_html(raw_val)
            } else {
                let val_start = i;
                while bytes
                    .get(i)
                    .is_some_and(|&b| !b.is_ascii_whitespace() && b != b'>')
                {
                    i += 1;
                }
                unescape_html(html.get(val_start..i).unwrap_or_default())
            }
        } else {
            String::new()
        };
        attrs.insert(attr_name, attr_value);
    }

    None
}

fn unescape_html(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    input
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_applet_tag_with_params_and_archives() {
        let html = r#"
            <html><body>
            <!-- <applet code="Ignored.class" width="10" height="10"></applet> -->
            <APPLET code="com/example/DemoApplet.class"
                    codebase="classes/"
                    archive="demo.jar, util.jar"
                    width="640" height="480" name="demo1">
                <PARAM name="greeting" value="Hello &amp; Welcome">
                <param name='count' value=42>
            </APPLET>
            </body></html>
        "#;
        let applets = parse_html(html);
        assert_eq!(applets.len(), 1);
        if let Some(a) = applets.first() {
            assert_eq!(a.normalized_class_name(), "com.example.DemoApplet");
            assert_eq!(a.codebase.as_deref(), Some("classes/"));
            assert_eq!(a.archives, vec!["demo.jar", "util.jar"]);
            assert_eq!(a.width, 640);
            assert_eq!(a.height, 480);
            assert_eq!(a.name.as_deref(), Some("demo1"));
            assert_eq!(
                a.parameters.get("greeting").map(String::as_str),
                Some("Hello & Welcome")
            );
            assert_eq!(a.parameters.get("count").map(String::as_str), Some("42"));
        }
    }

    #[test]
    fn parses_object_and_embed_java_tags() {
        let html = r#"
            <object classid="java:ClockApplet.class" width="320" height="240">
                <param name="archive" value="clock.jar">
                <param name="tz" value="UTC">
            </object>
            <embed type="application/x-java-applet" code="Bounce.class" width="500" height="350" speed="5" />
        "#;
        let applets = parse_html(html);
        assert_eq!(applets.len(), 2);
        if let [first, second] = applets.as_slice() {
            assert_eq!(first.normalized_class_name(), "ClockApplet");
            assert_eq!(first.archives, vec!["clock.jar"]);
            assert_eq!(first.parameters.get("tz").map(String::as_str), Some("UTC"));
            assert_eq!(second.normalized_class_name(), "Bounce");
            assert_eq!(second.width, 500);
            assert_eq!(
                second.parameters.get("speed").map(String::as_str),
                Some("5")
            );
        }
    }

    #[test]
    fn for_class_and_normalized_name() {
        let small = AppletDescriptor::for_class("pkg/MyApplet.CLASS", 10, 12);
        assert_eq!(small.width, 64);
        assert_eq!(small.height, 48);
        assert_eq!(small.normalized_class_name(), "pkg.MyApplet");
        assert!(small.raw_tag.contains("pkg/MyApplet.CLASS"));

        let normal = AppletDescriptor::for_class("  PlainApplet  ", 800, 600);
        assert_eq!(normal.width, 800);
        assert_eq!(normal.height, 600);
        assert_eq!(normal.normalized_class_name(), "PlainApplet");
    }

    #[test]
    fn parses_applet_edge_cases_and_java_params() {
        let html = r#"
            <> <!bad>
            <applet code="SelfClosing.class" width="100px" height="80px" hspace="5px" vspace="6" alt="alt text" align="left" mayscript / />
            <applet width="200" height="150"></applet>
            <applet width="0" height="bad">
                <!-- comment inside applet -->
                <>
                <applet code="Nested.class"></applet>
                <param name="java_code" value="ParamCode.class" />
                <param name="java_codebase" value="cb/" />
                <param name="java_archive" value="a.jar b.jar" />
                <param name="java_object" value="state.ser" />
                <param name="empty_val" />
                <param name="entities" value="&quot;&apos;&#39;&lt;&gt;&amp;" />
            </applet>
            <!-- unterminated comment
        "#;
        let applets = parse_html(html);
        assert_eq!(applets.len(), 2);
        let first = applets.first();
        assert!(first.is_some());
        if let Some(a) = first {
            assert_eq!(a.normalized_class_name(), "SelfClosing");
            assert_eq!(a.width, 100);
            assert_eq!(a.height, 80);
            assert_eq!(a.hspace, 5);
            assert_eq!(a.vspace, 6);
            assert_eq!(a.alt.as_deref(), Some("alt text"));
            assert_eq!(a.align.as_deref(), Some("left"));
        }
        let second = applets.get(1);
        assert!(second.is_some());
        if let Some(a) = second {
            assert_eq!(a.normalized_class_name(), "ParamCode");
            assert_eq!(a.codebase.as_deref(), Some("cb/"));
            assert_eq!(a.archives, vec!["a.jar", "b.jar"]);
            assert_eq!(a.serialized_object.as_deref(), Some("state.ser"));
            assert_eq!(a.width, 400);
            assert_eq!(a.height, 300);
            assert_eq!(a.parameters.get("empty_val").map(String::as_str), Some(""));
            assert_eq!(
                a.parameters.get("entities").map(String::as_str),
                Some("\"''<>&")
            );
        }
    }

    #[test]
    fn parses_object_variants_and_non_java_objects() {
        let html = r#"
            <object type="image/svg+xml" data="img.svg"></object>
            <object classid="java:SelfObj.class" id="obj1" />
            <object classid="clsid:8AD9C840-044E-11D1-B3E9-00805F499D93" codebase="objcb/">
                <param name="JAVA_CODE" value="ClsidApplet.class">
                <param name="java_archive" value="one.jar,two.jar">
            </object>
            <object type="application/x-java-bean">
                <param name="object" value="bean.ser">
            </object>
            <object type="application/x-java-applet"></object>
            <object classid="JAVA:UpperClassId.class" archive="u.jar">
                <param name="codebase" value="uppercb/">
            </object>
            <object>
                <param name="code" value="ParamOnlyObject.class">
            </object>
        "#;
        let applets = parse_html(html);
        assert_eq!(applets.len(), 5);
        assert_eq!(
            applets.first().map(AppletDescriptor::normalized_class_name),
            Some("SelfObj".to_string())
        );
        assert_eq!(
            applets.first().and_then(|a| a.name.as_deref()),
            Some("obj1")
        );
        assert_eq!(
            applets.get(1).map(AppletDescriptor::normalized_class_name),
            Some("ClsidApplet".to_string())
        );
        assert_eq!(
            applets.get(1).map(|a| a.archives.clone()),
            Some(vec!["one.jar".to_string(), "two.jar".to_string()])
        );
        assert_eq!(
            applets.get(2).and_then(|a| a.serialized_object.as_deref()),
            Some("bean.ser")
        );
        assert_eq!(
            applets.get(3).map(AppletDescriptor::normalized_class_name),
            Some("UpperClassId".to_string())
        );
        assert_eq!(
            applets.get(3).and_then(|a| a.codebase.as_deref()),
            Some("uppercb/")
        );
        assert_eq!(
            applets.get(4).map(AppletDescriptor::normalized_class_name),
            Some("ParamOnlyObject".to_string())
        );
    }

    #[test]
    fn parses_embed_variants_and_malformed_tags() {
        let html = r#"
            <embed type="application/x-shockwave-flash" src="movie.swf">
            <embed type="application/x-java-applet">
            <embed type="application/x-java-bean" java_object="bean.ser" java_codebase="ecb/" java_archive="e.jar" custom="yes">
            <embed java_code="CodeOnlyEmbed.class" alt="embed-alt">
            <applet code="Unclosed.class"><!-- unterminated inside applet
        "#;
        let applets = parse_html(html);
        assert_eq!(applets.len(), 3);
        assert_eq!(
            applets.first().and_then(|a| a.serialized_object.as_deref()),
            Some("bean.ser")
        );
        assert_eq!(
            applets.first().and_then(|a| a.codebase.as_deref()),
            Some("ecb/")
        );
        assert_eq!(
            applets
                .first()
                .and_then(|a| a.parameters.get("custom"))
                .map(String::as_str),
            Some("yes")
        );
        assert_eq!(
            applets.get(1).map(AppletDescriptor::normalized_class_name),
            Some("CodeOnlyEmbed".to_string())
        );
        assert_eq!(
            applets.get(2).map(AppletDescriptor::normalized_class_name),
            Some("Unclosed".to_string())
        );

        // Unclosed applet at EOF without comment and malformed tag EOF cases
        let eof_applets = parse_html(r#"<applet code="EofApplet.class"><param name="k" value="v""#);
        assert_eq!(eof_applets.len(), 1);
        assert!(parse_tag("not_a_tag", 0).is_none());
        assert!(parse_tag("<applet code=\"unterminated", 0).is_none());
        assert!(parse_tag("<applet code=foo", 0).is_none());
    }

    fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
        #[cfg(target_family = "wasm")]
        {
            let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string());
            tempfile::tempdir_in(base)
        }
        #[cfg(not(target_family = "wasm"))]
        {
            tempfile::tempdir()
        }
    }

    #[test]
    #[expect(clippy::panic_in_result_fn)]
    fn parses_html_file_from_disk() -> std::io::Result<()> {
        let tmp = create_tempdir()?;
        let path = tmp.path().join("demo.html");
        std::fs::write(&path, r#"<applet code="DiskApplet.class"></applet>"#)?;
        let applets = parse_html_file(&path)?;
        assert_eq!(applets.len(), 1);
        assert_eq!(
            applets.first().map(AppletDescriptor::normalized_class_name),
            Some("DiskApplet".to_string())
        );
        assert!(parse_html_file(&tmp.path().join("missing.html")).is_err());
        Ok(())
    }
}
