import { CURRENCY } from "./money";

export function formatAmount(amount: number): string {
  return `${amount.toFixed(2)} ${CURRENCY}`;
}
