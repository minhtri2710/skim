import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { parse } from "yaml";
import { z } from "zod";
import { DECORATOR_LANGUAGES, LANGUAGES } from "../lang/registry.ts";
import { EFFECT_KINDS, ENTRY_POINT_KINDS } from "../model.ts";

export const RULES_FILE = ".skim-rules.yaml";

const regex = z.string().refine((s) => {
  try {
    new RegExp(s);
    return true;
  } catch {
    return false;
  }
}, "invalid regular expression");

const severity = z.enum(["error", "warning", "note"]);

const ruleName = z.string().regex(/^[\w.-]+$/, "use letters, digits, '.', '_' or '-'");

/** An import target: a project file path regex, or an external package name regex (matched against the whole name). */
const importTarget = z
  .object({ path: regex.optional(), package: regex.optional() })
  .strict()
  .refine((t) => (t.path === undefined) !== (t.package === undefined), "set exactly one of to.path or to.package");

const forbidden = z
  .object({
    name: ruleName,
    severity: severity.default("error"),
    comment: z.string().optional(),
    from: z.object({ path: regex }).strict(),
    to: importTarget,
  })
  .strict();

/** When any allowed rule exists, every import must match one of them. */
const allowed = z.object({ from: z.object({ path: regex }).strict(), to: importTarget }).strict();

/** No transitive import path from a file matching from.path to a file matching to.path. */
const reachable = z
  .object({
    name: ruleName,
    severity: severity.default("error"),
    comment: z.string().optional(),
    from: z.object({ path: regex }).strict(),
    to: z.object({ path: regex }).strict(),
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
    /** Logical paths of test code: dev-in-prod ignores them and orphans never reports them. */
    testFiles: regex.default("(^|/)(test|tests|__tests__|spec)/|\\.(test|spec)\\.[cm]?[jt]sx?$"),
    /** Modules with no importers and no imports; files matching entries and files with entry points are exempt. */
    orphans: z
      .object({
        severity: severity.default("warning"),
        entries: regex.default("(^|/)(index|main|cli|server|app)\\.[cm]?[jt]sx?$|\\.d\\.[cm]?ts$|(^|/)[^/]+\\.config\\.[cm]?[jt]s$"),
      })
      .strict()
      .nullable()
      .default(null),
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
