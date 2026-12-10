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

const forbidden = z
  .object({
    name: z.string().regex(/^[\w.-]+$/, "use letters, digits, '.', '_' or '-'"),
    severity: severity.default("error"),
    comment: z.string().optional(),
    from: z.object({ path: regex }).strict(),
    to: z
      .object({ path: regex.optional(), package: z.string().optional() })
      .strict()
      .refine((t) => (t.path === undefined) !== (t.package === undefined), "set exactly one of to.path or to.package"),
  })
  .strict();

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

export type DecisionConfig = { enabled: false } | EnabledDecisionConfig;

const RulesConfigSchema = z
  .object({
    /** Regexes over logical paths; matching files are neither indexed nor scanned. */
    exclude: z.array(regex).default([]),
    forbidden: z.array(forbidden).default([]),
    noCircular: z.object({ severity: severity.default("warning") }).strict().nullable().default({ severity: "warning" }),
    /** Ordered top to bottom: a file in a lower layer must not import a file in a higher one. */
    layers: z.array(z.object({ name: z.string(), path: regex }).strict()).default([]),
    layerSeverity: severity.default("error"),
    idempotency: z
      .object({
        enabled: z.boolean().default(true),
        severity: severity.default("error"),
        extraGuards: z.array(regex).default([]),
      })
      .strict()
      .default({ enabled: true, severity: "error", extraGuards: [] }),
    decision: decision.prefault({}),
    /** Extra side-effect and entry-point patterns, applied before the built-in catalog by the same matcher. */
    effects: z.array(effectRule).default([]),
    entryPoints: z.array(entryPointRule).default([]),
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
