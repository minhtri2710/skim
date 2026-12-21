use super::{
    Input, PATTERN_LANGUAGES, Serialize, Severity, Value, Warning, metavar_ok, rule_id, severity,
    where_regex,
};
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Formula {
    Snippet(String),
    Any { any: Vec<Formula> },
    All { all: Vec<Formula> },
    Not { not: Box<Formula> },
}

fn formula(i: &mut Input, allow_not: bool) -> Formula {
    // A malformed branch invalidates the enclosing formula; valid branches retain leaf diagnostics.
    let start = i.checkpoint();
    if matches!(i.value, Some(Value::String(_))) {
        return Formula::Snippet(i.text());
    }
    let result = i.object(|i| {
        let any = i.optional("any", any);
        let all = i.optional("all", all);
        let not = if allow_not {
            i.optional("not", |i| Box::new(formula(i, false)))
        } else {
            None
        };
        match (any, all, not) {
            (Some(any), None, None) => Some(Formula::Any { any }),
            (None, Some(all), None) => Some(Formula::All { all }),
            (None, None, Some(not)) => Some(Formula::Not { not }),
            _ => None,
        }
    });
    if i.malformed || result.is_none() {
        i.invalid_formula(start);
    }
    result.unwrap_or_else(|| Formula::Snippet(String::new()))
}

fn any(i: &mut Input) -> Vec<Formula> {
    i.nonempty_list(|i| formula(i, false))
}

fn all(i: &mut Input) -> Vec<Formula> {
    i.nonempty_list(|i| formula(i, true))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Condition {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
}

fn case_regex(i: &mut Input) -> String {
    let s = i.string();
    if !i.malformed && where_regex(&s).is_err() {
        i.error("invalid regular expression")
    }
    s
}

fn condition(key: &str, i: &mut Input) -> Condition {
    if !metavar_ok(key) {
        i.invalid("Invalid key in record");
        return Condition::default();
    }
    let c = i.object(|i| Condition {
        regex: i.optional("regex", case_regex),
        r#type: i.optional("type", case_regex),
    });
    if !i.malformed && c.regex.is_none() && c.r#type.is_none() {
        i.error("set regex and/or type")
    }
    c
}

fn builtin_id(i: &mut Input) -> String {
    let id = i.string();
    if !i.malformed
        && !id.strip_prefix("builtin/").is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    {
        i.error("Invalid string: must match pattern /^builtin\\/[a-z0-9-]+$/")
    }
    id
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pattern {
    pub id: String,
    pub language: String,
    pub severity: Severity,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub any: Option<Vec<Formula>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<Vec<Formula>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inside: Option<Formula>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_inside: Option<Formula>,
    #[serde(serialize_with = "super::ordered_map")]
    pub r#where: Vec<(String, Condition)>,
    pub redact: Vec<String>,
    pub confidence: f64,
}

fn pattern(i: &mut Input, id: fn(&mut Input) -> String) -> Pattern {
    let p = i.object(|i| Pattern {
        id: i.field("id", id),
        language: i.field("language", |i| i.choice(PATTERN_LANGUAGES)),
        severity: severity(i, "severity", Warning),
        message: i.field("message", |i| i.text()),
        pattern: i.optional("pattern", |i| i.text()),
        any: i.optional("any", any),
        all: i.optional("all", all),
        inside: i.optional("inside", |i| formula(i, false)),
        not_inside: i.optional("notInside", |i| formula(i, false)),
        r#where: i
            .optional("where", |i| i.record(condition))
            .unwrap_or_default(),
        redact: i
            .optional("redact", |i| {
                i.list(|i| {
                    let s = i.string();
                    if !i.malformed && !metavar_ok(&s) {
                        i.error("a metavariable such as X or $X")
                    }
                    s
                })
            })
            .unwrap_or_default(),
        confidence: i.optional("confidence", |i| i.probability()).unwrap_or(1.),
    });
    if !i.malformed
        && [p.pattern.is_some(), p.any.is_some(), p.all.is_some()]
            .into_iter()
            .filter(|yes| *yes)
            .count()
            != 1
    {
        i.error("set exactly one of pattern, any or all")
    }
    p
}

pub(super) fn patterns(i: &mut Input) -> Vec<Pattern> {
    let rules = i.list(|i| pattern(i, rule_id));
    let mut seen = HashSet::new();
    if !i.malformed && rules.iter().any(|p| !seen.insert((&p.id, &p.language))) {
        i.error("pattern rule ids must be unique per language")
    }
    rules
}

pub(crate) fn builtin_pattern(raw: &Value) -> Result<Value, String> {
    let p = Input::read(raw, |i| pattern(i, builtin_id)).map_err(|errors| errors.join("; "))?;
    Ok(super::document(p))
}
