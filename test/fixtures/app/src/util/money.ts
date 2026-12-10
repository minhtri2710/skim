import { formatAmount } from "./format";

export const CURRENCY = "EUR";

export function toCents(amount: number): number {
  return Math.round(amount * 100);
}

export function describeCents(cents: number): string {
  return formatAmount(cents / 100);
}
