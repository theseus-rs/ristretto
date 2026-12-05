//! Glob and name filtering for JFR events, categories, and threads.

use crate::event::RecordedEvent;
use crate::metadata::{Metadata, TypeDescriptor};

/// Matches `text` against an OpenJDK-style glob `pattern` supporting `*` (zero or more chars)
/// and `?` (single char).
#[must_use]
pub fn matches_glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pat_idx, mut text_idx) = (0usize, 0usize);
    let mut wildcard_pat: Option<usize> = None;
    let mut wildcard_text = 0usize;

    while let Some(&tc) = t.get(text_idx) {
        if let Some(&pc) = p.get(pat_idx)
            && (pc == '?' || pc == tc)
        {
            pat_idx += 1;
            text_idx += 1;
        } else if p.get(pat_idx) == Some(&'*') {
            wildcard_pat = Some(pat_idx);
            pat_idx += 1;
            wildcard_text = text_idx;
        } else if let Some(sp) = wildcard_pat {
            pat_idx = sp + 1;
            wildcard_text += 1;
            text_idx = wildcard_text;
        } else {
            return false;
        }
    }

    while p.get(pat_idx) == Some(&'*') {
        pat_idx += 1;
    }
    pat_idx == p.len()
}

/// Splits a comma-separated filter string into trimmed, non-empty patterns.
#[must_use]
pub fn parse_filter_list(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

/// Returns `true` if `event_name` (qualified or simple name) matches any pattern in `patterns`.
#[must_use]
pub fn matches_event_name(patterns: &[String], event_name: &str) -> bool {
    let simple = event_name
        .rsplit_once('.')
        .map_or(event_name, |(_, tail)| tail);
    patterns
        .iter()
        .any(|pat| matches_glob(pat, event_name) || matches_glob(pat, simple))
}

/// Returns `true` if any category in `categories` (or their comma-joined path) matches `patterns`.
///
/// Honors `OpenJDK` shorthand aliases (`"JVM"` -> `"Java Virtual Machine"`,
/// `"OS"` -> `"Operating System"`).
#[must_use]
pub fn matches_categories(patterns: &[String], categories: &[String]) -> bool {
    if categories.is_empty() {
        return false;
    }
    let joined = categories.join(", ");
    for pat in patterns {
        let expanded = expand_category_alias(pat);
        if matches_glob(expanded, &joined)
            || categories.iter().any(|cat| matches_glob(expanded, cat))
        {
            return true;
        }
    }
    false
}

fn expand_category_alias(pattern: &str) -> &str {
    match pattern {
        "JVM" => "Java Virtual Machine",
        "OS" => "Operating System",
        other => other,
    }
}

/// Inclusive event and category filter used by `print` and `metadata`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventFilter {
    /// Event name or glob patterns (empty means all events).
    pub events: Vec<String>,
    /// Category name or glob patterns (empty means all categories).
    pub categories: Vec<String>,
}

impl EventFilter {
    /// Returns `true` if no event or category restrictions are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.categories.is_empty()
    }

    /// Returns `true` if `type_desc` satisfies this filter.
    #[must_use]
    pub fn matches_type(&self, type_desc: &TypeDescriptor, metadata: &Metadata) -> bool {
        if self.events.is_empty() && self.categories.is_empty() {
            return true;
        }
        let event_match =
            !self.events.is_empty() && matches_event_name(&self.events, &type_desc.name);
        let category_match = !self.categories.is_empty()
            && matches_categories(&self.categories, &type_desc.categories(metadata));

        // OpenJDK `print --events A --categories B` includes events matching EITHER filter when both are given.
        match (self.events.is_empty(), self.categories.is_empty()) {
            (false, true) => event_match,
            (true, false) => category_match,
            (false, false) => event_match || category_match,
            (true, true) => true,
        }
    }
}

/// Action performed by a single [`FilterRule`] during `scrub`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterAction {
    /// Include matching events.
    Include,
    /// Exclude matching events.
    Exclude,
}

/// Target attribute matched by a [`FilterRule`] during `scrub`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterTarget {
    /// Match against qualified or simple event type name.
    Event,
    /// Match against `@Category` annotations.
    Category,
    /// Match against thread names referenced by the event.
    Thread,
}

/// An ordered include/exclude rule applied by [`ScrubFilter`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterRule {
    /// Whether matching events are included or excluded.
    pub action: FilterAction,
    /// Attribute inspected by this rule.
    pub target: FilterTarget,
    /// Glob / exact patterns for this rule.
    pub patterns: Vec<String>,
}

impl FilterRule {
    /// Evaluates whether this rule matches `event`.
    #[must_use]
    pub fn matches(
        &self,
        event: &RecordedEvent,
        type_desc: Option<&TypeDescriptor>,
        metadata: &Metadata,
    ) -> bool {
        match self.target {
            FilterTarget::Event => matches_event_name(&self.patterns, &event.type_name),
            FilterTarget::Category => type_desc
                .is_some_and(|td| matches_categories(&self.patterns, &td.categories(metadata))),
            FilterTarget::Thread => {
                let threads = event.referenced_thread_names();
                threads
                    .iter()
                    .any(|t| self.patterns.iter().any(|p| matches_glob(p, t)))
            }
        }
    }
}

/// Ordered include/exclude filter chain used by `jfr scrub`.
///
/// Matches `OpenJDK` `jfr scrub` semantics:
/// - If any include rule is present before the first exclude rule (or if only include rules exist),
///   an event starts excluded unless an include rule matches it; otherwise it starts included.
/// - Subsequent rules are applied in the exact order specified.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrubFilter {
    /// Ordered sequence of include and exclude rules.
    pub rules: Vec<FilterRule>,
}

impl ScrubFilter {
    /// Appends a rule to the filter chain.
    pub fn push(&mut self, action: FilterAction, target: FilterTarget, patterns: Vec<String>) {
        if !patterns.is_empty() {
            self.rules.push(FilterRule {
                action,
                target,
                patterns,
            });
        }
    }

    /// Returns `true` if `event` should be retained in the scrubbed recording.
    #[must_use]
    pub fn should_keep(
        &self,
        event: &RecordedEvent,
        type_desc: Option<&TypeDescriptor>,
        metadata: &Metadata,
    ) -> bool {
        if self.rules.is_empty() {
            return true;
        }
        // Per OpenJDK ScrubCommand: if the first rule is an include rule, start with `false`;
        // if the first rule is an exclude rule, start with `true`.
        let mut keep = self
            .rules
            .first()
            .is_some_and(|r| r.action == FilterAction::Exclude);
        for rule in &self.rules {
            if rule.matches(event, type_desc, metadata) {
                keep = rule.action == FilterAction::Include;
            }
        }
        keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_glob_matching() {
        assert!(matches_glob("jdk.Socket*", "jdk.SocketRead"));
        assert!(matches_glob("jdk.Socket*", "jdk.SocketWrite"));
        assert!(!matches_glob("jdk.Socket*", "jdk.FileRead"));
        assert!(matches_glob("*Flag", "jdk.BooleanFlag"));
        assert!(matches_glob("Thread?tart", "ThreadStart"));
        assert!(!matches_glob("Thread?tart", "ThreadRestart"));
        assert!(matches_glob("*", "anything"));
    }

    #[test]
    fn test_category_aliases() {
        let jvm_cats = vec!["Java Virtual Machine".to_string(), "Flag".to_string()];
        assert!(matches_categories(&["JVM".to_string()], &jvm_cats));
        assert!(matches_categories(&["*Flag*".to_string()], &jvm_cats));
        assert!(!matches_categories(&["OS".to_string()], &jvm_cats));

        let os_cats = vec!["Operating System".to_string()];
        assert!(matches_categories(&["OS".to_string()], &os_cats));
    }
}
