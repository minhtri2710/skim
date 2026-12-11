import { MAX_DISCOUNT } from "./cart";

export function discountRate(cents: number): number {
  return Math.min(MAX_DISCOUNT, cents > 10000 ? 0.1 : 0);
}
