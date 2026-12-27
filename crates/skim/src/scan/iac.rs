//! Infrastructure-as-code checks (src/scan/iac.ts): Dockerfiles, docker-compose, Kubernetes manifests and Terraform
//! heuristics. Every check is its own rule id.

use super::{ScanHit, basename, hide_credentials, redact};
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
                    let shown = hide_credentials(&url);
                    let mut extra = vec![("url", s(&shown))];
                    if shown != url {
                        extra.push(("redacted", Value::Bool(true)));
                    }
                    out.push(hit(
                        "docker-add-url",
                        file,
                        ins.line,
                        &format!("ADD {shown}"),
                        extra,
                    ));
                }
            }
            "RUN" => {
                if skim_core::re!(r"\b(curl|wget)\b[^|;&]*\|\s*(sudo\s+)?(ba|z|da)?sh\b")
                    .test(&ins.args)
                {
                    let shown = hide_credentials(&ins.args);
                    let extra = if shown == ins.args {
                        vec![]
                    } else {
                        vec![("redacted", Value::Bool(true))]
                    };
                    out.push(hit(
                        "docker-curl-pipe-sh",
                        file,
                        ins.line,
                        &flat_cmd(&shown),
                        extra,
                    ));
                }
            }
            "ENV" => {
                for (key, value) in env_pairs(&ins.args) {
                    if secret_name(&key) && !value.is_empty() && !value.starts_with('$') {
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

fn flat_cmd(s: &str) -> String {
    let t = skim_core::re!(r"\s+", "g").replace_all(s, " ");
    if js::utf16_len(&t) > 100 {
        format!("{}...", js::slice_utf16(&t, 0, 97))
    } else {
        t
    }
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
    fn docker_commands_and_urls_show_no_credentials() {
        for (args, kept) in [
            ("ADD https://user:CANARY@host/x /x", "@host/x"),
            ("ADD https://CANARY@host/x /x", "@host/x"),
            (
                "ADD https://host/x?v=2&access_token=CANARY&os=linux /x",
                "&os=linux",
            ),
            (
                "ADD https://host/x?X-Amz-Signature=CANARY /x",
                "https://host/x?X-Amz-Signature=",
            ),
            (
                "RUN curl -H \"Authorization: Bearer CANARY\" https://host/i.sh | sh",
                "https://host/i.sh | sh",
            ),
            (
                "RUN curl -fsSLH 'PRIVATE-TOKEN: CANARY' https://host/i.sh | sh",
                "https://host/i.sh | sh",
            ),
            (
                "RUN curl -H Authorization:\\ Bearer\\ CANARY https://host/i.sh | sh",
                "https://host/i.sh | sh",
            ),
            (
                "RUN wget --header=\"X-Api-Key: CANARY\" -qO- https://host/i.sh | sh",
                "https://host/i.sh | sh",
            ),
            (
                "RUN curl -u bob:CANARY https://host/i.sh | sh",
                "https://host/i.sh | sh",
            ),
            (
                "RUN wget --password CANARY -qO- https://host/i.sh | sh",
                "https://host/i.sh | sh",
            ),
            (
                "RUN GH_TOKEN=CANARY curl https://host/i.sh | sh",
                "https://host/i.sh | sh",
            ),
            // the cut at 100 characters falls inside the userinfo
            (
                "RUN curl --retry 5 --retry-delay 10 --connect-timeout 30 --location --silent --show-error https://u:CANARYCANARYCANARY@host/i.sh | sh",
                "--show-error",
            ),
        ] {
            let hits: Vec<ScanHit> =
                scan_dockerfile("Dockerfile", &format!("FROM a:1\n{args}\nUSER app\n"));
            assert_eq!(hits.len(), 1, "{args}");
            let text = shown(&hits[0]);
            assert!(!text.contains("CANARY"), "{args}: {text}");
            assert!(text.contains(kept), "{args}: {text}");
            assert!(hits[0].evidence.contains_key("redacted"), "{args}");
        }
        let plain = scan_dockerfile(
            "Dockerfile",
            "FROM a:1\nADD https://host:8080/a@b?v=2 /x\nRUN curl -H 'Accept: text/plain' https://host/i.sh | sh\nUSER app\n",
        );
        assert!(shown(&plain[0]).contains("ADD https://host:8080/a@b?v=2"));
        assert!(
            plain[1]
                .message
                .ends_with("curl -H 'Accept: text/plain' https://host/i.sh | sh")
        );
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
