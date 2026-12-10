use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SURFACE_SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "kebab-case")]
pub enum Attr {
    Type { name: String },
    Required { value: bool },
    Default { value: Option<Value> },
    Choices { values: Option<BTreeSet<String>> },
    Capability { value: bool },
    Restrictions { values: BTreeSet<String> },
    Members { values: BTreeSet<String> },
    Exact { value: Value },
    Info { value: Value },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub aliases: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, Attr>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, BTreeMap<String, Node>>,
}

impl Node {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn attr(mut self, name: &str, attr: Attr) -> Self {
        self.attrs.insert(name.to_string(), attr);
        self
    }

    pub fn child(&mut self, group: &str, name: &str, node: Node) {
        self.groups
            .entry(group.to_string())
            .or_default()
            .insert(name.to_string(), node);
    }

    fn is_required_without_default(&self) -> bool {
        let required = self
            .attrs
            .values()
            .any(|a| matches!(a, Attr::Required { value: true }));
        let defaulted = self
            .attrs
            .values()
            .any(|a| matches!(a, Attr::Default { value: Some(_) }));
        required && !defaulted
    }

    fn count(&self) -> usize {
        1 + self
            .groups
            .values()
            .flat_map(BTreeMap::values)
            .map(Node::count)
            .sum::<usize>()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Surface {
    pub schema: u32,
    pub ecosystem: String,
    pub name: String,
    pub version: String,
    pub root: Node,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
}

impl Surface {
    #[must_use]
    pub fn new(ecosystem: &str, name: &str, version: &str, root: Node) -> Self {
        Self {
            schema: SURFACE_SCHEMA,
            ecosystem: ecosystem.to_string(),
            name: name.to_string(),
            version: version.to_string(),
            root,
            findings: Vec::new(),
        }
    }

    #[must_use]
    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        blake3::hash(&bytes).to_hex().to_string()
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.root.count()
    }
}

pub trait Widening {
    fn widens(&self, old: &str, new: &str) -> bool;
}

pub struct NoWidening;

impl Widening for NoWidening {
    fn widens(&self, old: &str, new: &str) -> bool {
        old == new
    }
}

pub struct WidenTo<'a> {
    pub top: &'a str,
    pub pairs: &'a [(&'a str, &'a str)],
}

impl Widening for WidenTo<'_> {
    fn widens(&self, old: &str, new: &str) -> bool {
        old == new || new == self.top || self.pairs.iter().any(|(o, n)| *o == old && *n == new)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViolationKind {
    Removed,
    AliasRemoved,
    TypeNarrowed,
    BecameRequired,
    NewRequired,
    DefaultChanged,
    ChoicesRemoved,
    ChoicesBounded,
    CapabilityRemoved,
    RestrictionAdded,
    MemberRemoved,
    ValueChanged,
    AttrRemoved,
    RuleChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    pub kind: ViolationKind,
    pub path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Superset,
    Narrowed,
    Error,
}

impl Verdict {
    #[must_use]
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Superset => 0,
            Self::Narrowed => 1,
            Self::Error => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Side {
    pub ecosystem: String,
    pub name: String,
    pub version: String,
    pub digest: String,
    pub nodes: usize,
}

impl From<&Surface> for Side {
    fn from(s: &Surface) -> Self {
        Self {
            ecosystem: s.ecosystem.clone(),
            name: s.name.clone(),
            version: s.version.clone(),
            digest: s.digest(),
            nodes: s.node_count(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Judgement {
    pub verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<Side>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<Side>,
    pub additions: usize,
    pub violations: Vec<Violation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waived: Vec<Waived>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unused_waivers: Vec<Waiver>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiver {
    pub kind: ViolationKind,
    pub path: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waived {
    pub violation: Violation,
    pub reason: String,
}

impl Judgement {
    #[must_use]
    pub fn with_waivers(mut self, waivers: &[Waiver]) -> Self {
        if self.verdict == Verdict::Error {
            return self;
        }
        let mut used = vec![false; waivers.len()];
        let mut kept = Vec::new();
        for v in std::mem::take(&mut self.violations) {
            match waivers.iter().position(|w| w.kind == v.kind && w.path == v.path) {
                Some(i) => {
                    used[i] = true;
                    self.waived.push(Waived { violation: v, reason: waivers[i].reason.clone() });
                }
                None => kept.push(v),
            }
        }
        self.violations = kept;
        self.unused_waivers = waivers
            .iter()
            .zip(&used)
            .filter(|(_, u)| !**u)
            .map(|(w, _)| w.clone())
            .collect();
        self.verdict = if self.violations.is_empty() && self.unused_waivers.is_empty() {
            Verdict::Superset
        } else {
            Verdict::Narrowed
        };
        self
    }
}

impl Judgement {
    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Error,
            old: None,
            new: None,
            additions: 0,
            violations: Vec::new(),
            waived: Vec::new(),
            unused_waivers: Vec::new(),
            error: Some(message.into()),
        }
    }
}

#[must_use]
pub fn judge(old: &Surface, new: &Surface, widening: &dyn Widening) -> Judgement {
    if old.ecosystem != new.ecosystem {
        let mut j = Judgement::error(format!(
            "ecosystems differ: {} vs {}",
            old.ecosystem, new.ecosystem
        ));
        j.old = Some(old.into());
        j.new = Some(new.into());
        return j;
    }
    let mut violations = Vec::new();
    let mut additions = 0;
    judge_node(&old.root, &new.root, &mut Vec::new(), widening, &mut violations, &mut additions);
    violations.sort_by(|a, b| (a.kind, &a.path).cmp(&(b.kind, &b.path)));
    Judgement {
        verdict: if violations.is_empty() {
            Verdict::Superset
        } else {
            Verdict::Narrowed
        },
        old: Some(old.into()),
        new: Some(new.into()),
        additions,
        violations,
        waived: Vec::new(),
        unused_waivers: Vec::new(),
        error: None,
    }
}

fn json<T: Serialize>(v: &T) -> Option<Value> {
    serde_json::to_value(v).ok()
}

fn push(out: &mut Vec<Violation>, kind: ViolationKind, path: &[String], old: Option<Value>, new: Option<Value>) {
    out.push(Violation {
        kind,
        path: path.to_vec(),
        old,
        new,
    });
}

fn find<'a>(group: &'a BTreeMap<String, Node>, name: &str) -> Option<(&'a String, &'a Node)> {
    group
        .get_key_value(name)
        .or_else(|| group.iter().find(|(_, n)| n.aliases.contains(name)))
}

fn judge_node(
    old: &Node,
    new: &Node,
    path: &mut Vec<String>,
    widening: &dyn Widening,
    out: &mut Vec<Violation>,
    additions: &mut usize,
) {
    for (name, old_attr) in &old.attrs {
        path.push(format!("@{name}"));
        match new.attrs.get(name) {
            None => {
                if !matches!(old_attr, Attr::Info { .. } | Attr::Default { value: None } | Attr::Choices { values: None } | Attr::Required { value: false } | Attr::Capability { value: false } | Attr::Restrictions { .. }) {
                    push(out, ViolationKind::AttrRemoved, path, json(old_attr), None);
                }
            }
            Some(new_attr) => judge_attr(old_attr, new_attr, path, widening, out),
        }
        path.pop();
    }
    for (name, new_attr) in &new.attrs {
        if old.attrs.contains_key(name) {
            continue;
        }
        path.push(format!("@{name}"));
        match new_attr {
            Attr::Required { value: true } => {
                push(out, ViolationKind::BecameRequired, path, None, json(new_attr));
            }
            Attr::Restrictions { values } if !values.is_empty() => {
                push(out, ViolationKind::RestrictionAdded, path, None, json(values));
            }
            Attr::Choices { values: Some(_) } => {
                push(out, ViolationKind::ChoicesBounded, path, None, json(new_attr));
            }
            _ => {}
        }
        path.pop();
    }

    for (group_name, old_group) in &old.groups {
        let empty = BTreeMap::new();
        let new_group = new.groups.get(group_name).unwrap_or(&empty);
        for (name, old_child) in old_group {
            path.push(format!("{group_name}:{name}"));
            match find(new_group, name) {
                None => push(out, ViolationKind::Removed, path, None, None),
                Some((_, new_child)) => {
                    for alias in &old_child.aliases {
                        if find(new_group, alias).is_none() {
                            push(out, ViolationKind::AliasRemoved, path, Some(Value::String(alias.clone())), None);
                        }
                    }
                    judge_node(old_child, new_child, path, widening, out, additions);
                }
            }
            path.pop();
        }
    }
    for (group_name, new_group) in &new.groups {
        let empty = BTreeMap::new();
        let old_group = old.groups.get(group_name).unwrap_or(&empty);
        for (name, new_child) in new_group {
            let known = old_group.contains_key(name)
                || old_group.values().any(|o| o.aliases.contains(name))
                || new_child.aliases.iter().any(|a| old_group.contains_key(a));
            if known {
                continue;
            }
            *additions += 1;
            if new_child.is_required_without_default() {
                path.push(format!("{group_name}:{name}"));
                push(out, ViolationKind::NewRequired, path, None, None);
                path.pop();
            }
        }
    }
}

fn judge_attr(old: &Attr, new: &Attr, path: &[String], widening: &dyn Widening, out: &mut Vec<Violation>) {
    match (old, new) {
        (Attr::Type { name: o }, Attr::Type { name: n }) => {
            if !widening.widens(o, n) {
                push(out, ViolationKind::TypeNarrowed, path, json(o), json(n));
            }
        }
        (Attr::Required { value: o }, Attr::Required { value: n }) => {
            if !o && *n {
                push(out, ViolationKind::BecameRequired, path, json(o), json(n));
            }
        }
        (Attr::Default { value: o }, Attr::Default { value: n }) => {
            if o != n {
                push(out, ViolationKind::DefaultChanged, path, json(o), json(n));
            }
        }
        (Attr::Choices { values: o }, Attr::Choices { values: n }) => match (o, n) {
            (_, None) => {}
            (None, Some(_)) => push(out, ViolationKind::ChoicesBounded, path, None, json(n)),
            (Some(o), Some(n)) => {
                let gone: BTreeSet<&String> = o.difference(n).collect();
                if !gone.is_empty() {
                    push(out, ViolationKind::ChoicesRemoved, path, json(&gone), None);
                }
            }
        },
        (Attr::Capability { value: o }, Attr::Capability { value: n }) => {
            if *o && !n {
                push(out, ViolationKind::CapabilityRemoved, path, json(o), json(n));
            }
        }
        (Attr::Restrictions { values: o }, Attr::Restrictions { values: n }) => {
            let added: BTreeSet<&String> = n.difference(o).collect();
            if !added.is_empty() {
                push(out, ViolationKind::RestrictionAdded, path, None, json(&added));
            }
        }
        (Attr::Members { values: o }, Attr::Members { values: n }) => {
            let gone: BTreeSet<&String> = o.difference(n).collect();
            if !gone.is_empty() {
                push(out, ViolationKind::MemberRemoved, path, json(&gone), None);
            }
        }
        (Attr::Exact { value: o }, Attr::Exact { value: n }) => {
            if o != n {
                push(out, ViolationKind::ValueChanged, path, Some(o.clone()), Some(n.clone()));
            }
        }
        (Attr::Info { .. }, Attr::Info { .. }) => {}
        _ => push(out, ViolationKind::RuleChanged, path, json(old), json(new)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(ty: &str, required: bool, default: Option<Value>) -> Node {
        Node::new()
            .attr("type", Attr::Type { name: ty.into() })
            .attr("required", Attr::Required { value: required })
            .attr("default", Attr::Default { value: default })
    }

    fn surface(options: &[(&str, Node)]) -> Surface {
        let mut module = Node::new();
        for (name, node) in options {
            module.child("option", name, node.clone());
        }
        let mut root = Node::new();
        root.child("module", "m", module);
        Surface::new("test", "c", "1", root)
    }

    fn kinds(j: &Judgement) -> Vec<ViolationKind> {
        j.violations.iter().map(|v| v.kind).collect()
    }

    #[test]
    fn identical_is_superset() {
        let s = surface(&[("a", option("str", false, None))]);
        let j = judge(&s, &s, &NoWidening);
        assert_eq!(j.verdict, Verdict::Superset);
        assert_eq!(j.verdict.exit_code(), 0);
    }

    #[test]
    fn additions_are_allowed_and_counted() {
        let old = surface(&[("a", option("str", false, None))]);
        let new = surface(&[("a", option("str", false, None)), ("b", option("str", false, None))]);
        let j = judge(&old, &new, &NoWidening);
        assert_eq!(j.verdict, Verdict::Superset);
        assert_eq!(j.additions, 1);
    }

    #[test]
    fn a_removed_option_is_named() {
        let old = surface(&[("a", option("str", false, None)), ("b", option("str", false, None))]);
        let new = surface(&[("a", option("str", false, None))]);
        let j = judge(&old, &new, &NoWidening);
        assert_eq!(j.verdict.exit_code(), 1);
        assert_eq!(kinds(&j), vec![ViolationKind::Removed]);
        assert_eq!(j.violations[0].path, vec!["module:m".to_string(), "option:b".to_string()]);
    }

    #[test]
    fn a_rename_with_the_old_name_as_alias_is_preserved() {
        let old = surface(&[("old_name", option("str", false, None))]);
        let mut renamed = option("str", false, None);
        renamed.aliases.insert("old_name".into());
        let new = surface(&[("new_name", renamed)]);
        let j = judge(&old, &new, &NoWidening);
        assert_eq!(j.verdict, Verdict::Superset, "{:?}", j.violations);
        assert_eq!(j.additions, 0);
    }

    #[test]
    fn a_dropped_alias_is_named() {
        let mut aliased = option("str", false, None);
        aliased.aliases.insert("x".into());
        let old = surface(&[("a", aliased)]);
        let new = surface(&[("a", option("str", false, None))]);
        assert_eq!(kinds(&judge(&old, &new, &NoWidening)), vec![ViolationKind::AliasRemoved]);
    }

    #[test]
    fn type_narrowing_and_widening() {
        let old = surface(&[("a", option("str", false, None))]);
        let new = surface(&[("a", option("int", false, None))]);
        assert_eq!(kinds(&judge(&old, &new, &NoWidening)), vec![ViolationKind::TypeNarrowed]);
        let raw = surface(&[("a", option("raw", false, None))]);
        let widen = WidenTo { top: "raw", pairs: &[] };
        assert_eq!(judge(&old, &raw, &widen).verdict, Verdict::Superset);
    }

    #[test]
    fn required_rules() {
        let old = surface(&[("a", option("str", false, None))]);
        let became = surface(&[("a", option("str", true, None))]);
        assert_eq!(kinds(&judge(&old, &became, &NoWidening)), vec![ViolationKind::BecameRequired]);
        let added = surface(&[("a", option("str", false, None)), ("b", option("str", true, None))]);
        assert_eq!(kinds(&judge(&old, &added, &NoWidening)), vec![ViolationKind::NewRequired]);
        let defaulted = surface(&[("a", option("str", false, None)), ("b", option("str", true, Some(Value::from("x"))))]);
        assert_eq!(judge(&old, &defaulted, &NoWidening).verdict, Verdict::Superset);
    }

    #[test]
    fn default_and_choices_rules() {
        let old = surface(&[("a", option("str", false, Some(Value::from("x"))).attr("choices", Attr::Choices { values: Some(["x".to_string(), "y".to_string()].into()) }))]);
        let changed = surface(&[("a", option("str", false, Some(Value::from("y"))).attr("choices", Attr::Choices { values: Some(["x".to_string()].into()) }))]);
        assert_eq!(
            kinds(&judge(&old, &changed, &NoWidening)),
            vec![ViolationKind::DefaultChanged, ViolationKind::ChoicesRemoved]
        );
        let unbounded = surface(&[("a", option("str", false, Some(Value::from("x"))).attr("choices", Attr::Choices { values: None }))]);
        assert_eq!(judge(&old, &unbounded, &NoWidening).verdict, Verdict::Superset);
        let free = surface(&[("a", option("str", false, None))]);
        let bounded = surface(&[("a", option("str", false, None).attr("choices", Attr::Choices { values: Some(["x".to_string()].into()) }))]);
        assert_eq!(kinds(&judge(&free, &bounded, &NoWidening)), vec![ViolationKind::ChoicesBounded]);
    }

    #[test]
    fn capability_restriction_and_member_rules() {
        let mk = |cap: bool, r: &[&str], m: &[&str]| {
            let mut root = Node::new()
                .attr("check_mode", Attr::Capability { value: cap })
                .attr("constraints", Attr::Restrictions { values: r.iter().map(|s| s.to_string()).collect() })
                .attr("members", Attr::Members { values: m.iter().map(|s| s.to_string()).collect() });
            root.child("x", "y", Node::new());
            Surface::new("test", "c", "1", root)
        };
        let old = mk(true, &["r1"], &["m1", "m2"]);
        let new = mk(false, &["r1", "r2"], &["m1"]);
        assert_eq!(
            kinds(&judge(&old, &new, &NoWidening)),
            vec![ViolationKind::CapabilityRemoved, ViolationKind::RestrictionAdded, ViolationKind::MemberRemoved]
        );
        assert_eq!(judge(&new, &old, &NoWidening).verdict, Verdict::Superset);
    }

    #[test]
    fn nested_suboptions_are_judged() {
        let mut parent_old = option("dict", false, None);
        parent_old.child("option", "inner", option("str", false, None));
        let parent_new = option("dict", false, None);
        let j = judge(&surface(&[("p", parent_old)]), &surface(&[("p", parent_new)]), &NoWidening);
        assert_eq!(j.violations[0].path.last().unwrap(), "option:inner");
    }

    #[test]
    fn ecosystems_must_match_and_digest_is_stable() {
        let a = surface(&[("a", option("str", false, None))]);
        let mut b = a.clone();
        b.ecosystem = "other".into();
        assert_eq!(judge(&a, &b, &NoWidening).verdict.exit_code(), 2);
        assert_eq!(a.digest(), a.clone().digest());
        assert_ne!(a.digest(), b.digest());
    }

    #[test]
    fn a_waiver_names_its_violation_and_an_unused_waiver_is_red() {
        let old = surface(&[("a", option("str", false, None)), ("b", option("str", false, None))]);
        let new = surface(&[("a", option("str", false, None))]);
        let path = vec!["module:m".to_string(), "option:b".to_string()];
        let waiver = Waiver { kind: ViolationKind::Removed, path, reason: "r".into() };
        let j = judge(&old, &new, &NoWidening).with_waivers(&[waiver.clone()]);
        assert_eq!(j.verdict, Verdict::Superset);
        assert_eq!(j.waived.len(), 1);
        let clean = judge(&new, &new, &NoWidening).with_waivers(&[waiver]);
        assert_eq!(clean.verdict, Verdict::Narrowed);
        assert_eq!(clean.unused_waivers.len(), 1);
    }

    #[test]
    fn judgement_round_trips() {
        let old = surface(&[("a", option("str", false, None))]);
        let j = judge(&old, &surface(&[]), &NoWidening);
        let back: Judgement = serde_json::from_str(&serde_json::to_string(&j).unwrap()).unwrap();
        assert_eq!(back, j);
    }
}
