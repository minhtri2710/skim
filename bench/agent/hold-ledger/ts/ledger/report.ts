import { format } from "./journal";

export function 月次報告(rows: [string, string, number][]): string[] {
  const out: string[] = [];
  for (const [a, b, n] of rows) {
    out.push(format(a, b, n));
  }
  return out;
}
