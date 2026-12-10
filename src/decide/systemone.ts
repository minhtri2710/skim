import { z } from "zod";

/** The question skim asks about every finding: P(the finding is a real problem). */
export interface SystemOneRequest {
  model: string;
  state: string;
  questions: { real: { type: "noul"; instructions: string } };
}

export interface SystemOneClient {
  /** Server root, e.g. http://127.0.0.1:8017. */
  endpoint: string;
  apiKey?: string;
  timeoutMs: number;
}

export class DecisionError extends Error {}

const BODY_LIMIT = 500;

const ResponseSchema = z.object({
  answers: z.object({
    real: z.object({ type: z.literal("noul"), noul: z.number().min(0).max(1) }),
  }),
});

function truncate(text: string): string {
  return text.length > BODY_LIMIT ? `${text.slice(0, BODY_LIMIT)}...` : text;
}

/** POST <endpoint>/v1/systemone; returns P(real). Any failure throws DecisionError, never a made-up answer. */
export async function askSystemOne(client: SystemOneClient, request: SystemOneRequest): Promise<number> {
  const url = `${client.endpoint.replace(/\/+$/, "")}/v1/systemone`;
  let res: Response;
  try {
    res = await fetch(url, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        ...(client.apiKey ? { authorization: `Bearer ${client.apiKey}` } : {}),
      },
      body: JSON.stringify(request),
      signal: AbortSignal.timeout(client.timeoutMs),
    });
  } catch (err) {
    throw new DecisionError(`decision request to ${url} failed: ${err instanceof Error ? err.message : String(err)}`);
  }
  const body = await res.text();
  if (!res.ok) throw new DecisionError(`decision endpoint ${url} answered ${res.status}: ${truncate(body)}`);
  let json: unknown;
  try {
    json = JSON.parse(body);
  } catch {
    throw new DecisionError(`decision endpoint ${url} returned a body that is not JSON: ${truncate(body)}`);
  }
  const parsed = ResponseSchema.safeParse(json);
  if (!parsed.success) {
    const issue = parsed.error.issues[0]!;
    throw new DecisionError(`decision endpoint ${url} returned an unexpected response (${issue.path.join(".") || "body"}: ${issue.message}): ${truncate(body)}`);
  }
  return parsed.data.answers.real.noul;
}
