import { priceOf } from "./catalog";
import { berechneSteuer } from "./steuer";

export interface Line {
  sku: string;
  qty: number;
}

export function subtotal(lines: Line[]): number {
  let sum = 0;
  for (const l of lines) {
    if (l.qty <= 0) continue;
    sum += priceOf(l.sku) * l.qty;
  }
  return sum;
}

export function total(lines: Line[], region: string): number {
  const s = subtotal(lines);
  return s + berechneSteuer(s, region);
}
