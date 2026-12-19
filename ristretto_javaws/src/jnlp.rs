//! Full JSR-56 JNLP XML parser and platform/locale selector.

use crate::error::{JavaWsError, Result};
use indexmap::IndexMap;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::path::Path;

/// Parsed top-level `<jnlp>` document (JSR-56).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpDescriptor {
    /// JNLP spec version (e.g. `"1.0+"`, `"6.0+"`, `"8.20"`).
    pub spec: String,
    /// Optional `codebase` URL.
    pub codebase: Option<String>,
    /// Optional `href` relative or absolute JNLP URL.
    pub href: Option<String>,
    /// Optional application version string.
    pub version: Option<String>,
    /// `<information>` blocks (may be qualified by `os`, `arch`, `locale`).
    pub information: Vec<JnlpInformation>,
    /// Requested security level (`<security>`).
    pub security: JnlpSecurity,
    /// Update check policy (`<update>`).
    pub update: JnlpUpdate,
    /// `<resources>` blocks (may be qualified by `os`, `arch`, `locale`).
    pub resources: Vec<JnlpResources>,
    /// Launch descriptor (`<application-desc>`, `<applet-desc>`, `<component-desc>`, or `<installer-desc>`).
    pub launch: JnlpLaunchDesc,
}

/// Platform/locale qualifier on `<information>` or `<resources>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlatformFilter {
    /// Space-separated OS prefixes (e.g. `"Linux"`, `"Mac OS X"`, `"Windows"`).
    pub os: Option<String>,
    /// Space-separated architecture prefixes (e.g. `"amd64 x86_64"`, `"aarch64"`).
    pub arch: Option<String>,
    /// Space-separated locale codes (e.g. `"en en_US"`).
    pub locale: Option<String>,
}

impl PlatformFilter {
    /// Returns `true` if this filter matches the given `(os_name, arch_name, locale_code)`.
    #[must_use]
    pub fn matches(&self, current_os: &str, current_arch: &str, current_locale: &str) -> bool {
        if let Some(os) = &self.os
            && !matches_prefix_list(os, current_os)
        {
            return false;
        }
        if let Some(arch) = &self.arch
            && !matches_prefix_list(arch, current_arch)
        {
            return false;
        }
        if let Some(loc) = &self.locale
            && !matches_prefix_list(loc, current_locale)
        {
            return false;
        }
        true
    }
}

fn matches_prefix_list(list: &str, actual: &str) -> bool {
    let actual_lower = actual.to_ascii_lowercase();
    let trimmed = list.trim();
    if trimmed.is_empty() {
        return true;
    }
    // JNLP allows backslash-escaped spaces like "Mac\ OS\ X"
    let tokens = split_jnlp_tokens(trimmed);
    tokens.iter().any(|tok| {
        let t = tok.to_ascii_lowercase();
        actual_lower.starts_with(&t) || t == actual_lower
    })
}

fn split_jnlp_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                cur.push(next);
            }
        } else if c.is_ascii_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// `<information>` metadata block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpInformation {
    pub filter: PlatformFilter,
    pub title: Option<String>,
    pub vendor: Option<String>,
    pub homepage: Option<String>,
    pub descriptions: Vec<JnlpDescription>,
    pub icons: Vec<JnlpIcon>,
    pub offline_allowed: bool,
    pub shortcut: Option<JnlpShortcut>,
    pub associations: Vec<JnlpAssociation>,
}

/// `<description kind="...">` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpDescription {
    pub kind: Option<String>,
    pub text: String,
}

/// `<icon href="..." kind="..."/>` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpIcon {
    pub href: String,
    pub kind: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub depth: Option<u32>,
    pub version: Option<String>,
}

/// `<shortcut>` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpShortcut {
    pub online: bool,
    pub desktop: bool,
    pub menu_submenu: Option<String>,
}

/// `<association>` file-type registration entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpAssociation {
    pub mime_type: String,
    pub extensions: Vec<String>,
    pub description: Option<String>,
    pub icon_href: Option<String>,
}

/// `<security>` permission level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JnlpSecurity {
    /// Default restricted Web Start sandbox.
    #[default]
    Sandbox,
    /// `<all-permissions/>` — requires signed JAR + trust approval.
    AllPermissions,
    /// `<j2ee-application-client-permissions/>` — requires signed JAR + trust approval.
    J2eeApplicationClientPermissions,
}

/// `<update check="..." policy="..."/>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JnlpUpdate {
    pub check: String,
    pub policy: String,
}

impl Default for JnlpUpdate {
    fn default() -> Self {
        Self {
            check: "timeout".to_string(),
            policy: "always".to_string(),
        }
    }
}

/// `<resources>` block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpResources {
    pub filter: PlatformFilter,
    pub jvms: Vec<JnlpJvmSpec>,
    pub jars: Vec<JnlpJar>,
    pub nativelibs: Vec<JnlpNativeLib>,
    pub extensions: Vec<JnlpExtension>,
    pub packages: Vec<JnlpPackage>,
    pub properties: IndexMap<String, String>,
}

/// `<j2se>` or `<java>` runtime requirement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpJvmSpec {
    pub version: String,
    pub href: Option<String>,
    pub initial_heap_size: Option<String>,
    pub max_heap_size: Option<String>,
    pub java_vm_args: Option<String>,
}

/// `<jar>` archive dependency.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpJar {
    pub href: String,
    pub version: Option<String>,
    pub main: bool,
    pub download: String,
    pub part: Option<String>,
    pub size: Option<u64>,
}

/// `<nativelib>` archive dependency.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpNativeLib {
    pub href: String,
    pub version: Option<String>,
    pub download: String,
    pub part: Option<String>,
    pub size: Option<u64>,
}

/// `<extension>` external JNLP component reference.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpExtension {
    pub name: Option<String>,
    pub version: Option<String>,
    pub href: String,
    pub ext_downloads: Vec<(String, String, Option<String>)>,
}

/// `<package>` lazy-part package mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JnlpPackage {
    pub name: String,
    pub part: String,
    pub recursive: bool,
}

/// Launch mode declared by the JNLP descriptor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum JnlpLaunchDesc {
    /// `<application-desc>` — launches `main(String[])`.
    Application {
        main_class: Option<String>,
        progress_class: Option<String>,
        arguments: Vec<String>,
    },
    /// `<applet-desc>` — launches via `ristretto_appletviewer`.
    Applet {
        main_class: String,
        name: String,
        document_base: Option<String>,
        width: u32,
        height: u32,
        parameters: IndexMap<String, String>,
    },
    /// `<component-desc/>` — reusable extension library JNLP.
    #[default]
    Component,
    /// `<installer-desc>` — installer extension main class.
    Installer { main_class: Option<String> },
}

impl JnlpDescriptor {
    /// Returns the first `<information>` block matching the current OS/arch/locale (or the first
    /// available block).
    #[must_use]
    pub fn active_information(
        &self,
        os: &str,
        arch: &str,
        locale: &str,
    ) -> Option<&JnlpInformation> {
        self.information
            .iter()
            .find(|info| info.filter.matches(os, arch, locale))
            .or_else(|| self.information.first())
    }

    /// Returns all `<resources>` blocks matching the given OS/arch/locale.
    #[must_use]
    pub fn matching_resources(&self, os: &str, arch: &str, locale: &str) -> Vec<&JnlpResources> {
        self.resources
            .iter()
            .filter(|res| res.filter.matches(os, arch, locale))
            .collect()
    }

    /// Returns the display title from `<information>`, falling back to the main class or `"JNLP Application"`.
    #[must_use]
    pub fn display_title(&self) -> String {
        if let Some(title) = self
            .information
            .iter()
            .find_map(|i| i.title.as_deref())
            .filter(|s| !s.is_empty())
        {
            return title.to_string();
        }
        match &self.launch {
            JnlpLaunchDesc::Application {
                main_class: Some(mc),
                ..
            }
            | JnlpLaunchDesc::Installer {
                main_class: Some(mc),
            } => mc.clone(),
            JnlpLaunchDesc::Applet { name, .. } if !name.is_empty() => name.clone(),
            JnlpLaunchDesc::Applet { main_class, .. } => main_class.clone(),
            _ => "Ristretto JNLP Application".to_string(),
        }
    }
}

/// Parses a JNLP XML file from disk.
///
/// # Errors
/// Returns an error if the file cannot be read or contains invalid JNLP XML.
pub fn parse_jnlp_file(path: &Path) -> Result<JnlpDescriptor> {
    let xml = std::fs::read_to_string(path)?;
    parse_jnlp(&xml)
}

/// Parses a JSR-56 JNLP XML string into a [`JnlpDescriptor`].
///
/// # Errors
/// Returns [`JavaWsError::Xml`] if XML is malformed or missing a `<jnlp>` root element.
#[expect(clippy::too_many_lines)]
pub fn parse_jnlp(xml: &str) -> Result<JnlpDescriptor> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut desc = JnlpDescriptor::default();
    let mut saw_jnlp = false;
    let mut current_info: Option<JnlpInformation> = None;
    let mut current_res: Option<JnlpResources> = None;
    let mut current_ext: Option<JnlpExtension> = None;
    let mut current_assoc: Option<JnlpAssociation> = None;
    let mut current_text_tag: Option<String> = None;
    let mut current_desc_kind: Option<String> = None;
    let mut in_app_desc = false;
    let mut in_applet_desc = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(&e);
                handle_start(
                    &name,
                    &e,
                    false,
                    &mut desc,
                    &mut saw_jnlp,
                    &mut current_info,
                    &mut current_res,
                    &mut current_ext,
                    &mut current_assoc,
                    &mut current_text_tag,
                    &mut current_desc_kind,
                    &mut in_app_desc,
                    &mut in_applet_desc,
                )?;
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(&e);
                handle_start(
                    &name,
                    &e,
                    true,
                    &mut desc,
                    &mut saw_jnlp,
                    &mut current_info,
                    &mut current_res,
                    &mut current_ext,
                    &mut current_assoc,
                    &mut current_text_tag,
                    &mut current_desc_kind,
                    &mut in_app_desc,
                    &mut in_applet_desc,
                )?;
            }
            Ok(Event::Text(t)) => {
                let text = t.xml10_content().into_owned();
                if let Some(tag) = &current_text_tag {
                    match tag.as_str() {
                        "title" => {
                            if let Some(info) = current_info.as_mut() {
                                info.title = Some(text);
                            }
                        }
                        "vendor" => {
                            if let Some(info) = current_info.as_mut() {
                                info.vendor = Some(text);
                            }
                        }
                        "description" => {
                            if let Some(assoc) = current_assoc.as_mut() {
                                assoc.description = Some(text);
                            } else if let Some(info) = current_info.as_mut() {
                                info.descriptions.push(JnlpDescription {
                                    kind: current_desc_kind.take(),
                                    text,
                                });
                            }
                        }
                        "argument" if in_app_desc => {
                            if let JnlpLaunchDesc::Application { arguments, .. } = &mut desc.launch
                            {
                                arguments.push(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name().as_ref().to_ascii_lowercase();
                match name.as_str() {
                    "information" => {
                        if let Some(info) = current_info.take() {
                            desc.information.push(info);
                        }
                    }
                    "association" => {
                        if let Some(assoc) = current_assoc.take()
                            && let Some(info) = current_info.as_mut()
                        {
                            info.associations.push(assoc);
                        }
                    }
                    "extension" => {
                        if let Some(ext) = current_ext.take()
                            && let Some(res) = current_res.as_mut()
                        {
                            res.extensions.push(ext);
                        }
                    }
                    "resources" => {
                        if let Some(res) = current_res.take() {
                            desc.resources.push(res);
                        }
                    }
                    "application-desc" => in_app_desc = false,
                    "applet-desc" => in_applet_desc = false,
                    "title" | "vendor" | "description" | "argument" => {
                        current_text_tag = None;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(JavaWsError::Xml(e.to_string())),
            _ => {}
        }
        buf.clear();
    }

    if !saw_jnlp {
        return Err(JavaWsError::Xml("missing <jnlp> root element".to_string()));
    }
    Ok(desc)
}

#[expect(clippy::too_many_arguments, clippy::too_many_lines)]
fn handle_start(
    name: &str,
    e: &BytesStart<'_>,
    is_empty: bool,
    desc: &mut JnlpDescriptor,
    saw_jnlp: &mut bool,
    current_info: &mut Option<JnlpInformation>,
    current_res: &mut Option<JnlpResources>,
    current_ext: &mut Option<JnlpExtension>,
    current_assoc: &mut Option<JnlpAssociation>,
    current_text_tag: &mut Option<String>,
    current_desc_kind: &mut Option<String>,
    in_app_desc: &mut bool,
    in_applet_desc: &mut bool,
) -> Result<()> {
    let attrs = collect_attrs(e)?;
    match name {
        "jnlp" => {
            *saw_jnlp = true;
            desc.spec = attrs
                .get("spec")
                .cloned()
                .unwrap_or_else(|| "1.0+".to_string());
            desc.codebase = attrs.get("codebase").cloned();
            desc.href = attrs.get("href").cloned();
            desc.version = attrs.get("version").cloned();
        }
        "information" => {
            let info = JnlpInformation {
                filter: extract_filter(&attrs),
                ..JnlpInformation::default()
            };
            if is_empty {
                desc.information.push(info);
            } else {
                *current_info = Some(info);
            }
        }
        "title" | "vendor" => {
            if !is_empty {
                *current_text_tag = Some(name.to_string());
            }
        }
        "description" => {
            if !is_empty {
                *current_desc_kind = attrs.get("kind").cloned();
                *current_text_tag = Some("description".to_string());
            }
        }
        "homepage" => {
            if let Some(info) = current_info.as_mut() {
                info.homepage = attrs.get("href").cloned();
            }
        }
        "icon" => {
            let href = attrs.get("href").cloned().unwrap_or_default();
            if let Some(assoc) = current_assoc.as_mut() {
                assoc.icon_href = Some(href);
            } else if let Some(info) = current_info.as_mut() {
                info.icons.push(JnlpIcon {
                    href,
                    kind: attrs
                        .get("kind")
                        .cloned()
                        .unwrap_or_else(|| "default".to_string()),
                    width: attrs.get("width").and_then(|s| s.parse().ok()),
                    height: attrs.get("height").and_then(|s| s.parse().ok()),
                    depth: attrs.get("depth").and_then(|s| s.parse().ok()),
                    version: attrs.get("version").cloned(),
                });
            }
        }
        "offline-allowed" => {
            if let Some(info) = current_info.as_mut() {
                info.offline_allowed = true;
            }
        }
        "shortcut" => {
            if let Some(info) = current_info.as_mut() {
                info.shortcut = Some(JnlpShortcut {
                    online: attrs
                        .get("online")
                        .is_none_or(|v| !v.eq_ignore_ascii_case("false")),
                    desktop: false,
                    menu_submenu: None,
                });
            }
        }
        "desktop" => {
            if let Some(info) = current_info.as_mut()
                && let Some(sc) = info.shortcut.as_mut()
            {
                sc.desktop = true;
            }
        }
        "menu" => {
            if let Some(info) = current_info.as_mut()
                && let Some(sc) = info.shortcut.as_mut()
            {
                sc.menu_submenu = Some(attrs.get("submenu").cloned().unwrap_or_default());
            }
        }
        "association" => {
            let assoc = JnlpAssociation {
                mime_type: attrs.get("mime-type").cloned().unwrap_or_default(),
                extensions: attrs
                    .get("extensions")
                    .map_or_default(|s| s.split_whitespace().map(ToString::to_string).collect()),
                description: None,
                icon_href: None,
            };
            if is_empty {
                if let Some(info) = current_info.as_mut() {
                    info.associations.push(assoc);
                }
            } else {
                *current_assoc = Some(assoc);
            }
        }
        "all-permissions" => {
            desc.security = JnlpSecurity::AllPermissions;
        }
        "j2ee-application-client-permissions" => {
            desc.security = JnlpSecurity::J2eeApplicationClientPermissions;
        }
        "update" => {
            if let Some(check) = attrs.get("check") {
                desc.update.check.clone_from(check);
            }
            if let Some(policy) = attrs.get("policy") {
                desc.update.policy.clone_from(policy);
            }
        }
        "resources" => {
            let res = JnlpResources {
                filter: extract_filter(&attrs),
                ..JnlpResources::default()
            };
            if is_empty {
                desc.resources.push(res);
            } else {
                *current_res = Some(res);
            }
        }
        "j2se" | "java" => {
            if let Some(res) = current_res.as_mut() {
                res.jvms.push(JnlpJvmSpec {
                    version: attrs
                        .get("version")
                        .cloned()
                        .unwrap_or_else(|| "1.8+".to_string()),
                    href: attrs.get("href").cloned(),
                    initial_heap_size: attrs.get("initial-heap-size").cloned(),
                    max_heap_size: attrs.get("max-heap-size").cloned(),
                    java_vm_args: attrs.get("java-vm-args").cloned(),
                });
            }
        }
        "jar" => {
            if let Some(res) = current_res.as_mut() {
                res.jars.push(JnlpJar {
                    href: attrs.get("href").cloned().unwrap_or_default(),
                    version: attrs.get("version").cloned(),
                    main: attrs
                        .get("main")
                        .is_some_and(|v| v.eq_ignore_ascii_case("true")),
                    download: attrs
                        .get("download")
                        .cloned()
                        .unwrap_or_else(|| "eager".to_string()),
                    part: attrs.get("part").cloned(),
                    size: attrs.get("size").and_then(|s| s.parse().ok()),
                });
            }
        }
        "nativelib" => {
            if let Some(res) = current_res.as_mut() {
                res.nativelibs.push(JnlpNativeLib {
                    href: attrs.get("href").cloned().unwrap_or_default(),
                    version: attrs.get("version").cloned(),
                    download: attrs
                        .get("download")
                        .cloned()
                        .unwrap_or_else(|| "eager".to_string()),
                    part: attrs.get("part").cloned(),
                    size: attrs.get("size").and_then(|s| s.parse().ok()),
                });
            }
        }
        "extension" => {
            let ext = JnlpExtension {
                name: attrs.get("name").cloned(),
                version: attrs.get("version").cloned(),
                href: attrs.get("href").cloned().unwrap_or_default(),
                ext_downloads: Vec::new(),
            };
            if is_empty {
                if let Some(res) = current_res.as_mut() {
                    res.extensions.push(ext);
                }
            } else {
                *current_ext = Some(ext);
            }
        }
        "ext-download" => {
            if let Some(ext) = current_ext.as_mut() {
                let ext_part = attrs.get("ext-part").cloned().unwrap_or_default();
                let download = attrs
                    .get("download")
                    .cloned()
                    .unwrap_or_else(|| "eager".to_string());
                let part = attrs.get("part").cloned();
                ext.ext_downloads.push((ext_part, download, part));
            }
        }
        "package" => {
            if let Some(res) = current_res.as_mut() {
                res.packages.push(JnlpPackage {
                    name: attrs.get("name").cloned().unwrap_or_default(),
                    part: attrs.get("part").cloned().unwrap_or_default(),
                    recursive: attrs
                        .get("recursive")
                        .is_some_and(|v| v.eq_ignore_ascii_case("true")),
                });
            }
        }
        "property" => {
            if let Some(res) = current_res.as_mut()
                && let Some(k) = attrs.get("name")
            {
                let v = attrs.get("value").cloned().unwrap_or_default();
                res.properties.insert(k.clone(), v);
            }
        }
        "application-desc" => {
            desc.launch = JnlpLaunchDesc::Application {
                main_class: attrs.get("main-class").cloned(),
                progress_class: attrs.get("progress-class").cloned(),
                arguments: Vec::new(),
            };
            if !is_empty {
                *in_app_desc = true;
            }
        }
        "argument" => {
            if !is_empty && *in_app_desc {
                *current_text_tag = Some("argument".to_string());
            }
        }
        "applet-desc" => {
            desc.launch = JnlpLaunchDesc::Applet {
                main_class: attrs.get("main-class").cloned().unwrap_or_default(),
                name: attrs.get("name").cloned().unwrap_or_default(),
                document_base: attrs.get("documentbase").cloned(),
                width: attrs
                    .get("width")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(400),
                height: attrs
                    .get("height")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(300),
                parameters: IndexMap::new(),
            };
            if !is_empty {
                *in_applet_desc = true;
            }
        }
        "param" if *in_applet_desc => {
            if let JnlpLaunchDesc::Applet { parameters, .. } = &mut desc.launch
                && let Some(k) = attrs.get("name")
            {
                let v = attrs.get("value").cloned().unwrap_or_default();
                parameters.insert(k.clone(), v);
            }
        }
        "component-desc" => {
            desc.launch = JnlpLaunchDesc::Component;
        }
        "installer-desc" => {
            desc.launch = JnlpLaunchDesc::Installer {
                main_class: attrs.get("main-class").cloned(),
            };
        }
        _ => {}
    }
    Ok(())
}

fn local_name(e: &BytesStart<'_>) -> String {
    e.local_name().as_ref().to_ascii_lowercase()
}

fn collect_attrs(e: &BytesStart<'_>) -> Result<IndexMap<String, String>> {
    let mut map = IndexMap::new();
    for attr in e.attributes() {
        let attr = attr.map_err(|err| JavaWsError::Xml(err.to_string()))?;
        let key = attr.key.as_ref().to_ascii_lowercase();
        let val = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|err| JavaWsError::Xml(err.to_string()))?
            .into_owned();
        map.insert(key, val);
    }
    Ok(map)
}

fn extract_filter(attrs: &IndexMap<String, String>) -> PlatformFilter {
    PlatformFilter {
        os: attrs.get("os").cloned(),
        arch: attrs.get("arch").cloned(),
        locale: attrs.get("locale").cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(clippy::panic_in_result_fn)]
    fn parses_full_jsr56_application_jnlp() -> Result<()> {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<jnlp spec="6.0+" codebase="https://example.org/app/" href="demo.jnlp" version="1.2">
  <information>
    <title>Ristretto SwingSet</title>
    <vendor>Ristretto Project</vendor>
    <homepage href="https://example.org"/>
    <description kind="short">Swing showcase</description>
    <icon href="splash.png" kind="splash" width="400" height="240"/>
    <offline-allowed/>
    <shortcut online="false"><desktop/><menu submenu="Ristretto"/></shortcut>
    <association mime-type="application/x-demo" extensions="demo dmo"/>
  </information>
  <security>
    <all-permissions/>
  </security>
  <update check="background" policy="prompt-update"/>
  <resources>
    <java version="1.8+" max-heap-size="512m"/>
    <jar href="swingset.jar" main="true" download="eager" part="core"/>
    <jar href="extra.jar" download="lazy" part="extras"/>
    <extension name="helper" href="helper.jnlp"/>
    <package name="org.ristretto.extra.*" part="extras" recursive="true"/>
    <property name="jnlp.demo.mode" value="showcase"/>
  </resources>
  <resources os="Linux" arch="amd64 x86_64">
    <nativelib href="native-linux.jar"/>
  </resources>
  <application-desc main-class="org.ristretto.swingset.SwingSet">
    <argument>--theme</argument>
    <argument>nimbus</argument>
  </application-desc>
</jnlp>"#;
        let d = parse_jnlp(xml)?;
        assert_eq!(d.spec, "6.0+");
        assert_eq!(d.codebase.as_deref(), Some("https://example.org/app/"));
        assert_eq!(d.security, JnlpSecurity::AllPermissions);
        assert_eq!(d.update.check, "background");
        assert_eq!(d.display_title(), "Ristretto SwingSet");
        let info = d
            .information
            .first()
            .ok_or_else(|| JavaWsError::InvalidDescriptor("missing information".to_string()))?;
        assert!(info.offline_allowed);
        let icon = info
            .icons
            .first()
            .ok_or_else(|| JavaWsError::InvalidDescriptor("missing icon".to_string()))?;
        assert_eq!(icon.kind, "splash");
        assert_eq!(d.resources.len(), 2);
        assert_eq!(d.matching_resources("Linux", "amd64", "en_US").len(), 2);
        assert_eq!(
            d.matching_resources("Mac OS X", "aarch64", "en_US").len(),
            1
        );
        assert_eq!(
            d.launch,
            JnlpLaunchDesc::Application {
                main_class: Some("org.ristretto.swingset.SwingSet".to_string()),
                progress_class: None,
                arguments: vec!["--theme".to_string(), "nimbus".to_string()],
            }
        );
        Ok(())
    }

    #[test]
    #[expect(clippy::panic_in_result_fn)]
    fn parses_applet_desc_jnlp() -> Result<()> {
        let xml = r#"
<jnlp spec="1.0+">
  <information><title>Clock Applet</title></information>
  <resources><jar href="clock.jar" main="true"/></resources>
  <applet-desc main-class="ClockApplet" name="clock" width="320" height="240">
    <param name="tz" value="UTC"/>
  </applet-desc>
</jnlp>"#;
        let d = parse_jnlp(xml)?;
        assert_eq!(d.security, JnlpSecurity::Sandbox);
        match d.launch {
            JnlpLaunchDesc::Applet {
                main_class,
                width,
                height,
                parameters,
                ..
            } => {
                assert_eq!(main_class, "ClockApplet");
                assert_eq!((width, height), (320, 240));
                assert_eq!(parameters.get("tz").map(String::as_str), Some("UTC"));
            }
            other => {
                return Err(JavaWsError::InvalidDescriptor(format!(
                    "expected Applet launch desc, got {other:?}"
                )));
            }
        }
        Ok(())
    }
}
