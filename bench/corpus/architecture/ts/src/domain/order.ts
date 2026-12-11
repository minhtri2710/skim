import { z } from "zod";
import { applyDiscount } from "./cart";
import { saveOrder } from "../infra/store";

export const OrderSchema = z.object({ id: z.string(), items: z.array(z.object({ sku: z.string(), cents: z.number() })) });
export type Order = z.infer<typeof OrderSchema>;

export function orderTotal(order: Order): number {
  return applyDiscount(order.items.reduce((sum, item) => sum + item.cents, 0));
}

export function placeOrder(order: Order): void {
  saveOrder(OrderSchema.parse(order));
}
