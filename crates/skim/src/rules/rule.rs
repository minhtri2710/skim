//! Rule families (src/rules/rule.ts): the title and description every rule id of a family shares.

use skim_core::model::FindingFact;

pub struct Family {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
}

pub const RULES: &[Family] = &[
    Family {
        id: "forbidden",
        title: "Forbidden dependency",
        description: "A module imports a module or package that a forbidden rule in .skim-rules.yaml disallows.",
    },
    Family {
        id: "no-circular",
        title: "Circular import",
        description: "Modules import each other in a cycle, which couples them and makes load order fragile.",
    },
    Family {
        id: "layers",
        title: "Layer violation",
        description: "A module in a lower layer imports a module in a higher layer (layers are ordered top to bottom).",
    },
    Family {
        id: "allowed",
        title: "Import outside the allowed list",
        description: "Allowed rules exist in .skim-rules.yaml and this import matches none of them.",
    },
    Family {
        id: "reachable",
        title: "Forbidden transitive dependency",
        description: "A module reaches a module through a chain of imports that a reachable rule in .skim-rules.yaml disallows.",
    },
    Family {
        id: "deprecated",
        title: "Deprecated package",
        description: "The installed package.json of an imported package carries a deprecated notice.",
    },
    Family {
        id: "undeclared",
        title: "Undeclared dependency",
        description: "An imported package is missing from the nearest package.json, so installs from the manifest may not provide it.",
    },
    Family {
        id: "dev-in-prod",
        title: "Development dependency in production code",
        description: "Non-test code imports a package declared only in devDependencies, which production installs omit.",
    },
    Family {
        id: "types",
        title: "Package without types",
        description: "An imported package has neither bundled type declarations nor a DefinitelyTyped @types package, so skim cannot resolve calls and side effects through it.",
    },
    Family {
        id: "taint",
        title: "Untrusted input reaches a dangerous sink",
        description: "Request data (body, query, params, headers, cookies) flows without a sanitizer into a sink such as a raw SQL string, a shell command, eval, a file path, a redirect, an outbound URL, HTML or a deserializer.",
    },
    Family {
        id: "secrets",
        title: "Hard-coded secret",
        description: "A credential (provider key, private key, token or password literal) is stored in the repository, where every clone and CI log can read it.",
    },
    Family {
        id: "iac",
        title: "Insecure infrastructure configuration",
        description: "A Dockerfile, docker-compose, Kubernetes or Terraform setting weakens isolation, reproducibility or data protection.",
    },
    Family {
        id: "vuln",
        title: "Vulnerable dependency",
        description: "A locked package version is affected by a known vulnerability in the OSV database; reachability says whether entry points reach code that imports it.",
    },
    Family {
        id: "shared-database",
        title: "Table written by several services",
        description: "Two or more services write the same table or collection, so neither owns its schema and a change in one can break the other.",
    },
    Family {
        id: "unowned-service",
        title: "Service without an owner",
        description: "The repository has a CODEOWNERS file but no entry covers any file of this service and its catalog-info.yaml names no owner, so changes to it are not routed to a reviewer.",
    },
    Family {
        id: "deprecated-api",
        title: "Call to a deprecated API",
        description: "An outbound HTTP call matches a route that the provider's OpenAPI document marks deprecated.",
    },
    Family {
        id: "unmatched-route-call",
        title: "Call to a route no service serves",
        description: "An outbound HTTP call to a known service matches none of the routes that service serves in code or declares in OpenAPI.",
    },
    Family {
        id: "orphan-topic",
        title: "Topic without a producer or consumer",
        description: "A queue topic is published but never consumed in the workspace, or consumed but never published; another system may be on the other end.",
    },
    Family {
        id: "openapi-drift",
        title: "API document and code routes differ",
        description: "A service declares an operation in its OpenAPI document that no code route serves, or serves a code route its document does not declare. A near match (a router mount prefix, a literal for a declared parameter) is a note naming the candidate.",
    },
    Family {
        id: "service-boundary",
        title: "Import across a service boundary",
        description: "A file imports a file another service (package, workspace project or catalog Component) owns, coupling to its code instead of its API.",
    },
    Family {
        id: "unused",
        title: "Unused code or dependency",
        description: "unused:file: a source file no entry file reaches through imports. unused:export: an export no other file uses (types and re-exports count). unused:dependency: a package.json dependency no file imports, no script runs and no config names.",
    },
    Family {
        id: "pattern",
        title: "Structural pattern match",
        description: "Code matches a structural pattern: a rule of the built-in pack (hard-coded JWT keys, disabled TLS verification, weak password hashes, predictable tokens, SQL built from strings, shell=True) or a pattern in .skim-rules.yaml.",
    },
    Family {
        id: "idempotency",
        title: "Retryable entry point performs a non-idempotent write without a guard",
        description: "Webhooks and queue consumers are delivered at least once, so a retry repeats every side effect. A write that is not an upsert, not decided by a dedupe check or claim keyed by a value of the delivery it also uses (an enclosing condition or an earlier exit, not a check after it), and not keyed by an idempotency key from the delivery runs twice on redelivery. A claim must commit with the write: committed apart, a failure between them drops the write on redelivery. A transaction alone, a check of another value and a key made per delivery are not guards.",
    },
];

/// "forbidden:ui-not-to-db" -> the "forbidden" family; an unknown family is an error.
pub fn rule_family(rule_id: &str) -> Result<&'static Family, String> {
    let family = rule_id.split(':').next().unwrap_or("");
    RULES
        .iter()
        .find(|f| f.id == family)
        .ok_or_else(|| format!("unknown rule id {rule_id}"))
}

pub fn severity_order(severity: &str) -> u8 {
    match severity {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    }
}

/// True when no rule is given, or the finding's rule id or family equals it.
pub fn matches_rule(f: &FindingFact, rule: Option<&str>) -> Result<bool, String> {
    Ok(match rule {
        None => true,
        Some(r) => f.rule_id == r || rule_family(&f.rule_id)?.id == r,
    })
}
