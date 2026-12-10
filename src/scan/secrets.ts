import type { Severity } from "../model.ts";
import { basename, entropy, redact, type ScanHit } from "./scan.ts";

interface SecretPattern {
  id: string;
  name: string;
  re: RegExp;
  /** Capture group holding the secret; 0 for the whole match. */
  group: number;
  confidence: number;
}

/** Provider formats; each regex is global so every match on a line is found. */
const PATTERNS: readonly SecretPattern[] = [
  { id: "aws-access-key", name: "AWS access key id", re: /\b((?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16})\b/g, group: 1, confidence: 1 },
  { id: "github-token", name: "GitHub token", re: /\b(gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{82})\b/g, group: 1, confidence: 1 },
  { id: "gitlab-token", name: "GitLab token", re: /\b(glpat-[A-Za-z0-9_-]{20})\b/g, group: 1, confidence: 1 },
  { id: "slack-token", name: "Slack token or webhook", re: /\b(xox[abprs]-[A-Za-z0-9-]{10,}|https:\/\/hooks\.slack\.com\/services\/T[A-Z0-9]+\/B[A-Z0-9]+\/[A-Za-z0-9]{16,})/g, group: 1, confidence: 1 },
  { id: "stripe-key", name: "Stripe secret key", re: /\b((?:sk|rk)_(?:live|test)_[0-9a-zA-Z]{24,})\b/g, group: 1, confidence: 1 },
  { id: "openai-key", name: "OpenAI API key", re: /\b(sk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,}T3BlbkFJ[A-Za-z0-9_-]{20,})\b/g, group: 1, confidence: 1 },
  { id: "google-api-key", name: "Google API key", re: /\b(AIza[0-9A-Za-z_-]{35})(?![0-9A-Za-z_-])/g, group: 1, confidence: 1 },
  { id: "private-key", name: "private key block", re: /(-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY(?: BLOCK)?-----)/g, group: 1, confidence: 1 },
  { id: "jwt", name: "JSON Web Token", re: /\b(eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})/g, group: 1, confidence: 0.9 },
];

const SECRET_KEY = "[\\w.-]*(?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|client[_-]?secret|auth)[\\w.-]*";
/** key = "value" or key: 'value' in code and config. */
const GENERIC_QUOTED = new RegExp(`["']?(${SECRET_KEY})["']?\\s*(?::=|=>|[:=])\\s*(["'\`])([^"'\`\\s]{16,})\\2`, "gi");
/** KEY=value in env, properties and ini files, where values are unquoted. */
const GENERIC_BARE = new RegExp(`^\\s*(?:export\\s+)?(${SECRET_KEY})\\s*[:=]\\s*["']?([^"'\\s#]{16,})`, "gi");

const MIN_ENTROPY = 3.5;
/** Code and markup characters that credentials do not contain: such values are expressions, patterns or templates. */
const NOT_A_CREDENTIAL = /[()[\]{}\\|<>;,\s]|^\$|^%\(/;
/** A URL without a password in it (an endpoint, not a credential). */
const PLAIN_URL = /^[a-z][a-z0-9+.-]*:\/\/(?![^/@\s]*:[^/@\s]*@)/i;
const EMAIL = /^[^@\s]+@[\w-]+(\.[\w-]+)+$/;
/** A relative file path with an extension ("playwright/.auth/user.json"); base64 and hex credentials end without one. */
const FILE_PATH = /^(?:\.{1,2}\/)?(?:[\w@.-]+\/)+[\w@-][\w@.-]*\.[A-Za-z][A-Za-z0-9]{0,5}$/;
/** Digit-free words: snake, kebab or dotted words, CamelCase or camelCase names (env var names, DI tokens, placeholders). */
const WORDS = /^(?:[A-Za-z]+(?:[_.-][A-Za-z]+)+|[A-Z]?[a-z]+(?:[A-Z][a-z]*)+)$/;

/** Values a credential-named key holds that are not credentials: endpoints, addresses, file paths and identifier words. */
function notACredential(value: string): boolean {
  return NOT_A_CREDENTIAL.test(value) || PLAIN_URL.test(value) || EMAIL.test(value) || FILE_PATH.test(value) || WORDS.test(value);
}
const ENV_LIKE = /^\.env(\..+)?$|\.(properties|ini|cfg|conf)$/;
/** Env files meant for committing: templates without real values. */
const ENV_TEMPLATE = /\.(example|sample|template|dist|defaults)$/;

export function isEnvFile(file: string): boolean {
  const name = basename(file);
  return /^\.env(\..+)?$/.test(name) && !ENV_TEMPLATE.test(name);
}

interface SecretOptions {
  severity: Severity;
  allow: readonly RegExp[];
}

function hit(file: string, line: number, col: number, id: string, name: string, value: string, opts: SecretOptions, confidence: number, extra: Record<string, unknown> = {}): ScanHit {
  const shown = redact(value);
  return {
    ruleId: `secrets:${id}`,
    severity: opts.severity,
    file,
    line,
    col,
    message: `${name} ${shown} in ${file}:${line}; rotate it and load it from the environment or a secret store`,
    evidence: { kind: name, redacted: shown, length: value.length, ...extra },
    confidence,
  };
}

/** Secret findings in one text file; values matching an allow regex (known test values) are skipped. */
export function scanSecrets(file: string, text: string, opts: SecretOptions): ScanHit[] {
  const out: ScanHit[] = [];
  const envLike = ENV_LIKE.test(basename(file));
  const allowed = (v: string) => opts.allow.some((re) => re.test(v));
  text.split(/\r?\n/).forEach((lineText, i) => {
    const line = i + 1;
    const taken: [number, number][] = [];
    for (const p of PATTERNS) {
      for (const m of lineText.matchAll(p.re)) {
        const value = m[p.group]!;
        const start = m.index! + m[0].indexOf(value);
        if (allowed(value)) continue;
        taken.push([start, start + value.length]);
        out.push(hit(file, line, start + 1, p.id, p.name, value, opts, p.confidence));
      }
    }
    const generic = envLike ? [GENERIC_QUOTED, GENERIC_BARE] : [GENERIC_QUOTED];
    for (const re of generic) {
      for (const m of lineText.matchAll(re)) {
        const value = re === GENERIC_QUOTED ? m[3]! : m[2]!;
        const start = m.index! + m[0].lastIndexOf(value);
        if (taken.some(([a, b]) => start < b && a < start + value.length)) continue;
        if (allowed(value) || entropy(value) < MIN_ENTROPY || notACredential(value)) continue;
        taken.push([start, start + value.length]);
        out.push(hit(file, line, start + 1, "generic", `hard-coded credential in ${m[1]}`, value, opts, 0.7, { key: m[1], entropy: Number(entropy(value).toFixed(2)) }));
      }
    }
  });
  return out;
}

/** A committed env file is a secret leak even when its values are not recognized. */
export function envFileHit(file: string, severity: Severity): ScanHit {
  return {
    ruleId: "secrets:env-file",
    severity,
    file,
    line: 1,
    col: 1,
    message: `${file} is committed to git; env files hold credentials and belong in .gitignore (commit a .env.example instead)`,
    evidence: { kind: "env file committed to git" },
    confidence: 1,
  };
}
