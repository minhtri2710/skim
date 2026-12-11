import type { FindingFact } from "../model.ts";
import type { AssessedFinding } from "./assess.ts";
import { RULES, ruleFamily } from "./rule.ts";

const SARIF_SCHEMA = "https://docs.oasis-open.org/sarif/sarif/v2.1.0/errata01/os/schemas/sarif-schema-2.1.0.json";

type SarifFinding = FindingFact & Partial<Pick<AssessedFinding, "verdict" | "owner" | "risk" | "triage">>;

/**
 * SARIF 2.1.0 log for findings; ruleIds are the finding rule ids, with rule metadata from their family. Triaged
 * findings carry an external suppression, which code scanning shows as dismissed.
 */
export function toSarif(findings: readonly SarifFinding[], version: string): object {
  const ruleIds = [...new Set(findings.map((f) => f.ruleId))].sort();
  const index = new Map(ruleIds.map((id, i) => [id, i]));
  return {
    $schema: SARIF_SCHEMA,
    version: "2.1.0",
    runs: [
      {
        tool: {
          driver: {
            name: "skim",
            version,
            informationUri: "https://github.com/minhtri2710/skim",
            rules: ruleIds.map((id) => {
              const meta = RULES[ruleFamily(id)];
              return { id, name: meta.title, shortDescription: { text: meta.title }, fullDescription: { text: meta.description } };
            }),
          },
        },
        columnKind: "unicodeCodePoints",
        results: findings.map((f) => {
          const { verdict, owner, risk, triage } = f;
          return {
            ruleId: f.ruleId,
            ruleIndex: index.get(f.ruleId)!,
            level: f.severity,
            message: { text: f.message },
            locations: [
              {
                physicalLocation: {
                  artifactLocation: { uri: f.location.file, uriBaseId: "%SRCROOT%" },
                  region: { startLine: f.location.startLine, endLine: f.location.endLine },
                },
              },
            ],
            partialFingerprints: { "skimFindingId/v1": f.id },
            ...(triage ? { suppressions: [{ kind: "external", status: "accepted", justification: `${triage.status}${triage.note ? `: ${triage.note}` : ""}` }] } : {}),
            properties: {
              evidence: f.evidence,
              ...(verdict ? { verdict: { verdict: verdict.verdict, probability: verdict.probability, model: verdict.model } } : {}),
              ...(risk !== undefined ? { risk } : {}),
              ...(owner ? { owners: owner.owners } : {}),
            },
          };
        }),
      },
    ],
  };
}
