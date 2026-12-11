import { mkdirSync, rmSync } from "node:fs";
import { dirname } from "node:path";

/** Per-run cap from the benchmark plan: a run past it is recorded as timed out. */
const RUN_TIMEOUT_MS = 10 * 60 * 1000;

export interface RunResult {
  command: string[];
  cwd: string;
  exit: number | null;
  signal: string | null;
  timedOut: boolean;
  wallMs: number;
  maxRssBytes: number | null;
  stdoutPath: string;
  stderrPath: string;
}

/**
 * Runs a command under /usr/bin/time -l with stdout and stderr in files. Wall time is measured here; peak RSS is
 * time's "maximum resident set size" (macOS: bytes, the largest single process among the command and its children).
 */
export async function run(command: string[], cwd: string, outBase: string, env: Record<string, string>): Promise<RunResult> {
  mkdirSync(dirname(outBase), { recursive: true });
  const stdoutPath = `${outBase}.out`;
  const stderrPath = `${outBase}.err`;
  // Bun.file as a spawn sink writes from offset 0 without truncating: a shorter rerun would leave stale bytes
  rmSync(stdoutPath, { force: true });
  rmSync(stderrPath, { force: true });
  const started = performance.now();
  const proc = Bun.spawn(["/usr/bin/time", "-l", ...command], {
    cwd,
    env,
    stdin: "ignore",
    stdout: Bun.file(stdoutPath),
    stderr: Bun.file(stderrPath),
    timeout: RUN_TIMEOUT_MS,
    killSignal: "SIGKILL",
  });
  await proc.exited;
  const wallMs = performance.now() - started;
  const stderr = await Bun.file(stderrPath).text();
  const rss = /(\d+)\s+maximum resident set size/.exec(stderr);
  return {
    command,
    cwd,
    exit: proc.exitCode,
    signal: proc.signalCode === null ? null : String(proc.signalCode),
    timedOut: proc.signalCode !== null && wallMs >= RUN_TIMEOUT_MS - 1000,
    wallMs: Math.round(wallMs),
    maxRssBytes: rss ? Number(rss[1]) : null,
    stdoutPath,
    stderrPath,
  };
}

export function median(values: number[]): number | null {
  if (values.length === 0) return null;
  const s = [...values].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[mid]! : Math.round((s[mid - 1]! + s[mid]!) / 2);
}
