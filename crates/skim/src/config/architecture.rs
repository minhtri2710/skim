use super::{DEPENDENCY_TYPES, Error, Input, Serialize, Severity, regex, rule_name_ok, severity};

fn name(i: &mut Input) -> String {
    let s = i.string();
    if !i.malformed && !rule_name_ok(&s) {
        i.error("use letters, digits, '.', '_' or '-'")
    }
    s
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct From {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_not: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orphan: Option<bool>,
}

fn from(i: &mut Input, forbidden: bool) -> From {
    let f = i.object(|i| From {
        path: i.optional("path", regex),
        path_not: i.optional("pathNot", regex),
        orphan: if forbidden {
            i.optional("orphan", |i| i.literal(true))
        } else {
            None
        },
    });
    if !i.malformed && f.path.is_none() && f.path_not.is_none() && f.orphan.is_none() {
        i.error(if forbidden {
            "set from.path, from.pathNot and/or from.orphan"
        } else {
            "set from.path and/or from.pathNot"
        })
    }
    f
}

fn dependencies(i: &mut Input) -> Vec<String> {
    i.nonempty_list(|i| {
        let v = i.value.expect("array item");
        if let Some(s) = v.as_str()
            && DEPENDENCY_TYPES.contains(&s)
        {
            return s.to_owned();
        }
        i.invalid(format!(
            "unknown dependency type {}; use one of {}",
            v.to_json(),
            DEPENDENCY_TYPES.join(", ")
        ));
        String::new()
    })
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_not: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dependency_types_not: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub could_not_resolve: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub more_than_one_dependency_type: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circular: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_not: Option<String>,
}

enum Relation {
    Allowed,
    Forbidden,
    Reachable,
}

fn target(i: &mut Input, relation: Relation) -> Target {
    let t = i.object(|i| {
        let mut t = Target {
            path: i.optional("path", regex),
            path_not: i.optional("pathNot", regex),
            ..Default::default()
        };
        if !matches!(relation, Relation::Reachable) {
            t.package = i.optional("package", regex);
            t.dependency_types = i.optional("dependencyTypes", dependencies);
            t.dependency_types_not = i.optional("dependencyTypesNot", dependencies);
            t.could_not_resolve = i.optional("couldNotResolve", |i| i.boolean());
            t.more_than_one_dependency_type =
                i.optional("moreThanOneDependencyType", |i| i.boolean());
        }
        if matches!(relation, Relation::Forbidden) {
            t.circular = i.optional("circular", |i| i.literal(true));
        }
        if !matches!(relation, Relation::Allowed) {
            t.via = i.optional("via", regex);
            t.via_not = i.optional("viaNot", regex);
        }
        t
    });
    if i.malformed {
        return t;
    }
    if matches!(relation, Relation::Reachable) {
        if t.path.is_none() && t.path_not.is_none() {
            i.error("set to.path and/or to.pathNot")
        }
        return t;
    }
    if t.path.is_some() && t.package.is_some() {
        i.error("set at most one of to.path or to.package")
    }
    if t == Target::default() {
        i.error("set at least one condition on to")
    }
    if t.circular.is_some() && t.package.is_some() {
        i.field("package", |i| {
            i.error("a cycle runs through project files; drop to.package")
        })
    }
    if t.circular.is_none() && (t.via.is_some() || t.via_not.is_some()) {
        i.field("via", |i| i.error("via and viaNot need to.circular: true"))
    }
    t
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Forbidden {
    pub name: String,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub from: From,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<Target>,
}

pub(super) fn forbidden(i: &mut Input) -> Forbidden {
    let r = i.object(|i| Forbidden {
        name: i.field("name", name),
        severity: severity(i, "severity", Error),
        comment: i.optional("comment", |i| i.string()),
        from: i.field("from", |i| from(i, true)),
        to: i.optional("to", |i| target(i, Relation::Forbidden)),
    });
    if !i.malformed && r.from.orphan.is_some() == r.to.is_some() {
        i.field("to", |i| {
            i.error(if r.to.is_some() {
                "an orphan has no imports; drop to"
            } else {
                "set to, or from.orphan: true"
            })
        })
    }
    r
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Allowed {
    pub from: From,
    pub to: Target,
}

pub(super) fn allowed(i: &mut Input) -> Allowed {
    i.object(|i| Allowed {
        from: i.field("from", |i| from(i, false)),
        to: i.field("to", |i| target(i, Relation::Allowed)),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Reachable {
    pub name: String,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub from: From,
    pub to: Target,
    pub allowed: bool,
}

pub(super) fn reachable(i: &mut Input) -> Reachable {
    i.object(|i| Reachable {
        name: i.field("name", name),
        severity: severity(i, "severity", Error),
        comment: i.optional("comment", |i| i.string()),
        from: i.field("from", |i| from(i, false)),
        to: i.field("to", |i| target(i, Relation::Reachable)),
        allowed: i.field("allowed", |i| i.literal(false)),
    })
}
