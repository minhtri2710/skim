import type { EntryPointKind } from "../model.ts";

const UNSAFE_METHODS = new Set(["POST", "PUT", "PATCH", "DELETE", "ALL"]);
const WEBHOOK_PATH = /webhook|callback|hook/i;

/**
 * An HTTP route as an entry point: webhook when the path looks like one, retryable when the sender of
 * an unsafe method to a webhook path redelivers on failure.
 */
export function routeEntry(method: string, path: string): { kind: EntryPointKind; retryable: boolean; detail: string } {
  const upper = method.toUpperCase();
  const webhook = WEBHOOK_PATH.test(path);
  return { kind: webhook ? "webhook" : "http", retryable: webhook && UNSAFE_METHODS.has(upper), detail: `${upper} ${path}` };
}
