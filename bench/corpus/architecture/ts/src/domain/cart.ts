import { discountRate } from "./discount";

export function applyDiscount(cents: number): number {
  return Math.round(cents * (1 - discountRate(cents)));
}

export const MAX_DISCOUNT = 0.5;
