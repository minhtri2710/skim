import { orderTotal, type Order } from "../domain/order";
import { formatCents } from "./format";

export function renderOrderPage(order: Order): string {
  return `<h1>Order ${order.id}</h1><p>${formatCents(orderTotal(order))}</p>`;
}
