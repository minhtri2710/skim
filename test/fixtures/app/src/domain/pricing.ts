import { toCents } from "../util/money";

export interface LineItem {
  sku: string;
  quantity: number;
  unitPrice: number;
}

const VAT_RATE = 0.2;

export function subtotal(items: LineItem[]): number {
  return items.reduce((sum, item) => sum + item.quantity * item.unitPrice, 0);
}

export function totalCents(items: LineItem[]): number {
  const net = subtotal(items);
  return toCents(net * (1 + VAT_RATE));
}
