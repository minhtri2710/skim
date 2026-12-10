import type { FindingFact, Severity } from "../model.ts";

export const RULES = {
  forbidden: {
    title: "Forbidden dependency",
    description: "A module imports a module or package that a forbidden rule in .skim-rules.yaml disallows.",
  },
  "no-circular": {
    title: "Circular import",
    description: "Modules import each other in a cycle, which couples them and makes load order fragile.",
  },
  layers: {
    title: "Layer violation",
    description: "A module in a lower layer imports a module in a higher layer (layers are ordered top to bottom).",
  },
  orphans: {
    title: "Orphan module",
    description: "A module that imports nothing and that no module imports: dead code, or an entry point the configuration does not name.",
  },
  allowed: {
    title: "Import outside the allowed list",
    description: "Allowed rules exist in .skim-rules.yaml and this import matches none of them.",
  },
  reachable: {
    title: "Forbidden transitive dependency",
    description: "A module reaches a module through a chain of imports that a reachable rule in .skim-rules.yaml disallows.",
  },
  deprecated: {
    title: "Deprecated package",
    description: "The installed package.json of an imported package carries a deprecated notice.",
  },
  undeclared: {
    title: "Undeclared dependency",
    description: "An imported package is missing from the nearest package.json, so installs from the manifest may not provide it.",
  },
  "dev-in-prod": {
    title: "Development dependency in production code",
    description: "Non-test code imports a package declared only in devDependencies, which production installs omit.",
  },
  types: {
    title: "Package without types",
    description:
      "An imported package has neither bundled type declarations nor a DefinitelyTyped @types package, so skim cannot resolve calls and side effects through it.",
  },
  taint: {
    title: "Untrusted input reaches a dangerous sink",
    description:
      "Request data (body, query, params, headers, cookies) flows without a sanitizer into a sink such as a raw SQL string, a shell command, eval, a file path, a redirect, an outbound URL, HTML or a deserializer.",
  },
  secrets: {
    title: "Hard-coded secret",
    description: "A credential (provider key, private key, token or password literal) is stored in the repository, where every clone and CI log can read it.",
  },
  iac: {
    title: "Insecure infrastructure configuration",
    description: "A Dockerfile, docker-compose, Kubernetes or Terraform setting weakens isolation, reproducibility or data protection.",
  },
  vuln: {
    title: "Vulnerable dependency",
    description: "A locked package version is affected by a known vulnerability in the OSV database; reachability says whether entry points reach code that imports it.",
  },
  idempotency: {
    title: "Retryable entry point performs a non-idempotent write without a guard",
    description:
      "Webhooks and queue consumers are delivered at least once, so a retry repeats every side effect. " +
      "A write that is not an upsert, not behind a dedupe check (a read feeding an early exit or condition), " +
      "and not keyed by an idempotency key runs twice on redelivery.",
  },
} as const;

type RuleFamily = keyof typeof RULES;

/** "forbidden:ui-not-to-db" -> "forbidden". */
export function ruleFamily(ruleId: string): RuleFamily {
  const family = ruleId.split(":")[0] as RuleFamily;
  if (!(family in RULES)) throw new Error(`unknown rule id ${ruleId}`);
  return family;
}

export const SEVERITY_ORDER: Record<Severity, number> = { error: 0, warning: 1, note: 2 };

/** True when no rule is given, or the finding's rule id or family equals it. */
export function matchesRule(f: FindingFact, rule: string | undefined): boolean {
  return rule === undefined || f.ruleId === rule || ruleFamily(f.ruleId) === rule;
}
