//! Built-in `OpenJDK` metadata tables.
//!
//! Includes JDK internal API replacement suggestions, compact profile mappings (`-P`/`-profile`),
//! and standard JDK module/package tables for environments without a mounted `JImage` (such as
//! WebAssembly).

use crate::descriptor::package_of;

/// Exact `OpenJDK` `jdeps -jdkinternals` warning preamble.
pub const JDK_INTERNALS_WARNING: &str = "\
Warning: JDK internal APIs are unsupported and private to JDK implementation that are
subject to be removed or changed incompatibly and could break your application.
Please modify your code to eliminate dependence on any JDK internal APIs.
For the most recent update on JDK internal API replacements, please check:
https://wiki.openjdk.org/display/JDK8/Java+Dependency+Analysis+Tool";

/// Exact replacement entries from `OpenJDK` `jdkinternals.properties`, checked in specificity order
/// (exact class match first, then longest package prefix).
const EXACT_REPLACEMENTS: &[(&str, &str)] = &[
    ("sun.misc.BASE64Decoder", "Use java.util.Base64 @since 1.8"),
    ("sun.misc.BASE64Encoder", "Use java.util.Base64 @since 1.8"),
    ("sun.misc.Cleaner", "Use java.lang.ref.Cleaner @since 9"),
    ("sun.misc.Signal", "See https://openjdk.org/jeps/260"),
    ("sun.misc.SignalHandler", "See https://openjdk.org/jeps/260"),
    ("sun.misc.Unsafe", "See https://openjdk.org/jeps/260"),
    (
        "sun.reflect.Reflection",
        "Use java.lang.StackWalker @since 9",
    ),
    (
        "sun.reflect.ReflectionFactory",
        "See https://openjdk.org/jeps/260",
    ),
    (
        "sun.security.x509.X500Name",
        "Use javax.security.auth.x500.X500Principal @since 1.4",
    ),
    (
        "sun.security.util.SecurityConstants",
        "Use java.security.Permission",
    ),
    (
        "sun.security.util.HostnameChecker",
        "Use javax.net.ssl.SSLParameters.setEndpointIdentificationAlgorithm @since 1.7",
    ),
    (
        "com.sun.rowset.CachedRowSetImpl",
        "Use javax.sql.rowset.RowSetProvider @since 1.7",
    ),
    (
        "com.sun.rowset.FilteredRowSetImpl",
        "Use javax.sql.rowset.RowSetProvider @since 1.7",
    ),
    (
        "com.sun.rowset.JdbcRowSetImpl",
        "Use javax.sql.rowset.RowSetProvider @since 1.7",
    ),
    (
        "com.sun.rowset.JoinRowSetImpl",
        "Use javax.sql.rowset.RowSetProvider @since 1.7",
    ),
    (
        "com.sun.rowset.WebRowSetImpl",
        "Use javax.sql.rowset.RowSetProvider @since 1.7",
    ),
];

const PACKAGE_REPLACEMENTS: &[(&str, &str)] = &[
    ("com.sun.image.codec.jpeg", "Use javax.imageio @since 1.4"),
    (
        "com.sun.org.apache.xml.internal.security",
        "Use javax.xml.crypto @since 1.6",
    ),
    (
        "com.sun.org.apache.xerces.internal",
        "Use javax.xml.parsers @since 1.4",
    ),
    (
        "com.sun.org.apache.xalan.internal",
        "Use javax.xml.transform @since 1.4",
    ),
    (
        "com.sun.org.apache.xpath.internal",
        "Use javax.xml.xpath @since 1.5",
    ),
    ("com.sun.crypto.provider", "Use javax.crypto API @since 1.4"),
    (
        "com.sun.rowset",
        "Use javax.sql.rowset.RowSetProvider @since 1.7",
    ),
    (
        "com.sun.security.auth.module",
        "Use javax.security.auth @since 1.4",
    ),
    (
        "sun.misc",
        "Removed / unsupported internal API; see https://openjdk.org/jeps/260",
    ),
    ("sun.reflect", "Use java.lang.reflect / java.lang.invoke"),
    (
        "sun.security.action",
        "Use java.security.PrivilegedAction @since 1.2",
    ),
    ("sun.security.x509", "Use java.security.cert API @since 1.4"),
    ("sun.security", "Use java.security / javax.security API"),
    ("sun.nio.ch", "Use java.nio.channels @since 1.4"),
    (
        "sun.net.www",
        "Use java.net.URLConnection / java.net.http @since 11",
    ),
    ("sun.awt", "Use java.awt @since 1.1"),
    ("sun.font", "Use java.awt.Font @since 1.1"),
    ("sun.java2d", "Use java.awt.Graphics2D @since 1.2"),
    ("sun.swing", "Use javax.swing @since 1.2"),
    ("jdk.internal", "Use supported java.* API"),
];

/// Return the suggested public replacement for a JDK internal class or package.
#[must_use]
pub fn suggested_replacement(binary_class_name: &str) -> &'static str {
    for &(api, replacement) in EXACT_REPLACEMENTS {
        if api == binary_class_name {
            return replacement;
        }
    }
    let pkg = package_of(binary_class_name);
    for &(prefix, replacement) in PACKAGE_REPLACEMENTS {
        if pkg == prefix
            || pkg
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
        {
            return replacement;
        }
    }
    "Remove dependency on JDK internal API"
}

/// Return whether a JDK module is explicitly classified by `jdeps` as containing unsupported
/// JDK-internal APIs even for its exported packages (specifically `jdk.unsupported` and
/// `jdk.unsupported.desktop`).
#[must_use]
pub fn is_unsupported_jdk_module(module_name: &str) -> bool {
    matches!(module_name, "jdk.unsupported" | "jdk.unsupported.desktop")
}

/// Compact profile classification for `-P` / `-profile`.
///
/// Maps standard Java SE packages to their Java 8 Compact Profile (`compact1`, `compact2`,
/// `compact3`, or `full JRE`), returning `None` for non-standard or JDK-internal packages.
#[must_use]
pub fn compact_profile_for_package(package: &str) -> Option<&'static str> {
    if COMPACT1_PACKAGES.contains(&package) {
        return Some("compact1");
    }
    if COMPACT2_PACKAGES.contains(&package) {
        return Some("compact2");
    }
    if COMPACT3_PACKAGES.contains(&package) {
        return Some("compact3");
    }
    if package.starts_with("java.") || package.starts_with("javax.") {
        return Some("full JRE");
    }
    None
}

const COMPACT1_PACKAGES: &[&str] = &[
    "java.io",
    "java.lang",
    "java.lang.annotation",
    "java.lang.invoke",
    "java.lang.ref",
    "java.lang.reflect",
    "java.math",
    "java.net",
    "java.nio",
    "java.nio.channels",
    "java.nio.channels.spi",
    "java.nio.charset",
    "java.nio.charset.spi",
    "java.nio.file",
    "java.nio.file.attribute",
    "java.nio.file.spi",
    "java.security",
    "java.security.cert",
    "java.security.interfaces",
    "java.security.spec",
    "java.text",
    "java.text.spi",
    "java.time",
    "java.time.chrono",
    "java.time.format",
    "java.time.temporal",
    "java.time.zone",
    "java.util",
    "java.util.concurrent",
    "java.util.concurrent.atomic",
    "java.util.concurrent.locks",
    "java.util.function",
    "java.util.jar",
    "java.util.logging",
    "java.util.regex",
    "java.util.spi",
    "java.util.stream",
    "java.util.zip",
    "javax.crypto",
    "javax.crypto.interfaces",
    "javax.crypto.spec",
    "javax.net",
    "javax.net.ssl",
    "javax.security.auth",
    "javax.security.auth.callback",
    "javax.security.auth.login",
    "javax.security.auth.spi",
    "javax.security.auth.x500",
    "javax.security.cert",
];

const COMPACT2_PACKAGES: &[&str] = &[
    "java.rmi",
    "java.rmi.dgc",
    "java.rmi.registry",
    "java.rmi.server",
    "java.sql",
    "javax.rmi.ssl",
    "javax.sql",
    "javax.transaction.xa",
    "javax.xml",
    "javax.xml.datatype",
    "javax.xml.namespace",
    "javax.xml.parsers",
    "javax.xml.stream",
    "javax.xml.stream.events",
    "javax.xml.stream.util",
    "javax.xml.transform",
    "javax.xml.transform.dom",
    "javax.xml.transform.sax",
    "javax.xml.transform.stax",
    "javax.xml.transform.stream",
    "javax.xml.validation",
    "javax.xml.xpath",
    "org.w3c.dom",
    "org.w3c.dom.bootstrap",
    "org.w3c.dom.events",
    "org.w3c.dom.ls",
    "org.xml.sax",
    "org.xml.sax.ext",
    "org.xml.sax.helpers",
];

const COMPACT3_PACKAGES: &[&str] = &[
    "java.lang.instrument",
    "java.lang.management",
    "java.security.acl",
    "java.util.prefs",
    "javax.annotation.processing",
    "javax.lang.model",
    "javax.lang.model.element",
    "javax.lang.model.type",
    "javax.lang.model.util",
    "javax.management",
    "javax.management.loading",
    "javax.management.modelmbean",
    "javax.management.monitor",
    "javax.management.openmbean",
    "javax.management.relation",
    "javax.management.remote",
    "javax.management.remote.rmi",
    "javax.management.timer",
    "javax.naming",
    "javax.naming.directory",
    "javax.naming.event",
    "javax.naming.ldap",
    "javax.naming.spi",
    "javax.script",
    "javax.security.auth.kerberos",
    "javax.security.sasl",
    "javax.smartcardio",
    "javax.sql.rowset",
    "javax.sql.rowset.serial",
    "javax.sql.rowset.spi",
    "javax.tools",
    "javax.xml.crypto",
    "javax.xml.crypto.dom",
    "javax.xml.crypto.dsig",
    "javax.xml.crypto.dsig.dom",
    "javax.xml.crypto.dsig.keyinfo",
    "javax.xml.crypto.dsig.spec",
    "org.ietf.jgss",
];

/// Static specification of a built-in JDK module (used in WASM / no-JImage mode).
pub(crate) struct BuiltinModuleSpec {
    pub(crate) name: &'static str,
    pub(crate) requires_transitive: &'static [&'static str],
    pub(crate) requires_plain: &'static [&'static str],
    pub(crate) exported_packages: &'static [&'static str],
    pub(crate) internal_packages: &'static [&'static str],
}

/// Core JDK system module specifications for offline / WebAssembly analysis.
pub(crate) const BUILTIN_JDK25_MODULES: &[BuiltinModuleSpec] = &[
    BuiltinModuleSpec {
        name: "java.base",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &[
            "java.io",
            "java.lang",
            "java.lang.annotation",
            "java.lang.classfile",
            "java.lang.classfile.attribute",
            "java.lang.classfile.constantpool",
            "java.lang.classfile.instruction",
            "java.lang.constant",
            "java.lang.foreign",
            "java.lang.invoke",
            "java.lang.module",
            "java.lang.ref",
            "java.lang.reflect",
            "java.lang.runtime",
            "java.math",
            "java.net",
            "java.net.spi",
            "java.nio",
            "java.nio.channels",
            "java.nio.channels.spi",
            "java.nio.charset",
            "java.nio.charset.spi",
            "java.nio.file",
            "java.nio.file.attribute",
            "java.nio.file.spi",
            "java.security",
            "java.security.cert",
            "java.security.interfaces",
            "java.security.spec",
            "java.text",
            "java.text.spi",
            "java.time",
            "java.time.chrono",
            "java.time.format",
            "java.time.temporal",
            "java.time.zone",
            "java.util",
            "java.util.concurrent",
            "java.util.concurrent.atomic",
            "java.util.concurrent.locks",
            "java.util.function",
            "java.util.jar",
            "java.util.random",
            "java.util.regex",
            "java.util.spi",
            "java.util.stream",
            "java.util.zip",
            "javax.crypto",
            "javax.crypto.interfaces",
            "javax.crypto.spec",
            "javax.net",
            "javax.net.ssl",
            "javax.security.auth",
            "javax.security.auth.callback",
            "javax.security.auth.login",
            "javax.security.auth.spi",
            "javax.security.auth.x500",
            "javax.security.cert",
        ],
        internal_packages: &[
            "com.sun.crypto.provider",
            "jdk.internal.access",
            "jdk.internal.classfile",
            "jdk.internal.foreign",
            "jdk.internal.io",
            "jdk.internal.loader",
            "jdk.internal.logger",
            "jdk.internal.misc",
            "jdk.internal.module",
            "jdk.internal.org.objectweb.asm",
            "jdk.internal.perf",
            "jdk.internal.ref",
            "jdk.internal.reflect",
            "jdk.internal.util",
            "jdk.internal.vm",
            "sun.invoke.util",
            "sun.net",
            "sun.net.dns",
            "sun.net.util",
            "sun.net.www",
            "sun.net.www.http",
            "sun.net.www.protocol.file",
            "sun.net.www.protocol.http",
            "sun.net.www.protocol.https",
            "sun.net.www.protocol.jar",
            "sun.nio",
            "sun.nio.ch",
            "sun.nio.cs",
            "sun.nio.fs",
            "sun.reflect.annotation",
            "sun.reflect.generics.reflectiveObjects",
            "sun.reflect.misc",
            "sun.security.action",
            "sun.security.jca",
            "sun.security.pkcs",
            "sun.security.provider",
            "sun.security.rsa",
            "sun.security.ssl",
            "sun.security.timestamp",
            "sun.security.tools",
            "sun.security.util",
            "sun.security.validator",
            "sun.security.x509",
            "sun.text",
            "sun.util",
            "sun.util.calendar",
            "sun.util.locale",
            "sun.util.logging",
        ],
    },
    BuiltinModuleSpec {
        name: "java.compiler",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &[
            "javax.annotation.processing",
            "javax.lang.model",
            "javax.lang.model.element",
            "javax.lang.model.type",
            "javax.lang.model.util",
            "javax.tools",
        ],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.datatransfer",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["java.awt.datatransfer"],
        internal_packages: &["sun.datatransfer"],
    },
    BuiltinModuleSpec {
        name: "java.desktop",
        requires_transitive: &["java.datatransfer", "java.xml"],
        requires_plain: &["java.prefs"],
        exported_packages: &[
            "java.applet",
            "java.awt",
            "java.awt.color",
            "java.awt.desktop",
            "java.awt.dnd",
            "java.awt.event",
            "java.awt.font",
            "java.awt.geom",
            "java.awt.im",
            "java.awt.im.spi",
            "java.awt.image",
            "java.awt.image.renderable",
            "java.awt.print",
            "java.beans",
            "java.beans.beancontext",
            "javax.accessibility",
            "javax.imageio",
            "javax.imageio.event",
            "javax.imageio.metadata",
            "javax.imageio.plugins.bmp",
            "javax.imageio.plugins.jpeg",
            "javax.imageio.plugins.tiff",
            "javax.imageio.spi",
            "javax.imageio.stream",
            "javax.print",
            "javax.print.attribute",
            "javax.print.attribute.standard",
            "javax.print.event",
            "javax.sound",
            "javax.sound.midi",
            "javax.sound.midi.spi",
            "javax.sound.sampled",
            "javax.sound.sampled.spi",
            "javax.swing",
            "javax.swing.border",
            "javax.swing.colorchooser",
            "javax.swing.event",
            "javax.swing.filechooser",
            "javax.swing.plaf",
            "javax.swing.plaf.basic",
            "javax.swing.plaf.metal",
            "javax.swing.plaf.multi",
            "javax.swing.plaf.nimbus",
            "javax.swing.plaf.synth",
            "javax.swing.table",
            "javax.swing.text",
            "javax.swing.text.html",
            "javax.swing.text.html.parser",
            "javax.swing.text.rtf",
            "javax.swing.tree",
            "javax.swing.undo",
        ],
        internal_packages: &[
            "com.sun.beans",
            "com.sun.imageio.plugins.common",
            "sun.awt",
            "sun.font",
            "sun.java2d",
            "sun.print",
            "sun.swing",
        ],
    },
    BuiltinModuleSpec {
        name: "java.instrument",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["java.lang.instrument"],
        internal_packages: &["sun.instrument"],
    },
    BuiltinModuleSpec {
        name: "java.logging",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["java.util.logging"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.management",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &[
            "java.lang.management",
            "javax.management",
            "javax.management.loading",
            "javax.management.modelmbean",
            "javax.management.monitor",
            "javax.management.openmbean",
            "javax.management.relation",
            "javax.management.remote",
            "javax.management.timer",
        ],
        internal_packages: &[
            "com.sun.jmx.mbeanserver",
            "com.sun.jmx.remote.internal",
            "sun.management",
        ],
    },
    BuiltinModuleSpec {
        name: "java.management.rmi",
        requires_transitive: &["java.management", "java.rmi"],
        requires_plain: &["java.naming"],
        exported_packages: &["javax.management.remote.rmi"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.naming",
        requires_transitive: &[],
        requires_plain: &["java.security.sasl"],
        exported_packages: &[
            "javax.naming",
            "javax.naming.directory",
            "javax.naming.event",
            "javax.naming.ldap",
            "javax.naming.ldap.spi",
            "javax.naming.spi",
        ],
        internal_packages: &["com.sun.jndi.ldap", "com.sun.jndi.toolkit.ctx"],
    },
    BuiltinModuleSpec {
        name: "java.net.http",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["java.net.http"],
        internal_packages: &["jdk.internal.net.http"],
    },
    BuiltinModuleSpec {
        name: "java.prefs",
        requires_transitive: &[],
        requires_plain: &["java.xml"],
        exported_packages: &["java.util.prefs"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.rmi",
        requires_transitive: &[],
        requires_plain: &["java.logging"],
        exported_packages: &[
            "java.rmi",
            "java.rmi.dgc",
            "java.rmi.registry",
            "java.rmi.server",
            "javax.rmi.ssl",
        ],
        internal_packages: &["sun.rmi.registry", "sun.rmi.server", "sun.rmi.transport"],
    },
    BuiltinModuleSpec {
        name: "java.scripting",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["javax.script"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.se",
        requires_transitive: &[
            "java.compiler",
            "java.datatransfer",
            "java.desktop",
            "java.instrument",
            "java.logging",
            "java.management",
            "java.management.rmi",
            "java.naming",
            "java.net.http",
            "java.prefs",
            "java.rmi",
            "java.scripting",
            "java.security.jgss",
            "java.security.sasl",
            "java.sql",
            "java.sql.rowset",
            "java.transaction.xa",
            "java.xml",
            "java.xml.crypto",
        ],
        requires_plain: &[],
        exported_packages: &[],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.security.jgss",
        requires_transitive: &[],
        requires_plain: &["java.naming"],
        exported_packages: &["javax.security.auth.kerberos", "org.ietf.jgss"],
        internal_packages: &["sun.security.jgss", "sun.security.krb5"],
    },
    BuiltinModuleSpec {
        name: "java.security.sasl",
        requires_transitive: &[],
        requires_plain: &["java.logging"],
        exported_packages: &["javax.security.sasl"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.smartcardio",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["javax.smartcardio"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.sql",
        requires_transitive: &["java.logging", "java.transaction.xa", "java.xml"],
        requires_plain: &[],
        exported_packages: &["java.sql", "javax.sql"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.sql.rowset",
        requires_transitive: &["java.logging", "java.naming", "java.sql"],
        requires_plain: &[],
        exported_packages: &[
            "javax.sql.rowset",
            "javax.sql.rowset.serial",
            "javax.sql.rowset.spi",
        ],
        internal_packages: &["com.sun.rowset"],
    },
    BuiltinModuleSpec {
        name: "java.transaction.xa",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["javax.transaction.xa"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "java.xml",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &[
            "javax.xml",
            "javax.xml.catalog",
            "javax.xml.datatype",
            "javax.xml.namespace",
            "javax.xml.parsers",
            "javax.xml.stream",
            "javax.xml.stream.events",
            "javax.xml.stream.util",
            "javax.xml.transform",
            "javax.xml.transform.dom",
            "javax.xml.transform.sax",
            "javax.xml.transform.stax",
            "javax.xml.transform.stream",
            "javax.xml.validation",
            "javax.xml.xpath",
            "org.w3c.dom",
            "org.w3c.dom.bootstrap",
            "org.w3c.dom.events",
            "org.w3c.dom.ls",
            "org.w3c.dom.ranges",
            "org.w3c.dom.traversal",
            "org.w3c.dom.views",
            "org.xml.sax",
            "org.xml.sax.ext",
            "org.xml.sax.helpers",
        ],
        internal_packages: &[
            "com.sun.org.apache.xalan.internal.xsltc.trax",
            "com.sun.org.apache.xerces.internal.parsers",
            "com.sun.org.apache.xml.internal.serializer",
            "com.sun.org.apache.xpath.internal",
        ],
    },
    BuiltinModuleSpec {
        name: "java.xml.crypto",
        requires_transitive: &["java.xml"],
        requires_plain: &["java.logging"],
        exported_packages: &[
            "javax.xml.crypto",
            "javax.xml.crypto.dom",
            "javax.xml.crypto.dsig",
            "javax.xml.crypto.dsig.dom",
            "javax.xml.crypto.dsig.keyinfo",
            "javax.xml.crypto.dsig.spec",
        ],
        internal_packages: &["com.sun.org.apache.xml.internal.security"],
    },
    BuiltinModuleSpec {
        name: "jdk.compiler",
        requires_transitive: &["java.compiler"],
        requires_plain: &[],
        exported_packages: &[
            "com.sun.source.doctree",
            "com.sun.source.tree",
            "com.sun.source.util",
            "com.sun.tools.javac",
        ],
        internal_packages: &[
            "com.sun.tools.javac.api",
            "com.sun.tools.javac.tree",
            "com.sun.tools.javac.util",
        ],
    },
    BuiltinModuleSpec {
        name: "jdk.httpserver",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["com.sun.net.httpserver", "com.sun.net.httpserver.spi"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.jfr",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["jdk.jfr", "jdk.jfr.consumer"],
        internal_packages: &["jdk.jfr.internal"],
    },
    BuiltinModuleSpec {
        name: "jdk.management",
        requires_transitive: &["java.management"],
        requires_plain: &[],
        exported_packages: &["com.sun.management", "jdk.management"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.management.jfr",
        requires_transitive: &["java.management", "jdk.jfr"],
        requires_plain: &["jdk.management"],
        exported_packages: &["jdk.management.jfr"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.net",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["jdk.net", "jdk.nio"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.nio.mapmode",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["jdk.nio.mapmode"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.security.auth",
        requires_transitive: &[],
        requires_plain: &["java.naming"],
        exported_packages: &[
            "com.sun.security.auth",
            "com.sun.security.auth.callback",
            "com.sun.security.auth.login",
            "com.sun.security.auth.module",
        ],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.unsupported",
        requires_transitive: &[],
        requires_plain: &[],
        exported_packages: &["com.sun.nio.file", "sun.misc", "sun.reflect"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.unsupported.desktop",
        requires_transitive: &["java.desktop"],
        requires_plain: &[],
        exported_packages: &["jdk.swing.interop"],
        internal_packages: &[],
    },
    BuiltinModuleSpec {
        name: "jdk.xml.dom",
        requires_transitive: &["java.xml"],
        requires_plain: &[],
        exported_packages: &[
            "org.w3c.dom.css",
            "org.w3c.dom.html",
            "org.w3c.dom.stylesheets",
            "org.w3c.dom.xpath",
        ],
        internal_packages: &[],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_suggested_replacement_exact_package_prefix_and_fallback() {
        assert_eq!(
            suggested_replacement("sun.misc.Unsafe"),
            "See https://openjdk.org/jeps/260"
        );
        assert_eq!(
            suggested_replacement("sun.misc.OtherClass"),
            "Removed / unsupported internal API; see https://openjdk.org/jeps/260"
        );
        assert_eq!(
            suggested_replacement("jdk.internal.misc.Unsafe"),
            "Use supported java.* API"
        );
        assert_eq!(
            suggested_replacement("sun.misc2.NotMatched"),
            "Remove dependency on JDK internal API"
        );
        assert_eq!(
            suggested_replacement("com.example.internal.Foo"),
            "Remove dependency on JDK internal API"
        );
    }

    #[test]
    fn test_unsupported_jdk_module_and_compact_profiles() {
        assert!(is_unsupported_jdk_module("jdk.unsupported"));
        assert!(is_unsupported_jdk_module("jdk.unsupported.desktop"));
        assert!(!is_unsupported_jdk_module("java.base"));

        assert_eq!(compact_profile_for_package("java.lang"), Some("compact1"));
        assert_eq!(compact_profile_for_package("java.sql"), Some("compact2"));
        assert_eq!(
            compact_profile_for_package("java.lang.management"),
            Some("compact3")
        );
        assert_eq!(compact_profile_for_package("java.awt"), Some("full JRE"));
        assert_eq!(compact_profile_for_package("javax.swing"), Some("full JRE"));
        assert_eq!(compact_profile_for_package("com.example"), None);
    }
}
