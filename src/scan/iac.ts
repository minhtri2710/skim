import { isMap, isScalar, isSeq, LineCounter, parseAllDocuments, type Node as YamlNode, type YAMLMap } from "yaml";
import type { Severity } from "../model.ts";
import { basename, redact, type ScanHit } from "./scan.ts";

export const TERRAFORM_CAVEAT = "Terraform checks are line and block heuristics, not an HCL evaluation: variables, modules and computed values are not resolved";

interface IacRule {
  severity: Severity;
  title: string;
}

/** Every IaC check is its own rule id, so each can be filtered and baselined separately. */
export const IAC_RULES: Record<string, IacRule> = {
  "docker-user-root": { severity: "warning", title: "container runs as root (no USER, or USER root, in the final stage)" },
  "docker-latest": { severity: "warning", title: "base image is untagged or :latest, so builds are not reproducible" },
  "docker-add-url": { severity: "warning", title: "ADD downloads a URL without checksum verification; use curl with a checksum or COPY" },
  "docker-curl-pipe-sh": { severity: "warning", title: "a downloaded script is piped into a shell" },
  "docker-env-secret": { severity: "error", title: "a credential is baked into the image with ENV" },
  "compose-privileged": { severity: "error", title: "service runs privileged" },
  "compose-host-network": { severity: "warning", title: "service shares the host network namespace" },
  "compose-docker-sock": { severity: "error", title: "the Docker socket is mounted, which grants root on the host" },
  "k8s-privileged": { severity: "error", title: "container runs privileged" },
  "k8s-privilege-escalation": { severity: "warning", title: "allowPrivilegeEscalation is not set to false" },
  "k8s-run-as-non-root": { severity: "warning", title: "runAsNonRoot is not set on the pod or the container" },
  "k8s-host-path": { severity: "error", title: "a hostPath volume exposes the node filesystem" },
  "k8s-resource-limits": { severity: "warning", title: "container has no CPU and memory limits" },
  "k8s-latest-image": { severity: "warning", title: "image is untagged or :latest" },
  "tf-public-s3": { severity: "error", title: "S3 bucket ACL or public access block allows public access" },
  "tf-open-admin-port": { severity: "error", title: "ingress from 0.0.0.0/0 to SSH (22) or RDP (3389)" },
  "tf-unencrypted-storage": { severity: "error", title: "storage encryption is turned off" },
  "tf-iam-wildcard": { severity: "error", title: "IAM policy allows every action on every resource" },
};

function hit(rule: string, file: string, line: number, detail: string, extra: Record<string, unknown> = {}): ScanHit {
  const r = IAC_RULES[rule]!;
  const terraform = rule.startsWith("tf-");
  return {
    ruleId: `iac:${rule}`,
    severity: r.severity,
    file,
    line,
    col: 1,
    message: `${r.title}: ${detail}${terraform ? " (heuristic)" : ""}`,
    evidence: { check: rule, detail, ...extra },
    confidence: terraform ? 0.7 : 1,
    ...(terraform ? { detail: TERRAFORM_CAVEAT } : {}),
  };
}

/** "latest" or "" (untagged) for an image reference without a digest; null when it is pinned. */
function floatingTag(image: string): string | null {
  if (image.includes("@sha256:") || image.includes("${") || image.includes("$")) return null;
  const last = image.slice(image.lastIndexOf("/") + 1);
  const i = last.indexOf(":");
  if (i < 0) return "";
  return last.slice(i + 1) === "latest" ? "latest" : null;
}

const SECRET_NAME = /(password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)/i;

// ---------------------------------------------------------------- Dockerfile

export function isDockerfile(file: string): boolean {
  const name = basename(file);
  return /^(Dockerfile|Containerfile)(\..+)?$/.test(name) || name.endsWith(".dockerfile");
}

/** Instructions with continuation lines joined, each with its first line. */
function instructions(text: string): { line: number; op: string; args: string }[] {
  const out: { line: number; op: string; args: string }[] = [];
  let cur: { line: number; text: string } | null = null;
  text.split(/\r?\n/).forEach((raw, i) => {
    const t = raw.trim();
    if (cur === null && (t === "" || t.startsWith("#"))) return;
    if (cur !== null && t.startsWith("#")) return;
    const piece = t.endsWith("\\") ? t.slice(0, -1) : t;
    cur = cur === null ? { line: i + 1, text: piece } : { line: cur.line, text: `${cur.text} ${piece}` };
    if (!t.endsWith("\\")) {
      const m = /^(\w+)\s*(.*)$/s.exec(cur.text);
      if (m) out.push({ line: cur.line, op: m[1]!.toUpperCase(), args: m[2]!.trim() });
      cur = null;
    }
  });
  return out;
}

export function scanDockerfile(file: string, text: string): ScanHit[] {
  const out: ScanHit[] = [];
  const stages = new Set<string>();
  let lastFrom = 0;
  let user: { line: number; name: string } | null = null;
  for (const ins of instructions(text)) {
    if (ins.op === "FROM") {
      const words = ins.args.split(/\s+/).filter((w) => !w.startsWith("--"));
      const image = words[0] ?? "";
      if (words[1]?.toLowerCase() === "as" && words[2]) stages.add(words[2].toLowerCase());
      lastFrom = ins.line;
      user = null;
      if (image !== "scratch" && !stages.has(image.toLowerCase())) {
        const tag = floatingTag(image);
        if (tag !== null) out.push(hit("docker-latest", file, ins.line, `FROM ${image}`, { image }));
      }
    } else if (ins.op === "USER") {
      user = { line: ins.line, name: ins.args.split(/[\s:]/)[0] ?? "" };
    } else if (ins.op === "ADD") {
      const url = ins.args.split(/\s+/).find((w) => /^https?:\/\//.test(w));
      if (url) out.push(hit("docker-add-url", file, ins.line, `ADD ${url}`, { url }));
    } else if (ins.op === "RUN") {
      if (/\b(curl|wget)\b[^|;&]*\|\s*(sudo\s+)?(ba|z|da)?sh\b/.test(ins.args)) out.push(hit("docker-curl-pipe-sh", file, ins.line, flatCmd(ins.args)));
    } else if (ins.op === "ENV") {
      for (const [key, value] of envPairs(ins.args)) {
        if (SECRET_NAME.test(key) && value !== "" && !value.startsWith("$")) {
          out.push(hit("docker-env-secret", file, ins.line, `ENV ${key}=${redact(value)}`, { key, redacted: redact(value), length: value.length }));
        }
      }
    }
  }
  if (lastFrom > 0 && (user === null || user.name === "root" || user.name === "0")) {
    out.push(hit("docker-user-root", file, user?.line ?? lastFrom, user === null ? "the final stage sets no USER" : `USER ${user.name}`));
  }
  return out;
}

function flatCmd(s: string): string {
  const t = s.replace(/\s+/g, " ");
  return t.length > 100 ? `${t.slice(0, 97)}...` : t;
}

function unquote(s: string): string {
  return s.replace(/^(["'])(.*)\1$/, "$2");
}

/** ENV key=value pairs, or the legacy "ENV key value" form. */
function envPairs(args: string): [string, string][] {
  if (!/^[\w.-]+=/.test(args)) {
    const m = /^([\w.-]+)\s+(.*)$/.exec(args);
    return m ? [[m[1]!, unquote(m[2]!.trim())]] : [];
  }
  return [...args.matchAll(/([\w.-]+)=("[^"]*"|'[^']*'|\S*)/g)].map((m) => [m[1]!, unquote(m[2]!)]);
}

// ---------------------------------------------------------------- YAML: docker-compose and Kubernetes

export function isComposeFile(file: string): boolean {
  return /^(docker-)?compose([.-][\w.-]+)?\.ya?ml$/.test(basename(file));
}

function get(node: unknown, key: string): YamlNode | undefined {
  return isMap(node) ? ((node as YAMLMap).get(key, true) as YamlNode | undefined) : undefined;
}

function scalar(node: unknown): unknown {
  return isScalar(node) ? node.value : undefined;
}

function items(node: unknown): YamlNode[] {
  return isSeq(node) ? (node.items as YamlNode[]) : [];
}

function entries(node: unknown): [string, YamlNode][] {
  return isMap(node) ? node.items.map((p) => [String(scalar(p.key) ?? ""), p.value as YamlNode]) : [];
}

class Lines {
  private readonly counter = new LineCounter();
  readonly docs;
  constructor(text: string) {
    this.docs = parseAllDocuments(text, { lineCounter: this.counter, uniqueKeys: false });
  }
  of(node: YamlNode | undefined | null, fallback: number): number {
    const at = node?.range?.[0];
    return at === undefined ? fallback : this.counter.linePos(at).line;
  }
}

export function scanCompose(file: string, text: string): ScanHit[] {
  const out: ScanHit[] = [];
  const y = new Lines(text);
  for (const doc of Array.isArray(y.docs) ? y.docs : [y.docs]) {
    if (doc.errors.length > 0) continue;
    for (const [name, svc] of entries(get(doc.contents, "services"))) {
      const at = (n: YamlNode | undefined) => y.of(n, y.of(svc, 1));
      const privileged = get(svc, "privileged");
      if (scalar(privileged) === true) out.push(hit("compose-privileged", file, at(privileged), `service ${name}`, { service: name }));
      const network = get(svc, "network_mode");
      if (scalar(network) === "host") out.push(hit("compose-host-network", file, at(network), `service ${name}`, { service: name }));
      for (const v of items(get(svc, "volumes"))) {
        const source = isMap(v) ? String(scalar(get(v, "source")) ?? "") : String(scalar(v) ?? "").split(":")[0]!;
        if (/\/docker\.sock$/.test(source)) out.push(hit("compose-docker-sock", file, at(v), `service ${name} mounts ${source}`, { service: name }));
      }
    }
  }
  return out;
}

const WORKLOADS = new Set(["Pod", "Deployment", "StatefulSet", "DaemonSet", "ReplicaSet", "ReplicationController", "Job", "CronJob"]);

function podSpec(doc: unknown, kind: string): YamlNode | undefined {
  const spec = get(doc, "spec");
  if (kind === "Pod") return spec;
  if (kind === "CronJob") return get(get(get(get(spec, "jobTemplate"), "spec"), "template"), "spec");
  return get(get(spec, "template"), "spec");
}

export function scanKubernetes(file: string, text: string): ScanHit[] {
  const out: ScanHit[] = [];
  const y = new Lines(text);
  for (const doc of Array.isArray(y.docs) ? y.docs : [y.docs]) {
    if (doc.errors.length > 0) continue;
    const root = doc.contents;
    const kind = String(scalar(get(root, "kind")) ?? "");
    if (scalar(get(root, "apiVersion")) === undefined || !WORKLOADS.has(kind)) continue;
    const name = String(scalar(get(get(root, "metadata"), "name")) ?? "?");
    const spec = podSpec(root, kind);
    if (!spec) continue;
    const specLine = y.of(spec, 1);
    const podNonRoot = scalar(get(get(spec, "securityContext"), "runAsNonRoot")) === true;
    for (const v of items(get(spec, "volumes"))) {
      const hp = get(v, "hostPath");
      if (hp) out.push(hit("k8s-host-path", file, y.of(hp, specLine), `${kind} ${name} volume ${String(scalar(get(v, "name")) ?? "?")} mounts ${String(scalar(get(hp, "path")) ?? "?")}`, { workload: name }));
    }
    for (const c of [...items(get(spec, "containers")), ...items(get(spec, "initContainers"))]) {
      const cname = String(scalar(get(c, "name")) ?? "?");
      const where = `${kind} ${name} container ${cname}`;
      const cLine = y.of(c, specLine);
      const sc = get(c, "securityContext");
      const priv = get(sc, "privileged");
      if (scalar(priv) === true) out.push(hit("k8s-privileged", file, y.of(priv, cLine), where, { workload: name, container: cname }));
      const esc = get(sc, "allowPrivilegeEscalation");
      if (scalar(esc) !== false) out.push(hit("k8s-privilege-escalation", file, y.of(esc, cLine), where, { workload: name, container: cname }));
      if (!podNonRoot && scalar(get(sc, "runAsNonRoot")) !== true) out.push(hit("k8s-run-as-non-root", file, cLine, where, { workload: name, container: cname }));
      const limits = get(get(c, "resources"), "limits");
      if (get(limits, "cpu") === undefined || get(limits, "memory") === undefined) out.push(hit("k8s-resource-limits", file, cLine, where, { workload: name, container: cname }));
      const image = get(c, "image");
      const ref = String(scalar(image) ?? "");
      if (ref !== "" && floatingTag(ref) !== null) out.push(hit("k8s-latest-image", file, y.of(image, cLine), `${where} uses ${ref}`, { workload: name, container: cname, image: ref }));
    }
  }
  return out;
}

// ---------------------------------------------------------------- Terraform

interface Block {
  /** Header words, e.g. ["resource", "aws_s3_bucket", "logs"] or ["ingress"]. */
  head: string[];
  start: number;
  /** Lines of the block, with 1-based numbers. */
  lines: { n: number; text: string }[];
}

/** Top-level and nested blocks found by brace counting (strings and comments are stripped first). */
function blocks(text: string): Block[] {
  const all: Block[] = [];
  const stack: Block[] = [];
  text.split(/\r?\n/).forEach((raw, i) => {
    const n = i + 1;
    const code = raw.replace(/"(?:[^"\\]|\\.)*"/g, '""').replace(/(#|\/\/).*$/, "");
    for (const b of stack) b.lines.push({ n, text: raw });
    const open = /^\s*([\w-]+(?:\s+"[^"]*")*)\s*\{\s*$/.exec(raw.replace(/(#|\/\/).*$/, ""));
    let depth = 0;
    for (const ch of code) depth += ch === "{" ? 1 : ch === "}" ? -1 : 0;
    if (open && depth === 1) {
      const head = [...open[1]!.matchAll(/"([^"]*)"|([\w-]+)/g)].map((m) => m[1] ?? m[2]!);
      const b: Block = { head, start: n, lines: [{ n, text: raw }] };
      all.push(b);
      stack.push(b);
      return;
    }
    for (; depth < 0 && stack.length > 0; depth++) stack.pop();
  });
  return all;
}

function attr(b: Block, name: string): { n: number; value: string } | undefined {
  const re = new RegExp(`^\\s*${name}\\s*=\\s*(.+?)\\s*$`);
  for (const l of b.lines) {
    const m = re.exec(l.text);
    if (m) return { n: l.n, value: m[1]!.replace(/^"(.*)"$/, "$1") };
  }
  return undefined;
}

const OPEN_CIDR = /"0\.0\.0\.0\/0"|"::\/0"/;

function coversAdminPort(b: Block): number | null {
  const from = Number(attr(b, "from_port")?.value ?? NaN);
  const to = Number(attr(b, "to_port")?.value ?? NaN);
  const protocol = attr(b, "(?:ip_)?protocol")?.value;
  if (protocol === "-1" || protocol === "all") return 0;
  for (const port of [22, 3389]) if (from <= port && port <= to) return port;
  return null;
}

export function scanTerraform(file: string, text: string): ScanHit[] {
  const out: ScanHit[] = [];
  for (const b of blocks(text)) {
    const label = b.head.join(" ");
    const acl = attr(b, "acl");
    if (b.head[0] === "resource" && acl && /^public-read(-write)?$/.test(acl.value)) out.push(hit("tf-public-s3", file, acl.n, `${label} acl = ${acl.value}`));
    if (b.head[1] === "aws_s3_bucket_public_access_block") {
      for (const flag of ["block_public_acls", "block_public_policy", "ignore_public_acls", "restrict_public_buckets"]) {
        const a = attr(b, flag);
        if (a?.value === "false") out.push(hit("tf-public-s3", file, a.n, `${label} ${flag} = false`));
      }
    }
    const ingress = b.head[0] === "ingress" || /security_group_rule$|ingress_rule$/.test(b.head[1] ?? "");
    const typeOk = b.head[1] !== "aws_security_group_rule" || attr(b, "type")?.value === "ingress";
    if (ingress && typeOk) {
      const open = b.lines.find((l) => /cidr/.test(l.text) && OPEN_CIDR.test(l.text));
      const port = open ? coversAdminPort(b) : null;
      if (open && port !== null) out.push(hit("tf-open-admin-port", file, open.n, `${label} allows ${port === 0 ? "all ports" : `port ${port}`} from the internet`));
    }
    if (b.head[0] === "resource" || b.head[0] === "data") {
      for (const l of b.lines) {
        const m = /^\s*(encrypted|storage_encrypted|encryption_enabled|enable_encryption|at_rest_encryption_enabled|encrypt_at_rest)\s*=\s*false\b/.exec(l.text);
        if (m) out.push(hit("tf-unencrypted-storage", file, l.n, `${label} ${m[1]} = false`));
      }
      const action = b.lines.find((l) => /["']?actions?["']?\s*[=:]\s*\[?\s*"\*(:\*)?"\s*\]?/i.test(l.text));
      const resource = b.lines.find((l) => /["']?resources?["']?\s*[=:]\s*\[?\s*"\*"\s*\]?/i.test(l.text));
      if (action && resource) out.push(hit("tf-iam-wildcard", file, action.n, `${label} grants "*" on "*"`));
    }
  }
  return out;
}

/** True for YAML files that may hold Kubernetes manifests (checked per document by apiVersion and kind). */
export function isYaml(file: string): boolean {
  return /\.ya?ml$/.test(file);
}
