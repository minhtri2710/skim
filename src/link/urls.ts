/** An outbound HTTP target: host null when it is not a literal (an env var or a parameter: any service may serve it). */
export interface HttpTarget {
  host: string | null;
  /** Normalized path template. */
  path: string;
}

/** A path segment holding a placeholder: ${x}, {x}, <x>, <int:x> or :x. */
const PARAM_SEGMENT = /\$\{|\{|<|^:\w/;

/** "/payments/:id/" and "/payments/{payment_id}" both become "/payments/{}"; query and fragment are dropped. */
export function normalizePath(path: string): string {
  const segments = path.split(/[?#]/)[0]!.split("/").filter((s) => s !== "");
  return `/${segments.map((s) => (PARAM_SEGMENT.test(s) ? "{}" : s)).join("/")}`;
}

function target(path: string, host: string | null): HttpTarget | null {
  const p = path.split(/[?#]/)[0] || "/";
  return /[\s"'`]/.test(p) ? null : { host, path: normalizePath(p) };
}

/**
 * Host and path of an http-out target as skim records it (literals, template strings and base-URL constants
 * resolved): "http://payments.internal/payments", "${process.env.PAYMENTS_URL}/payments/${id}", "/api/orders".
 * Null when the URL is not static enough to tell.
 */
export function parseHttpTarget(text: string): HttpTarget | null {
  const t = text.trim();
  const abs = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]*)(.*)$/i.exec(t);
  if (abs) return target(abs[2] || "/", /[${}<>]/.test(abs[1]!) || abs[1] === "" ? null : abs[1]!.toLowerCase());
  const lead = /^(\$\{[^}]*\}|\{[^}]*\})(\/.*)$/.exec(t);
  if (lead) return target(lead[2]!, null);
  return t.startsWith("/") ? target(t, null) : null;
}

/**
 * How specifically a route template matches a call path: the number of literal segments, or -1. A route
 * parameter matches any segment; a parameter in the call only matches a route parameter.
 */
export function matchPath(route: string, call: string): number {
  const r = route.split("/");
  const c = call.split("/");
  if (r.length !== c.length) return -1;
  let literal = 0;
  for (let i = 0; i < r.length; i++) {
    if (r[i] === "{}") continue;
    if (r[i] !== c[i]) return -1;
    if (r[i] !== "") literal++;
  }
  return literal;
}
