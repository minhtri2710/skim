import { appendFileSync } from "node:fs";

export function record(from: string, to: string, amount: number): void {
  appendFileSync("journal.log", from + " " + to + " " + amount + "\n");
}

export function format(from: string, to: string, amount: number): string {
  return from + " -> " + to + ": " + amount;
}
