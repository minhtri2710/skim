//! Infrastructure-as-code checks (src/scan/iac.ts): Dockerfiles, docker-compose, Kubernetes manifests and Terraform
//! heuristics. Every check is its own rule id.

use super::conceal::Span;
use super::{ScanHit, basename, redact};
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::yaml::{self, Kind, Node};

pub const TERRAFORM_CAVEAT: &str = "Terraform checks are line and block heuristics, not an HCL evaluation: variables, modules and computed values are not resolved";

fn rule(id: &str) -> (&'static str, &'static str) {
    match id {
        "docker-user-root" => (
            "warning",
            "container runs as root (no USER, or USER root, in the final stage)",
        ),
        "docker-latest" => (
            "warning",
            "base image is untagged or :latest, so builds are not reproducible",
        ),
        "docker-add-url" => (
            "warning",
            "ADD downloads a URL without checksum verification; use curl with a checksum or COPY",
        ),
        "docker-curl-pipe-sh" => ("warning", "a downloaded script is piped into a shell"),
        "docker-env-secret" => ("error", "a credential is baked into the image with ENV"),
        "compose-privileged" => ("error", "service runs privileged"),
        "compose-host-network" => ("warning", "service shares the host network namespace"),
        "compose-docker-sock" => (
            "error",
            "the Docker socket is mounted, which grants root on the host",
        ),
        "k8s-privileged" => ("error", "container runs privileged"),
        "k8s-privilege-escalation" => ("warning", "allowPrivilegeEscalation is not set to false"),
        "k8s-run-as-non-root" => ("warning", "runAsNonRoot is not true for the container"),
        "k8s-host-path" => ("error", "a hostPath volume exposes the node filesystem"),
        "k8s-resource-limits" => ("warning", "container has no CPU and memory limits"),
        "k8s-latest-image" => ("warning", "image is untagged or :latest"),
        "tf-public-s3" => (
            "error",
            "S3 bucket ACL or public access block allows public access",
        ),
        "tf-open-admin-port" => ("error", "ingress from 0.0.0.0/0 to SSH (22) or RDP (3389)"),
        "tf-unencrypted-storage" => ("error", "storage encryption is turned off"),
        "tf-iam-wildcard" => ("error", "IAM policy allows every action on every resource"),
        other => panic!("unknown IaC rule {other}"),
    }
}

fn hit(id: &str, file: &str, line: i64, detail: &str, extra: Vec<(&str, Value)>) -> ScanHit {
    let (severity, title) = rule(id);
    let terraform = id.starts_with("tf-");
    let mut evidence = Object::new();
    evidence.insert("check".into(), Value::str(id));
    evidence.insert("detail".into(), Value::str(detail));
    for (k, v) in extra {
        evidence.insert(k.into(), v);
    }
    ScanHit {
        rule_id: format!("iac:{id}"),
        severity: severity.into(),
        file: file.to_string(),
        line,
        col: 1,
        message: format!(
            "{title}: {detail}{}",
            if terraform { " (heuristic)" } else { "" }
        ),
        evidence,
        confidence: if terraform { 0.7 } else { 1.0 },
        detail: terraform.then(|| TERRAFORM_CAVEAT.to_string()),
    }
}

fn s(v: &str) -> Value {
    Value::str(v)
}

/// "latest" or "" (untagged) for an image reference without a digest; None when it is pinned.
fn floating_tag(image: &str) -> Option<&'static str> {
    if image.contains("@sha256:") || image.contains('$') {
        return None;
    }
    let last = &image[image.rfind('/').map_or(0, |i| i + 1)..];
    match last.find(':') {
        None => Some(""),
        Some(i) => (&last[i + 1..] == "latest").then_some("latest"),
    }
}

fn secret_name(key: &str) -> bool {
    skim_core::re!(
        r"(password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)",
        "i"
    )
    .test(key)
}

fn lines(text: &str) -> Vec<String> {
    skim_core::re!(r"\r?\n")
        .split(text)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect()
}

fn split_ws(s: &str, re: &JsRegex) -> Vec<String> {
    re.split(s)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect()
}

// ---------------------------------------------------------------- Dockerfile

pub fn is_dockerfile(file: &str) -> bool {
    let name = basename(file);
    skim_core::re!(r"^(Dockerfile|Containerfile)(\..+)?$").test(name)
        || name.ends_with(".dockerfile")
}

struct Instruction {
    line: i64,
    /// Its last line.
    end: i64,
    op: String,
    args: String,
}

/// Instructions with continuation lines joined, each with its first line.
fn instructions(text: &str) -> Vec<Instruction> {
    let mut out = Vec::new();
    let mut cur: Option<(i64, String)> = None;
    for (i, raw) in lines(text).iter().enumerate() {
        let t = js::trim(raw);
        if cur.is_none() && (t.is_empty() || t.starts_with('#')) {
            continue;
        }
        if cur.is_some() && t.starts_with('#') {
            continue;
        }
        let piece = t.strip_suffix('\\').unwrap_or(t);
        cur = Some(match cur {
            None => (i as i64 + 1, piece.to_string()),
            Some((line, text)) => (line, format!("{text} {piece}")),
        });
        if !t.ends_with('\\') {
            let (line, text) = cur.take().unwrap();
            if let Some(m) = skim_core::re!(r"^(\w+)\s*(.*)$", "s").exec(&text) {
                out.push(Instruction {
                    line,
                    end: i as i64 + 1,
                    op: js::to_upper(&m.get(1).unwrap_or_default()),
                    args: js::trim(&m.get(2).unwrap_or_default()).to_string(),
                });
            }
        }
    }
    out
}

pub fn scan_dockerfile(file: &str, text: &str) -> Vec<ScanHit> {
    let mut out = Vec::new();
    let mut stages: Vec<String> = Vec::new();
    let mut last_from = 0;
    let mut user: Option<(i64, String)> = None;
    for ins in instructions(text) {
        match ins.op.as_str() {
            "FROM" => {
                let words: Vec<String> = split_ws(&ins.args, skim_core::re!(r"\s+"))
                    .into_iter()
                    .filter(|w| !w.starts_with("--"))
                    .collect();
                let image = words.first().cloned().unwrap_or_default();
                if words.get(1).is_some_and(|w| js::to_lower(w) == "as")
                    && words.get(2).is_some_and(|w| !w.is_empty())
                {
                    stages.push(js::to_lower(&words[2]));
                }
                last_from = ins.line;
                user = None;
                if image != "scratch"
                    && !stages.contains(&js::to_lower(&image))
                    && floating_tag(&image).is_some()
                {
                    out.push(hit(
                        "docker-latest",
                        file,
                        ins.line,
                        &format!("FROM {image}"),
                        vec![("image", s(&image))],
                    ));
                }
            }
            "USER" => {
                let name = split_ws(&ins.args, skim_core::re!(r"[\s:]"))
                    .into_iter()
                    .next()
                    .unwrap_or_default();
                user = Some((ins.line, name));
            }
            "ADD" => {
                if let Some(url) = split_ws(&ins.args, skim_core::re!(r"\s+"))
                    .into_iter()
                    .find(|w| skim_core::re!(r"^https?:\/\/").test(w))
                {
                    let shown = url_host(&url);
                    let mut extra = Vec::new();
                    if let Some(host) = &shown {
                        extra.push(("url", s(host)));
                    }
                    if !plain_add().test(&ins.args) {
                        extra.push(("redacted", Value::Bool(true)));
                    }
                    out.push(hit(
                        "docker-add-url",
                        file,
                        ins.line,
                        &format!("ADD {}", shown.as_deref().unwrap_or("...")),
                        extra,
                    ));
                }
            }
            "RUN" => {
                if let Some(m) =
                    skim_core::re!(r"\b(curl|wget)\b([^|;&]*)\|\s*(sudo\s+)?((?:ba|z|da)?sh)\b")
                        .exec(&ins.args)
                {
                    let part = |i: usize| m.get(i).unwrap_or_default();
                    let url = command_host(&part(2)).unwrap_or_else(|| "...".into());
                    let sudo = if part(3).is_empty() { "" } else { "sudo " };
                    let extra = if plain_download().test(&ins.args) {
                        vec![]
                    } else {
                        vec![("redacted", Value::Bool(true))]
                    };
                    out.push(hit(
                        "docker-curl-pipe-sh",
                        file,
                        ins.line,
                        &format!("{} {url} | {sudo}{}", part(1), part(4)),
                        extra,
                    ));
                }
            }
            "ENV" => {
                for (key, value) in env_pairs(&ins.args) {
                    if env_secret(&key, &value) {
                        let shown = redact(&value);
                        let extra = vec![
                            ("key", s(&key)),
                            ("redacted", s(&shown)),
                            ("length", Value::Number(js::utf16_len(&value) as f64)),
                        ];
                        out.push(hit(
                            "docker-env-secret",
                            file,
                            ins.line,
                            &format!("ENV {key}={shown}"),
                            extra,
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if last_from > 0 && user.as_ref().is_none_or(|(_, n)| n == "root" || n == "0") {
        let (line, detail) = match &user {
            None => (last_from, "the final stage sets no USER".to_string()),
            Some((l, n)) => (*l, format!("USER {n}")),
        };
        out.push(hit("docker-user-root", file, line, &detail, vec![]));
    }
    out
}

/// The values the Dockerfile checks redact, where they stand: each credential of an ENV, and all arguments of a download
/// that may hold one.
pub fn dockerfile_secrets(text: &str, allowed: &dyn Fn(&str) -> bool) -> Vec<Span> {
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    starts.push(text.len());
    let found = scan_dockerfile("Dockerfile", text);
    let mut out = Vec::new();
    for ins in instructions(text) {
        let from = starts[ins.line as usize - 1];
        let raw = text[from..starts[ins.end as usize].max(from)].trim_end();
        let args = raw
            .char_indices()
            .skip_while(|(_, c)| c.is_whitespace())
            .find(|(_, c)| c.is_whitespace())
            .map_or(raw.len(), |(i, _)| i);
        let mut at = args + (raw[args..].len() - raw[args..].trim_start().len());
        let pairs = if ins.op == "ENV" {
            env_pairs(&ins.args)
        } else {
            vec![]
        };
        for h in found.iter().filter(|h| h.line == ins.line) {
            if h.evidence.get("redacted") == Some(&Value::Bool(true)) {
                out.push(Span {
                    at: from + at..from + raw.len(),
                    shown: h
                        .evidence
                        .get("detail")
                        .and_then(Value::as_str)
                        .map(|d| d.strip_prefix("ADD ").unwrap_or(d))
                        .unwrap_or("...")
                        .to_string(),
                });
            }
        }
        for (key, value) in pairs {
            let Some(k) = raw[at..]
                .match_indices(key.as_str())
                .map(|(i, _)| at + i)
                .find(|i| raw[..*i].ends_with(|c: char| c.is_whitespace()))
            else {
                continue;
            };
            let after = k + key.len();
            let gap = raw[after..]
                .find(|c: char| c != '=' && !c.is_whitespace())
                .unwrap_or(0);
            let v = after + gap;
            let quoted = raw[v..].starts_with(['"', '\'']) && raw[v + 1..].starts_with(&value);
            let end = if quoted {
                v + value.len() + 2
            } else if raw[v..].starts_with(&value) {
                v + value.len()
            } else {
                // its lines were joined: up to the end of the instruction
                raw.len()
            };
            let end = end.min(raw.len());
            if env_secret(&key, &value) {
                if !allowed(&value) {
                    out.push(Span {
                        at: from + v..from + end,
                        shown: redact(&value),
                    });
                }
                at = end;
            } else {
                at = if end == raw.len() { after } else { end };
            }
        }
    }
    out
}

/// Whether an ENV pair bakes a credential into the image.
fn env_secret(key: &str, value: &str) -> bool {
    secret_name(key) && !value.is_empty() && !value.starts_with('$')
}

/// Scheme and host of a URL, the only parts shown: userinfo, path, query and fragment can each hold a credential.
/// None when the host is not certain (a variable, a quote inside, an @ that may belong to a password).
fn url_host(word: &str) -> Option<String> {
    let url = unquote(word);
    let m = skim_core::re!(
        r#"^(https?:\/\/)(?:[^\/?#\s"'\`\\$(){}]*@)?([a-z0-9.-]+(?::\d+)?)([\/?#][^@\s"'\`\\$(){}]*)?$"#,
        "i"
    )
    .exec(&url)?;
    let rest = if m.get(3).is_some() { "/..." } else { "" };
    Some(format!("{}{}{rest}", m.get(1)?, m.get(2)?))
}

/// The host a download command reads from: its one URL, when that stands outside every quoted argument.
fn command_host(args: &str) -> Option<String> {
    let (before, _) = args.split_once("://")?;
    if args.matches("://").count() != 1 || args.contains('\\') {
        return None;
    }
    let start = before.rfind(char::is_whitespace)? + 1;
    let mut quote = None;
    for ch in before[..start].chars().filter(|c| matches!(c, '"' | '\'')) {
        match quote {
            None => quote = Some(ch),
            Some(q) if q == ch => quote = None,
            Some(_) => {}
        }
    }
    let option = before[..start]
        .split_whitespace()
        .next_back()
        .filter(|w| w.starts_with('-') && *w != "-" && !(w.starts_with("--") && w.contains('=')));
    // a URL after an option may be its value, unless the option is written --name=value
    if quote.is_some() || option.is_some_and(|o| !flag().test(o)) {
        return None;
    }
    url_host(args[start..].split_whitespace().next()?)
}

/// Options of curl and wget known to take no value ("-O -" writes to standard output).
const FLAG: &str = r"(?:-[fsSLq]+|-q?O\s?-|--(?:fail|silent|show-error|location|quiet))";

fn flag() -> &'static JsRegex {
    static R: std::sync::LazyLock<JsRegex> =
        std::sync::LazyLock::new(|| JsRegex::new(&format!("^{FLAG}$"), "").unwrap());
    &R
}

/// A URL with nothing that could be a credential: no userinfo, query or fragment, and a path of short lower-case words.
const PLAIN_URL: &str = r"https?:\/\/[a-z0-9.-]+(?::\d+)?(?:\/[a-z.-]{0,30})*";

/// ADD of one plain URL, without options.
fn plain_add() -> &'static JsRegex {
    static R: std::sync::LazyLock<JsRegex> = std::sync::LazyLock::new(|| {
        JsRegex::new(&format!(r"^{PLAIN_URL}\s+[a-z.\/-]+$"), "").unwrap()
    });
    &R
}

/// A RUN that only pipes one plain URL into a shell.
fn plain_download() -> &'static JsRegex {
    static R: std::sync::LazyLock<JsRegex> = std::sync::LazyLock::new(|| {
        let flags = format!(r"(?:\s+{FLAG})*");
        JsRegex::new(
            &format!(
                r"^(?:curl|wget){flags}\s+{PLAIN_URL}{flags}\s*\|\s*(?:sudo\s+)?(?:ba|z|da)?sh(?:\s+-s?)*$"
            ),
            "",
        )
        .unwrap()
    });
    &R
}

fn unquote(s: &str) -> String {
    skim_core::re!(r#"^(["'])(.*)\1$"#).replace_with(s, |m| m.get(2).unwrap_or_default())
}

/// ENV key=value pairs, or the legacy "ENV key value" form.
fn env_pairs(args: &str) -> Vec<(String, String)> {
    if !skim_core::re!(r"^[\w.-]+=").test(args) {
        return match skim_core::re!(r"^([\w.-]+)\s+(.*)$").exec(args) {
            Some(m) => vec![(
                m.get(1).unwrap_or_default(),
                unquote(js::trim(&m.get(2).unwrap_or_default())),
            )],
            None => vec![],
        };
    }
    super::secrets::match_all(
        skim_core::re!(r#"([\w.-]+)=("[^"]*"|'[^']*'|\S*)"#, "g"),
        args,
    )
    .iter()
    .map(|m| {
        (
            m.get(1).unwrap_or_default(),
            unquote(&m.get(2).unwrap_or_default()),
        )
    })
    .collect()
}

// ---------------------------------------------------------------- YAML: docker-compose and Kubernetes

pub fn is_compose_file(file: &str) -> bool {
    skim_core::re!(r"^(docker-)?compose([.-][\w.-]+)?\.ya?ml$").test(basename(file))
}

fn get<'a>(node: Option<&'a Node>, key: &str) -> Option<&'a Node> {
    node?.get(key)
}

fn scalar(node: Option<&Node>) -> Option<&Value> {
    node?.scalar()
}

/// String(scalar(node) ?? "").
fn scalar_string(node: Option<&Node>) -> String {
    match scalar(node) {
        None | Some(Value::Null) => String::new(),
        Some(v) => js::to_display(v),
    }
}

fn is_true(node: Option<&Node>) -> bool {
    matches!(scalar(node), Some(Value::Bool(true)))
}

fn items(node: Option<&Node>) -> Vec<Option<&Node>> {
    match node.map(|n| &*n.kind) {
        Some(Kind::Seq(items)) => items.iter().map(Some).collect(),
        _ => Vec::new(),
    }
}

fn line(node: Option<&Node>, fallback: i64) -> i64 {
    node.map_or(fallback, |n| n.line as i64)
}

pub fn scan_compose(file: &str, text: &str) -> Vec<ScanHit> {
    let mut out = Vec::new();
    for doc in yaml::manifests(text) {
        let Some(services) = doc.get("services") else {
            continue;
        };
        for (key, value) in services.entries() {
            let name = scalar_string(Some(key));
            let svc = Some(value);
            let at = |n: Option<&Node>| line(n, line(svc, 1));
            let service = || vec![("service", s(&name))];
            let privileged = get(svc, "privileged");
            if is_true(privileged) {
                out.push(hit(
                    "compose-privileged",
                    file,
                    at(privileged),
                    &format!("service {name}"),
                    service(),
                ));
            }
            let network = get(svc, "network_mode");
            if matches!(scalar(network), Some(Value::String(n)) if n == "host") {
                out.push(hit(
                    "compose-host-network",
                    file,
                    at(network),
                    &format!("service {name}"),
                    service(),
                ));
            }
            for v in items(get(svc, "volumes")) {
                let source = if v.is_some_and(|n| matches!(&*n.kind, Kind::Map(_))) {
                    scalar_string(get(v, "source"))
                } else {
                    scalar_string(v)
                        .split(':')
                        .next()
                        .unwrap_or_default()
                        .to_string()
                };
                if source.ends_with("/docker.sock") {
                    out.push(hit(
                        "compose-docker-sock",
                        file,
                        at(v),
                        &format!("service {name} mounts {source}"),
                        service(),
                    ));
                }
            }
        }
    }
    out
}

const WORKLOADS: &[&str] = &[
    "Pod",
    "Deployment",
    "StatefulSet",
    "DaemonSet",
    "ReplicaSet",
    "ReplicationController",
    "Job",
    "CronJob",
];

fn pod_spec<'a>(doc: Option<&'a Node>, kind: &str) -> Option<&'a Node> {
    let spec = get(doc, "spec");
    match kind {
        "Pod" => spec,
        "CronJob" => get(
            get(get(get(spec, "jobTemplate"), "spec"), "template"),
            "spec",
        ),
        _ => get(get(spec, "template"), "spec"),
    }
}

pub fn scan_kubernetes(file: &str, text: &str) -> Vec<ScanHit> {
    let mut out = Vec::new();
    for doc in yaml::manifests(text) {
        let root = Some(&doc);
        let kind = scalar_string(get(root, "kind"));
        if scalar(get(root, "apiVersion")).is_none() || !WORKLOADS.contains(&kind.as_str()) {
            continue;
        }
        let name = match scalar(get(get(root, "metadata"), "name")) {
            None | Some(Value::Null) => "?".to_string(),
            Some(v) => js::to_display(v),
        };
        let or_q = |n: Option<&Node>| match scalar(n) {
            None | Some(Value::Null) => "?".to_string(),
            Some(v) => js::to_display(v),
        };
        let Some(spec) = pod_spec(root, &kind) else {
            continue;
        };
        let spec = Some(spec);
        let spec_line = line(spec, 1);
        let pod_non_root = is_true(get(get(spec, "securityContext"), "runAsNonRoot"));
        for v in items(get(spec, "volumes")) {
            if let Some(hp) = get(v, "hostPath") {
                let detail = format!(
                    "{kind} {name} volume {} mounts {}",
                    or_q(get(v, "name")),
                    or_q(get(Some(hp), "path"))
                );
                out.push(hit(
                    "k8s-host-path",
                    file,
                    line(Some(hp), spec_line),
                    &detail,
                    vec![("workload", s(&name))],
                ));
            }
        }
        let mut containers = items(get(spec, "containers"));
        containers.extend(items(get(spec, "initContainers")));
        for c in containers {
            let cname = or_q(get(c, "name"));
            let at = format!("{kind} {name} container {cname}");
            let c_line = line(c, spec_line);
            let wc = || vec![("workload", s(&name)), ("container", s(&cname))];
            let sc = get(c, "securityContext");
            let privileged = get(sc, "privileged");
            if is_true(privileged) {
                out.push(hit(
                    "k8s-privileged",
                    file,
                    line(privileged, c_line),
                    &at,
                    wc(),
                ));
            }
            let esc = get(sc, "allowPrivilegeEscalation");
            if !matches!(scalar(esc), Some(Value::Bool(false))) {
                out.push(hit(
                    "k8s-privilege-escalation",
                    file,
                    line(esc, c_line),
                    &at,
                    wc(),
                ));
            }
            // the container's own value wins over the pod's
            let non_root = match scalar(get(sc, "runAsNonRoot")) {
                None | Some(Value::Null) => pod_non_root,
                Some(v) => *v == Value::Bool(true),
            };
            if !non_root {
                out.push(hit("k8s-run-as-non-root", file, c_line, &at, wc()));
            }
            let limits = get(get(c, "resources"), "limits");
            if get(limits, "cpu").is_none() || get(limits, "memory").is_none() {
                out.push(hit("k8s-resource-limits", file, c_line, &at, wc()));
            }
            let image = get(c, "image");
            let reference = scalar_string(image);
            if !reference.is_empty() && floating_tag(&reference).is_some() {
                let mut extra = wc();
                extra.push(("image", s(&reference)));
                out.push(hit(
                    "k8s-latest-image",
                    file,
                    line(image, c_line),
                    &format!("{at} uses {reference}"),
                    extra,
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------- Terraform

struct Block {
    /// Header words, e.g. ["resource", "aws_s3_bucket", "logs"] or ["ingress"].
    head: Vec<String>,
    /// Lines of the block, with 1-based numbers.
    lines: Vec<(i64, String)>,
}

/// Top-level and nested blocks found by brace counting (strings and comments are stripped first).
fn blocks(text: &str) -> Vec<Block> {
    let mut all: Vec<Block> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (i, raw) in lines(text).iter().enumerate() {
        let n = i as i64 + 1;
        let code = skim_core::re!(r#""(?:[^"\\]|\\.)*""#, "g").replace_all(raw, "\"\"");
        let code = skim_core::re!(r"(#|\/\/).*$").replace_first(&code, "");
        for b in &stack {
            all[*b].lines.push((n, raw.clone()));
        }
        let open = skim_core::re!(r#"^\s*([\w-]+(?:\s+"[^"]*")*)\s*\{\s*$"#)
            .exec(&skim_core::re!(r"(#|\/\/).*$").replace_first(raw, ""));
        let mut depth: i64 = 0;
        for ch in code.chars() {
            depth += match ch {
                '{' => 1,
                '}' => -1,
                _ => 0,
            };
        }
        if let (Some(open), 1) = (&open, depth) {
            let head = super::secrets::match_all(
                skim_core::re!(r#""([^"]*)"|([\w-]+)"#, "g"),
                &open.get(1).unwrap_or_default(),
            )
            .iter()
            .map(|m| m.get(1).or_else(|| m.get(2)).unwrap_or_default())
            .collect();
            all.push(Block {
                head,
                lines: vec![(n, raw.clone())],
            });
            stack.push(all.len() - 1);
            continue;
        }
        while depth < 0 && !stack.is_empty() {
            stack.pop();
            depth += 1;
        }
    }
    all
}

fn attr(b: &Block, name: &str) -> Option<(i64, String)> {
    let re = JsRegex::new(&format!(r"^\s*{name}\s*=\s*(.+?)\s*$"), "").ok()?;
    for (n, text) in &b.lines {
        if let Some(m) = re.exec(text) {
            return Some((
                *n,
                skim_core::re!(r#"^"(.*)"$"#).replace_with(&m.get(1).unwrap_or_default(), |c| {
                    c.get(1).unwrap_or_default()
                }),
            ));
        }
    }
    None
}

/// The lines of each {...} object of a block without its nested objects and comments, e.g. one IAM statement.
fn objects(b: &Block) -> Vec<Vec<(i64, String)>> {
    let mut done = Vec::new();
    let mut open: Vec<Vec<(i64, String)>> = Vec::new();
    for (n, text) in &b.lines {
        for o in &mut open {
            o.push((*n, String::new()));
        }
        let mut quoted = false;
        let mut escaped = false;
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            let comment = ch == '#' || (ch == '/' && chars.peek() == Some(&'/'));
            if !quoted && comment {
                break;
            }
            if !quoted && ch == '{' {
                open.push(vec![(*n, String::new())]);
                continue;
            }
            if !quoted && ch == '}' {
                done.extend(open.pop());
                continue;
            }
            if ch == '"' && !escaped {
                quoted = !quoted;
            }
            escaped = ch == '\\' && !escaped;
            if let Some((_, line)) = open.last_mut().and_then(|o| o.last_mut()) {
                line.push(ch);
            }
        }
    }
    done.extend(open);
    done
}

fn covers_admin_port(b: &Block) -> Option<i64> {
    let num = |name: &str| attr(b, name).map_or(f64::NAN, |(_, v)| js::to_number(&v));
    let (from, to) = (num("from_port"), num("to_port"));
    let protocol = attr(b, "(?:ip_)?protocol").map(|(_, v)| v);
    if matches!(protocol.as_deref(), Some("-1" | "all")) {
        return Some(0);
    }
    [22, 3389]
        .into_iter()
        .find(|p| from <= *p as f64 && *p as f64 <= to)
}

pub fn scan_terraform(file: &str, text: &str) -> Vec<ScanHit> {
    let mut out = Vec::new();
    for b in blocks(text) {
        let label = b.head.join(" ");
        let head = |i: usize| b.head.get(i).map(String::as_str);
        if let Some((n, acl)) = attr(&b, "acl")
            && head(0) == Some("resource")
            && skim_core::re!(r"^public-read(-write)?$").test(&acl)
        {
            out.push(hit(
                "tf-public-s3",
                file,
                n,
                &format!("{label} acl = {acl}"),
                vec![],
            ));
        }
        if head(1) == Some("aws_s3_bucket_public_access_block") {
            for flag in [
                "block_public_acls",
                "block_public_policy",
                "ignore_public_acls",
                "restrict_public_buckets",
            ] {
                if let Some((n, v)) = attr(&b, flag)
                    && v == "false"
                {
                    out.push(hit(
                        "tf-public-s3",
                        file,
                        n,
                        &format!("{label} {flag} = false"),
                        vec![],
                    ));
                }
            }
        }
        let ingress = head(0) == Some("ingress")
            || skim_core::re!(r"security_group_rule$|ingress_rule$").test(head(1).unwrap_or(""));
        let type_ok = head(1) != Some("aws_security_group_rule")
            || attr(&b, "type").is_some_and(|(_, v)| v == "ingress");
        if ingress && type_ok {
            let open = b.lines.iter().find(|(_, t)| {
                t.contains("cidr") && skim_core::re!(r#""0\.0\.0\.0\/0"|"::\/0""#).test(t)
            });
            if let Some((n, _)) = open
                && let Some(port) = covers_admin_port(&b)
            {
                let what = if port == 0 {
                    "all ports".to_string()
                } else {
                    format!("port {port}")
                };
                out.push(hit(
                    "tf-open-admin-port",
                    file,
                    *n,
                    &format!("{label} allows {what} from the internet"),
                    vec![],
                ));
            }
        }
        if matches!(head(0), Some("resource" | "data")) {
            for (n, t) in &b.lines {
                if let Some(m) = skim_core::re!(r"^\s*(encrypted|storage_encrypted|encryption_enabled|enable_encryption|at_rest_encryption_enabled|encrypt_at_rest)\s*=\s*false\b").exec(t) {
                    out.push(hit("tf-unencrypted-storage", file, *n, &format!("{label} {} = false", m.get(1).unwrap_or_default()), vec![]));
                }
            }
            let allowed = objects(&b).into_iter().find_map(|o| {
                let line = |re: &JsRegex| o.iter().find(|(_, t)| re.test(t)).map(|(n, _)| *n);
                if line(skim_core::re!(r#"["']?effect["']?\s*[=:]\s*"deny""#, "i")).is_some() {
                    return None;
                }
                line(skim_core::re!(
                    r#"["']?resources?["']?\s*[=:]\s*\[?\s*"\*"\s*\]?"#,
                    "i"
                ))?;
                line(skim_core::re!(
                    r#"["']?actions?["']?\s*[=:]\s*\[?\s*"\*(:\*)?"\s*\]?"#,
                    "i"
                ))
            });
            if let Some(n) = allowed {
                out.push(hit(
                    "tf-iam-wildcard",
                    file,
                    n,
                    &format!("{label} grants \"*\" on \"*\""),
                    vec![],
                ));
            }
        }
    }
    out
}

/// True for YAML files that may hold Kubernetes manifests (checked per document by apiVersion and kind).
pub fn is_yaml(file: &str) -> bool {
    skim_core::re!(r"\.ya?ml$").test(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_services_and_multiple_manifests_retain_source_lines() {
        let src = "services:\n  api: {privileged: true}\n  api: {network_mode: host}\n---\napiVersion: v1\nkind: Pod\nspec:\n  containers:\n    - name: app\n      securityContext: {privileged: true}\n";
        let compose = scan_compose("compose.yaml", src);
        assert_eq!(compose.iter().map(|h| h.line).collect::<Vec<_>>(), [2, 3]);
        let pod = scan_kubernetes("pod.yaml", src);
        assert_eq!(
            pod.iter()
                .find(|h| h.rule_id == "iac:k8s-privileged")
                .unwrap()
                .line,
            10
        );
    }

    fn only(hits: Vec<ScanHit>, rule: &str) -> Vec<ScanHit> {
        hits.into_iter().filter(|h| h.rule_id == rule).collect()
    }

    fn shown(h: &ScanHit) -> String {
        format!(
            "{}\n{}",
            h.message,
            Value::Object(h.evidence.clone()).to_json()
        )
    }

    #[test]
    fn a_short_env_secret_shows_nothing_of_itself() {
        let hits = scan_dockerfile(
            "Dockerfile",
            "FROM a:1\nENV DB_PASSWORD=wxyz\nENV API_TOKEN=abcdefghijklmnop\n",
        );
        let env = only(hits, "iac:docker-env-secret");
        assert_eq!(env.len(), 2);
        assert!(!shown(&env[0]).contains("wxyz"), "{}", shown(&env[0]));
        assert!(shown(&env[0]).contains("DB_PASSWORD=...[4 chars]"));
        assert!(shown(&env[1]).contains("API_TOKEN=abcd...[16 chars]"));
    }

    #[test]
    fn docker_commands_and_urls_show_the_host_and_nothing_that_may_be_a_credential() {
        let url = "https://h.example/i.sh";
        for (args, detail) in [
            // the value in every place a command can carry it
            (
                r#"curl -d '{"password":"CANARY"}' URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                r#"curl -u bob:"CANARY" URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                r#"TOKEN=ab"CANARY" curl URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                r#"curl -b "session=CANARY" URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                "curl --cookie sid=CANARY URL | sh",
                "curl https://h.example/... | sh",
            ),
            (
                "curl --pass CANARY URL | sh",
                "curl https://h.example/... | sh",
            ),
            (
                r#"curl -H "X-Vault: CANARY" URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                "curl URL?code=CANARY | sh",
                "curl https://h.example/... | sh",
            ),
            (
                "curl URL?access_key_id=CANARY | sh",
                "curl https://h.example/... | sh",
            ),
            (
                "curl https://hooks.slack.com/services/T000/B000/CANARY | sh",
                "curl https://hooks.slack.com/... | sh",
            ),
            (
                "curl https://h.example/ghp_CANARY/i | sudo bash",
                "curl https://h.example/... | sudo bash",
            ),
            (
                "wget -q --header=X-A:CANARY -O - URL | sh",
                "wget https://h.example/... | sh",
            ),
            (
                r#"curl -u "bob:CANARY Y" URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                "curl --user=bob:CANARY URL | sh",
                "curl https://h.example/... | sh",
            ),
            (
                r#"curl "URL?api_key=CANARY" | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                "curl URL?apikey=CANARY | sh",
                "curl https://h.example/... | sh",
            ),
            (
                r#"export GH_TOKEN="CANARY" && curl URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                r#"curl --header "Authorization: Bearer CANARY" URL | sh"#,
                "curl https://h.example/... | sh",
            ),
            (
                "wget --http-passwd=CANARY URL | sh",
                "wget https://h.example/... | sh",
            ),
            (
                "curl https://bob:a@CANARY@h.example | sh",
                "curl https://h.example | sh",
            ),
            (
                "curl -H Authorization:CANARY URL | sh",
                "curl https://h.example/... | sh",
            ),
            (
                "curl URL | sh -s -- --token CANARY",
                "curl https://h.example/... | sh",
            ),
            (
                "mysql -pCANARY && curl URL | sh",
                "curl https://h.example/... | sh",
            ),
            // no certain host: no part of the URL
            (r"curl -H Authorization:\ CANARY URL | sh", "curl ... | sh"),
            ("curl https://$CANARY/i.sh | sh", "curl ... | sh"),
            ("curl https://${A:-b@CANARY/c}/i.sh | sh", "curl ... | sh"),
            ("curl https://CANARY/x@h.example/i.sh | sh", "curl ... | sh"),
            (
                r#"curl https://bob:"CANARY"@h.example/i.sh | sh"#,
                "curl ... | sh",
            ),
            (
                r#"curl -d "a https://CANARY b" h.example | sh"#,
                "curl ... | sh",
            ),
            ("curl -x https://CANARY URL | sh", "curl ... | sh"),
            ("curl CANARY:x@h.example/i.sh | sh", "curl ... | sh"),
            (
                "curl -d https://CANARY h.example/i.sh | sh",
                "curl ... | sh",
            ),
        ] {
            let args = args.replace("URL", url);
            let hits = scan_dockerfile("Dockerfile", &format!("FROM a:1\nRUN {args}\nUSER app\n"));
            assert_eq!(hits.len(), 1, "{args}");
            let text = shown(&hits[0]);
            assert!(!text.contains("CANARY"), "{args}: {text}");
            assert!(
                hits[0].message.ends_with(&format!(": {detail}")),
                "{args}: {text}"
            );
            assert!(hits[0].evidence.contains_key("redacted"), "{args}");
        }
        for (args, detail) in [
            (
                "https://bob:CANARY@h.example/x /x",
                "ADD https://h.example/...",
            ),
            ("https://bob:a@CANARY@h.example /x", "ADD https://h.example"),
            (
                "https://h.example/x?sig=CANARY /x",
                "ADD https://h.example/...",
            ),
            ("https://h.example/x#CANARY /x", "ADD https://h.example/..."),
            ("https://h.example/CANARY/x /x", "ADD https://h.example/..."),
            (
                "https://h.example/x https://bob:CANARY@h.example/y /x",
                "ADD https://h.example/...",
            ),
            ("https://$CANARY/x /x", "ADD ..."),
        ] {
            let hits = scan_dockerfile("Dockerfile", &format!("FROM a:1\nADD {args}\nUSER app\n"));
            assert_eq!(hits.len(), 1, "{args}");
            let text = shown(&hits[0]);
            assert!(!text.contains("CANARY"), "{args}: {text}");
            assert!(
                hits[0].message.ends_with(&format!(": {detail}")),
                "{args}: {text}"
            );
            assert!(hits[0].evidence.contains_key("redacted"), "{args}");
        }
        // an & in the command before the pipe is not matched by the check at all
        let amp = scan_dockerfile(
            "Dockerfile",
            &format!("FROM a:1\nRUN curl -d \"user=a&password=CANARY\" {url} | sh\nUSER app\n"),
        );
        assert!(amp.iter().all(|h| !shown(h).contains("CANARY")));
        let plain = scan_dockerfile(
            "Dockerfile",
            &format!(
                "FROM a:1\nRUN curl -fsSL {url} | sh\nRUN wget -qO- {url} | sudo bash -s -\nADD {url} /x\nUSER app\n"
            ),
        );
        assert_eq!(plain.len(), 3);
        assert!(plain.iter().all(|h| !h.evidence.contains_key("redacted")));
    }

    #[test]
    fn a_container_overrides_the_run_as_non_root_of_its_pod() {
        let pod = |pod: &str, container: &str| {
            let src = format!(
                "apiVersion: v1\nkind: Pod\nspec:\n  securityContext: {{{pod}}}\n  containers:\n    - name: app\n      securityContext: {{{container}}}\n"
            );
            only(scan_kubernetes("pod.yaml", &src), "iac:k8s-run-as-non-root").len()
        };
        let (yes, no) = ("runAsNonRoot: true", "runAsNonRoot: false");
        assert_eq!(pod(yes, no), 1);
        assert_eq!(pod(yes, ""), 0);
        assert_eq!(pod(yes, "runAsNonRoot: null"), 0);
        assert_eq!(pod(no, yes), 0);
        assert_eq!(pod(no, ""), 1);
    }

    #[test]
    fn an_iam_wildcard_is_reported_only_where_the_statement_allows_it() {
        let lines = |src: &str| -> Vec<i64> {
            only(scan_terraform("a.tf", src), "iac:tf-iam-wildcard")
                .iter()
                .map(|h| h.line)
                .collect()
        };
        let statement = |effect: &str| {
            format!(
                "  statement {{\n    {effect}\n    actions   = [\"*\"]\n    resources = [\"*\"]\n    condition {{\n      test = \"Bool\"\n    }}\n  }}\n"
            )
        };
        let doc = |body: &str| format!("data \"aws_iam_policy_document\" \"d\" {{\n{body}}}\n");
        let (deny, allow) = (
            statement("effect = \"Deny\""),
            statement("effect = \"Allow\""),
        );
        assert_eq!(lines(&doc(&deny)), [] as [i64; 0]);
        assert_eq!(lines(&doc(&allow)), [4]);
        assert_eq!(lines(&doc(&statement(""))), [4]);
        assert_eq!(lines(&doc(&format!("{deny}{allow}"))), [12]);
        let json = |a: &str, b: &str| {
            format!(
                "resource \"aws_iam_policy\" \"p\" {{\n  policy = jsonencode({{\n    Statement = [\n      {{ Effect = \"{a}\", Action = \"*\", Resource = \"*\" }},\n      {{ Effect = \"{b}\", Action = \"*\", Resource = \"*\" }}\n    ]\n  }})\n}}\n"
            )
        };
        assert_eq!(lines(&json("Deny", "Deny")), [] as [i64; 0]);
        assert_eq!(lines(&json("Deny", "Allow")), [5]);
        // a deny on everything next to a narrow allow grants no wildcard
        assert_eq!(
            lines(&doc(&format!(
                "{deny}  statement {{\n    actions = [\"s3:Get*\"]\n    resources = [\"*\"]\n  }}\n"
            ))),
            [] as [i64; 0]
        );
    }
}
