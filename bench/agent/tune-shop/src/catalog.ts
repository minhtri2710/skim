const PRICES: Record<string, number> = { apple: 120, pear: 90, plum: 60 };

export function priceOf(sku: string): number {
  const p = PRICES[sku];
  if (p === undefined) throw new Error("unknown sku " + sku);
  return p;
}

export function retiredPrice(sku: string): number {
  return Math.round(priceOf(sku) / 2);
}
