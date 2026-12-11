import { cpSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { decideFindings } from "../src/decide/decide.ts";
import { TERRAFORM_CAVEAT } from "../src/scan/iac.ts";
import { loadStatementGrammars, SourceView } from "../src/slice/source.ts";
import { open } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { redact } from "../src/scan/scan.ts";
import { FAKE, TRACKED_SECRET_FILES, UNTRACKED_SECRET_FILES, writeFiles } from "./support/fake-secrets.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "infra");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");
const GIT_ENV = { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };
const root = mkdtempSync(join(tmpdir(), "skim-scan-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

// secret-bearing files are generated, not committed; .env is force-added (most global gitignores ignore it)
cpSync(FIXTURE, root, { recursive: true });
writeFiles(root, TRACKED_SECRET_FILES);
for (const args of [["init", "-q"], ["add", "-A"], ["add", "-f", ".env"]]) Bun.spawnSync(["git", ...args], { cwd: root, env: GIT_ENV });
// written after git add: present on disk but untracked
writeFiles(root, UNTRACKED_SECRET_FILES);

function skim(args: string[]) {
  const r = Bun.spawnSync(["bun", CLI, "check", "--root", root, ...args], { cwd: root, stdout: "pipe", stderr: "pipe", env: GIT_ENV });
  return { code: r.exitCode, out: r.stdout.toString() };
}

const json = skim(["--json"]);
const findings = (JSON.parse(json.out) as { data: { findings: FindingFact[] } }).data.findings;
const where = (rule: string) => findings.filter((f) => f.ruleId === rule).map((f) => `${f.location.file}:${f.location.startLine}`).sort();

/** Every fake secret value written into the scanned copy, including the private key body. */
const SECRETS = Object.values(FAKE);
const AWS_KEY = FAKE.awsAccessKey;
const outputs = [json.out, skim([]).out, skim(["--format", "sarif"]).out, skim(["--format", "markdown"]).out];

describe("secret scanner", () => {
  test("each provider format is found once, at its line; near misses are not", () => {
    expect(where("secrets:aws-access-key")).toEqual(["config/aws.ts:2"]);
    expect(where("secrets:github-token")).toEqual(["config/tokens.ts:1"]);
    expect(where("secrets:gitlab-token")).toEqual(["config/tokens.ts:2"]);
    expect(where("secrets:slack-token")).toEqual(["config/tokens.ts:3"]);
    expect(where("secrets:stripe-key")).toEqual(["config/tokens.ts:4"]);
    expect(where("secrets:openai-key")).toEqual(["config/tokens.ts:5"]);
    expect(where("secrets:google-api-key")).toEqual(["config/tokens.ts:6"]);
    expect(where("secrets:jwt")).toEqual(["config/tokens.ts:8"]);
    // a PUBLIC KEY block and "AKIA-not-a-key" are not secrets
    expect(where("secrets:private-key")).toEqual(["config/deploy.pem:1"]);
  });

  test("generic assignments need entropy >= 3.5 and length >= 16; env lookups and allowed values are skipped", () => {
    // settings.py: line 1 high entropy; line 2 is "aaaa..." (entropy 0), line 3 reads the environment, line 4 is allow-listed
    expect(where("secrets:generic")).toEqual([".env.local:1", ".env:1", "config/not-secrets.py:5", "config/settings.py:1"]);
  });

  test("credential-named keys holding URLs, emails, file paths, placeholders, env var names or class names are not secrets; a URL with a password is", () => {
    expect(where("secrets:generic").filter((w) => w.startsWith("config/not-secrets.py") || w.startsWith("config/graph.json"))).toEqual(["config/not-secrets.py:5"]);
  });

  test("a committed .env is flagged; an untracked .env.local and the .env.example template are not", () => {
    expect(where("secrets:env-file")).toEqual([".env:1"]);
  });

  test("text, JSON and SARIF output never contain a full secret value, only 4 characters and the length", () => {
    expect(SECRETS.length).toBeGreaterThan(12);
    expect(SECRETS).toContain(AWS_KEY);
    for (const out of outputs) for (const s of SECRETS) expect(out.includes(s)).toBe(false);
    expect(json.out).toContain(redact(AWS_KEY));
    expect(redact(AWS_KEY)).toBe("AKIA...[20 chars]");
    expect(json.code).toBe(1);
  });

  test("the decision-model state of a secret finding holds only the redacted value", async () => {
    const states: string[] = [];
    const server = Bun.serve({
      port: 0,
      async fetch(req) {
        states.push(((await req.json()) as { state: string }).state);
        return Response.json({ answers: { real: { type: "noul", noul: 0.9 } } });
      },
    });
    const ws = loadWorkspace(root);
    const store = open(root);
    try {
      const secrets = findings.filter((f) => f.ruleId.startsWith("secrets:"));
      await decideFindings(secrets, store, ws, new SourceView(ws, await loadStatementGrammars()), {
        enabled: true,
        endpoint: `http://127.0.0.1:${server.port}`,
        model: "m",
        confirmAbove: 0.7,
        rejectBelow: 0.3,
        concurrency: 2,
        timeoutMs: 5000,
      });
    } finally {
      store.close();
      server.stop(true);
    }
    expect(states.length).toBeGreaterThan(5);
    for (const state of states) for (const s of SECRETS) expect(state.includes(s)).toBe(false);
  });
});

describe("IaC scanner", () => {
  test("Dockerfile: root user, latest base, ADD url, curl | sh and ENV secrets; a pinned multi-stage build with USER is clean", () => {
    expect(where("iac:docker-user-root")).toEqual(["docker/Dockerfile.root:2", "docker/Dockerfile:1"]);
    expect(where("iac:docker-latest")).toEqual(["docker/Dockerfile:1"]);
    expect(where("iac:docker-add-url")).toEqual(["docker/Dockerfile:3"]);
    expect(where("iac:docker-curl-pipe-sh")).toEqual(["docker/Dockerfile:4"]);
    expect(where("iac:docker-env-secret")).toEqual(["docker/Dockerfile:2"]);
    expect(findings.filter((f) => f.location.file === "docker/Dockerfile.safe")).toEqual([]);
  });

  test("docker-compose: privileged, host network and docker.sock on one service; the other service is clean", () => {
    expect(where("iac:compose-privileged")).toEqual(["compose/docker-compose.yml:4"]);
    expect(where("iac:compose-host-network")).toEqual(["compose/docker-compose.yml:5"]);
    expect(where("iac:compose-docker-sock")).toEqual(["compose/docker-compose.yml:7"]);
  });

  test("Kubernetes: every check fires on the bad workload; the hardened one and a ConfigMap are clean", () => {
    expect(where("iac:k8s-privileged")).toEqual(["k8s/bad.yaml:16"]);
    expect(where("iac:k8s-privilege-escalation")).toEqual(["k8s/bad.yaml:13"]);
    expect(where("iac:k8s-run-as-non-root")).toEqual(["k8s/bad.yaml:13"]);
    expect(where("iac:k8s-host-path")).toEqual(["k8s/bad.yaml:11"]);
    expect(where("iac:k8s-resource-limits")).toEqual(["k8s/bad.yaml:13"]);
    expect(where("iac:k8s-latest-image")).toEqual(["k8s/bad.yaml:14"]);
    expect(findings.filter((f) => f.location.file === "k8s/good.yaml")).toEqual([]);
  });

  test("Terraform heuristics: only the public ACL, open SSH, unencrypted DB and admin policy; with the caveat", () => {
    expect(where("iac:tf-public-s3")).toEqual(["tf/main.tf:3"]);
    expect(where("iac:tf-open-admin-port")).toEqual(["tf/main.tf:17"]);
    expect(where("iac:tf-unencrypted-storage")).toEqual(["tf/main.tf:34"]);
    expect(where("iac:tf-iam-wildcard")).toEqual(["tf/main.tf:43"]);
    const tf = findings.find((f) => f.ruleId === "iac:tf-iam-wildcard")!;
    expect((tf.evidence as { provenance: { source: string; confidence: number; detail: string } }).provenance).toEqual({ source: "scan", confidence: 0.7, detail: TERRAFORM_CAVEAT });
  });

  test("skim's own config excludes the fixture", () => {
    expect(readFileSync(join(import.meta.dir, "..", ".skim-rules.yaml"), "utf8")).toContain("^test/fixtures/");
  });
});
