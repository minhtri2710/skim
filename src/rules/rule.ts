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
