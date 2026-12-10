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
  "shared-database": {
    title: "Table written by several services",
    description: "Two or more services write the same table or collection, so neither owns its schema and a change in one can break the other.",
  },
  "unowned-service": {
    title: "Service without an owner",
    description: "The repository has a CODEOWNERS file but no entry covers any file of this service and its catalog-info.yaml names no owner, so changes to it are not routed to a reviewer.",
  },
  "deprecated-api": {
    title: "Call to a deprecated API",
    description: "An outbound HTTP call matches a route that the provider's OpenAPI document marks deprecated.",
  },
  "unmatched-route-call": {
    title: "Call to a route no service serves",
    description: "An outbound HTTP call to a known service matches none of the routes that service serves in code or declares in OpenAPI.",
  },
  "orphan-topic": {
    title: "Topic without a producer or consumer",
    description: "A queue topic is published but never consumed in the workspace, or consumed but never published; another system may be on the other end.",
  },
  unused: {
    title: "Unused code or dependency",
    description:
      "unused:file: a source file no entry file reaches through imports. unused:export: an export no other file uses (types and re-exports count). unused:dependency: a package.json dependency no file imports, no script runs and no config names.",
  },
  pattern: {
    title: "Structural pattern match",
    description:
      "Code matches a structural pattern: a rule of the built-in pack (hard-coded JWT keys, disabled TLS verification, weak password hashes, predictable tokens, SQL built from strings, shell=True) or a pattern in .skim-rules.yaml.",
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
