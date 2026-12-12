import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { parse } from "yaml";
import { z } from "zod";
import { DECORATOR_LANGUAGES, LANGUAGES } from "../lang/registry.ts";
import { DEPENDENCY_TYPES, EFFECT_KINDS, ENTRY_POINT_KINDS } from "../model.ts";

export const RULES_FILE = ".skim-rules.yaml";

const regex = z.string().refine((s) => {
  try {
    new RegExp(s);
    return true;
  } catch {
    return false;
  }
}, "invalid regular expression");

/** A regex of a pattern rule's where clause; a leading (?i) makes it case-insensitive. */
export function whereRegex(s: string): RegExp {
  return s.startsWith("(?i)") ? new RegExp(s.slice(4), "i") : new RegExp(s);
}
const caseRegex = z.string().refine((s) => {
  try {
    whereRegex(s);
    return true;
  } catch {
    return false;
  }
}, "invalid regular expression");

const severity = z.enum(["error", "warning", "note"]);

const ruleName = z.string().regex(/^[\w.-]+$/, "use letters, digits, '.', '_' or '-'");

/** Conditions on the importing file: path must match, pathNot must not. */
const fromCondition = z
  .object({ path: regex.optional(), pathNot: regex.optional() })
  .strict()
  .refine((f) => f.path !== undefined || f.pathNot !== undefined, "set from.path and/or from.pathNot");

/** A forbidden rule's from: the conditions above, or orphan: true (a TS/JS or Python file with no imports and no importers) with optional path and pathNot. */
const forbiddenFrom = z
  .object({ path: regex.optional(), pathNot: regex.optional(), orphan: z.literal(true).optional() })
  .strict()
  .refine((f) => f.path !== undefined || f.pathNot !== undefined || f.orphan !== undefined, "set from.path, from.pathNot and/or from.orphan");

const dependencyType = z.enum(DEPENDENCY_TYPES, {
  error: (issue) => `unknown dependency type ${JSON.stringify(issue.input)}; use one of ${DEPENDENCY_TYPES.join(", ")}`,
});
const dependencyTypes = z.array(dependencyType).min(1);

/**
 * Conditions on an import target. path and pathNot test project files ($1..$9 stand for from.path's groups); an
 * external package passes pathNot and never matches path. package matches the whole package name. dependencyTypes:
 * the import has one of these types; dependencyTypesNot: it has none of them. couldNotResolve: the import resolves
 * (false) or does not (true) to a project file or a package. moreThanOneDependencyType: the package is declared in
 * more (true) or at most one (false) of dependencies, devDependencies, optionalDependencies and peerDependencies.
 */
const targetShape = {
  path: regex.optional(),
  pathNot: regex.optional(),
  package: regex.optional(),
  dependencyTypes: dependencyTypes.optional(),
  dependencyTypesNot: dependencyTypes.optional(),
  couldNotResolve: z.boolean().optional(),
  moreThanOneDependencyType: z.boolean().optional(),
};
type TargetShape = { [K in keyof typeof targetShape]?: unknown } & { path?: string | undefined; package?: string | undefined };
const checkTarget = (t: TargetShape, ctx: z.RefinementCtx) => {
  if (t.path !== undefined && t.package !== undefined) ctx.addIssue({ code: "custom", message: "set at most one of to.path or to.package" });
  if (Object.values(t).every((v) => v === undefined)) ctx.addIssue({ code: "custom", message: "set at least one condition on to" });
};

/**
 * A forbidden import. With circular: true the import must also lie on an import cycle; via (viaNot) then requires
 * that the cycle passes (does not pass) through a module matching the regex.
 */
const forbiddenTarget = z
  .object({ ...targetShape, circular: z.literal(true).optional(), via: regex.optional(), viaNot: regex.optional() })
  .strict()
  .superRefine((t, ctx) => {
    checkTarget(t, ctx);
    if (t.circular && t.package !== undefined) ctx.addIssue({ code: "custom", path: ["package"], message: "a cycle runs through project files; drop to.package" });
    if (!t.circular && (t.via !== undefined || t.viaNot !== undefined)) ctx.addIssue({ code: "custom", path: ["via"], message: "via and viaNot need to.circular: true" });
  });

const forbidden = z
  .object({
    name: ruleName,
    severity: severity.default("error"),
    comment: z.string().optional(),
    from: forbiddenFrom,
    /** Required unless from.orphan, which takes no to: an orphan has no imports to match. */
    to: forbiddenTarget.optional(),
  })
  .strict()
  .superRefine((r, ctx) => {
    if (r.from.orphan && r.to !== undefined) ctx.addIssue({ code: "custom", path: ["to"], message: "an orphan has no imports; drop to" });
    if (!r.from.orphan && r.to === undefined) ctx.addIssue({ code: "custom", path: ["to"], message: "set to, or from.orphan: true" });
  });

/** When any allowed rule exists, every import must match one of them. */
const allowed = z.object({ from: fromCondition, to: z.object(targetShape).strict().superRefine(checkTarget) }).strict();

/**
 * No transitive import path from a file matching from to a file matching to; via (viaNot) restricts the rule to
 * paths that pass (do not pass) through a module matching the regex.
 */
const reachable = z
  .object({
    name: ruleName,
    severity: severity.default("error"),
    comment: z.string().optional(),
    from: fromCondition,
    to: z
      .object({ path: regex.optional(), pathNot: regex.optional(), via: regex.optional(), viaNot: regex.optional() })
      .strict()
      .refine((t) => t.path !== undefined || t.pathNot !== undefined, "set to.path and/or to.pathNot"),
    allowed: z.literal(false),
  })
  .strict();

/** A rule that is on by default with the given severity; null turns it off. */
const toggle = (fallback: z.infer<typeof severity>) => z.object({ severity: severity.default(fallback) }).strict().nullable().default({ severity: fallback });

/** A call classified as a side effect: member is the called name, module the package it resolves to through imports. */
const effectRule = z
  .object({
    language: z.enum(LANGUAGES),
    module: regex,
    member: regex,
    kind: z.enum(EFFECT_KINDS),
    operation: z.string().min(1),
    idempotent: z.boolean().default(false),
  })
  .strict();

/** A decorator/annotation on a function, or a registering call, that makes the function an entry point. */
const entryPointRule = z
  .object({
    language: z.enum(LANGUAGES),
    pattern: z.enum(["decorator", "call"]),
    name: regex,
    kind: z.enum(ENTRY_POINT_KINDS),
    retryable: z.boolean().default(false),
  })
  .strict()
  .refine((r) => r.pattern === "call" || DECORATOR_LANGUAGES.includes(r.language), {
    message: `decorator entry points are read for ${DECORATOR_LANGUAGES.join(", ")} only`,
    path: ["language"],
  });

/** A taint source, sink or sanitizer: a regex over the access chain or callee ("req\\.query\\..*", "subprocess\\.run"), and/or a call matcher. */
const matcherShape = {
  language: z.enum(LANGUAGES).optional(),
  pattern: regex.optional(),
  module: regex.optional(),
  member: regex.optional(),
};
const hasMatcher = (m: { pattern?: string | undefined; module?: string | undefined; member?: string | undefined }) => m.pattern !== undefined || m.module !== undefined || m.member !== undefined;
const MATCHER_HINT = "set pattern, or module and/or member";
const taintMatcher = z.object(matcherShape).strict().refine(hasMatcher, MATCHER_HINT);
/** arg: the positional argument (0-based) that must not be tainted; every argument when omitted. */
const taintSink = z
  .object({ ...matcherShape, arg: z.int().min(0).optional() })
  .strict()
  .refine(hasMatcher, MATCHER_HINT);

const taintRule = z
  .object({
    id: z.string().regex(/^[a-z0-9][a-z0-9-]*$/, "use lowercase letters, digits and '-'"),
    severity: severity.default("error"),
    title: z.string().min(1).optional(),
    sources: z.array(taintMatcher).default([]),
    sinks: z.array(taintSink).default([]),
    sanitizers: z.array(taintMatcher).default([]),
  })
  .strict();

const probability = z.number().min(0).max(1);

/** Languages a structural pattern can be written in: TS/JS through the compiler, the rest through tree-sitter. */
const PATTERN_LANGUAGES = ["typescript", "javascript", "python", "go", "java", "rust", "ruby", "php", "csharp", "cpp", "c", "bash", "kotlin", "swift", "scala", "dart", "elixir", "lua"] as const;

/** A code snippet, or a combination: any (one matches), all (every positive one matches the same code, no not matches it). */
export type PatternFormula = string | { any: PatternFormula[] } | { all: (PatternFormula | { not: PatternFormula })[] };
const formula: z.ZodType<PatternFormula> = z.lazy(() =>
  z.union([
    z.string().min(1),
    z.object({ any: z.array(formula).min(1) }).strict(),
    z.object({ all: z.array(z.union([formula, z.object({ not: formula }).strict()])).min(1) }).strict(),
  ]),
);
const metavar = z.string().regex(/^\$?[A-Z_][A-Z0-9_]*$/, "a metavariable such as X or $X");
const patternRuleObject = z
  .object({
    id: z.string().regex(/^[a-z0-9][a-z0-9-]*$/, "use lowercase letters, digits and '-'"),
    language: z.enum(PATTERN_LANGUAGES),
    severity: severity.default("warning"),
    /** $X in the message is replaced by the code bound to X. */
    message: z.string().min(1),
    pattern: z.string().min(1).optional(),
    any: z.array(formula).min(1).optional(),
    all: z.array(z.union([formula, z.object({ not: formula }).strict()])).min(1).optional(),
    /** The match must lie inside code matching this formula (its bindings join the match's). */
    inside: formula.optional(),
    /** The match must not lie inside code matching this formula. */
    notInside: formula.optional(),
    /** Constraints on bound metavariables: regex over the bound code, type over its inferred type. */
    where: z
      .record(metavar, z.object({ regex: caseRegex.optional(), type: caseRegex.optional() }).strict().refine((w) => w.regex !== undefined || w.type !== undefined, "set regex and/or type"))
      .default({}),
    /** Metavariables whose code is shown redacted in messages and evidence (secrets). */
    redact: z.array(metavar).default([]),
    confidence: probability.default(1),
  })
  .strict();
const onePattern = (r: { pattern?: unknown; any?: unknown; all?: unknown }) => [r.pattern, r.any, r.all].filter((x) => x !== undefined).length === 1;
const ONE_PATTERN = "set exactly one of pattern, any or all";
const patternRule = patternRuleObject.refine(onePattern, ONE_PATTERN);
/** The built-in pack's rules: ids under builtin/. */
export const builtinPatternRule = patternRuleObject.extend({ id: z.string().regex(/^builtin\/[a-z0-9-]+$/) }).refine(onePattern, ONE_PATTERN);
export type PatternRule = z.infer<typeof patternRule>;

/** Opt-in System One decision model (Jev /v1/systemone API); disabled by default, so skim stays static and offline. */
const decision = z
  .object({
    enabled: z.boolean().default(false),
    /** Server root, e.g. http://127.0.0.1:8017; the client appends /v1/systemone. */
    endpoint: z.url({ protocol: /^https?$/, error: "endpoint must be an http(s) URL" }).optional(),
    model: z.string().min(1).optional(),
    confirmAbove: probability.default(0.7),
    rejectBelow: probability.default(0.3),
    concurrency: z.int().min(1).default(4),
    timeoutMs: z.int().min(1).default(30_000),
  })
  .strict()
  .superRefine((d, ctx) => {
    if (!d.enabled) return;
    if (d.endpoint === undefined) ctx.addIssue({ code: "custom", path: ["endpoint"], message: "required when decision.enabled is true" });
    if (d.model === undefined) ctx.addIssue({ code: "custom", path: ["model"], message: "required when decision.enabled is true" });
    if (d.rejectBelow >= d.confirmAbove) {
      ctx.addIssue({ code: "custom", path: ["rejectBelow"], message: `must be below confirmAbove (${d.rejectBelow} >= ${d.confirmAbove})` });
    }
  })
  .transform((d): DecisionConfig =>
    d.enabled
      ? { ...d, enabled: true, endpoint: d.endpoint!, model: d.model! }
      : { enabled: false },
  );

export type EnabledDecisionConfig = {
  enabled: true;
  endpoint: string;
  model: string;
  confirmAbove: number;
  rejectBelow: number;
  concurrency: number;
  timeoutMs: number;
};

type DecisionConfig = { enabled: false } | EnabledDecisionConfig;

/**
 * Opt-in language servers for exact call targets where the scope resolver is unsure. A server runs locally
 * (stdio); without a command the default for the language is used (see DEFAULT_SERVERS in src/lsp/backend.ts).
 */
const lspServer = z.object({ command: z.array(z.string().min(1)).min(1) }).strict();
const lsp = z
  .object({
    enabled: z.boolean().default(false),
    servers: z
      .object({ python: lspServer.optional(), go: lspServer.optional(), java: lspServer.optional(), rust: lspServer.optional(), csharp: lspServer.optional() })
      .strict()
      .default({}),
    timeoutMs: z.int().min(1).default(10_000),
    concurrency: z.int().min(1).default(4),
  })
  .strict();
export type LspConfig = z.infer<typeof lsp>;

const RulesConfigSchema = z
  .object({
    /** Regexes over logical paths; matching files are neither indexed nor scanned. */
    exclude: z.array(regex).default([]),
    forbidden: z.array(forbidden).default([]),
    noCircular: z.object({ severity: severity.default("warning") }).strict().nullable().default({ severity: "warning" }),
    /** Ordered top to bottom: a file in a lower layer must not import a file in a higher one. */
    layers: z.array(z.object({ name: z.string(), path: regex }).strict()).default([]),
    layerSeverity: severity.default("error"),
    /** Logical paths of test code: dev-in-prod ignores them, they are entry files for the unused rules. */
    testFiles: regex.default("(^|/)(test|tests|__tests__|spec)/|\\.(test|spec)\\.[cm]?[jt]sx?$|(^|/)(test_[^/]*|[^/]*_test|conftest)\\.py$"),
    /** Callee texts (want, window.require) whose string argument is imported like require's, with dependency type exotic-require. */
    exoticRequireStrings: z.array(z.string().min(1)).default([]),
    /** Extra entry files for the unused rules, on top of package.json entries, entry points, tests and the default names. */
    entries: z.array(regex).default([]),
    /** TS/JS exports no other file references (types and re-exports count as uses); Go exports no other package uses; public Python functions and classes no other file uses. */
    unusedExport: toggle("warning"),
    /** TS/JS and Python files no entry file reaches through imports. */
    unusedFile: toggle("warning"),
    /** package.json dependencies no file imports and no script runs. */
    unusedDependency: toggle("warning"),
    /** Class members (methods, properties, fields) nothing references: TS/JS, and Java, C#, Kotlin and Python where every use is resolved. */
    unusedClassMember: toggle("warning"),
    /** TS enum members nothing references. */
    unusedEnumMember: toggle("warning"),
    allowed: z.array(allowed).default([]),
    allowedSeverity: severity.default("warning"),
    reachable: z.array(reachable).default([]),
    /** Imports of packages whose installed package.json is marked deprecated. */
    deprecated: toggle("warning"),
    /** Imports of packages missing from the nearest package.json (dependencies, devDependencies, peer or optional). */
    undeclared: toggle("error"),
    /** Non-test code importing a package declared only in devDependencies. */
    devInProd: toggle("error"),
    /** Installed packages with neither bundled types nor @types/<pkg>: calls and effects through them may be missed. */
    typesMissing: toggle("note"),
    idempotency: z
      .object({
        enabled: z.boolean().default(true),
        severity: severity.default("error"),
        extraGuards: z.array(regex).default([]),
      })
      .strict()
      .default({ enabled: true, severity: "error", extraGuards: [] }),
    decision: decision.prefault({}),
    lsp: lsp.prefault({}),
    /** Extra side-effect and entry-point patterns, applied before the built-in catalog by the same matcher. */
    effects: z.array(effectRule).default([]),
    /** Source-to-sink rules on top of the built-in catalog; a built-in id adds sources, sinks and sanitizers to that rule. */
    taint: z.array(taintRule).default([]),
    taintEnabled: z.boolean().default(true),
    /** Secret scanner over every discovered text file; allow: regexes over secret values to ignore (documented test keys). */
    secrets: z
      .object({ enabled: z.boolean().default(true), severity: severity.default("error"), allow: z.array(regex).default([]) })
      .strict()
      .prefault({}),
    /** Dockerfile, docker-compose, Kubernetes and Terraform checks. */
    iac: z.object({ enabled: z.boolean().default(true) }).strict().prefault({}),
    entryPoints: z.array(entryPointRule).default([]),
    /** Structural pattern rules (findings pattern:<id>), matched against parsed code. */
    patterns: z
      .array(patternRule)
      .default([])
      .refine((rs) => new Set(rs.map((r) => `${r.id}\0${r.language}`)).size === rs.length, "pattern rule ids must be unique per language"),
    /** The built-in pattern pack (pattern:builtin/...): hard-coded JWT secrets, disabled TLS checks, weak password hashes, ... */
    builtinPatterns: z.boolean().default(true),
    /** Cross-service rules over linked services (see skim.workspace.yaml services). */
    sharedDatabase: toggle("warning"),
    unownedService: toggle("warning"),
    deprecatedApi: toggle("warning"),
    unmatchedRoute: toggle("error"),
    orphanTopic: toggle("note"),
  })
  .strict();

export type RulesConfig = z.infer<typeof RulesConfigSchema>;

/** Loads <root>/.skim-rules.yaml; without the file, the defaults apply (cycles and idempotency checks only). */
export function loadRulesConfig(root: string): RulesConfig {
  const path = join(root, RULES_FILE);
  const raw = existsSync(path) ? parse(readFileSync(path, "utf8")) : {};
  const result = RulesConfigSchema.safeParse(raw ?? {});
  if (!result.success) {
    const issues = result.error.issues.map((i) => `  ${i.path.join(".") || "(root)"}: ${i.message}`).join("\n");
    throw new Error(`invalid ${RULES_FILE}:\n${issues}`);
  }
  return result.data;
}
