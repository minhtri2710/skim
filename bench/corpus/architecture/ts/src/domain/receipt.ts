import { formatCents } from "../ui/format";
import { orderTotal, type Order } from "./order";

export function receiptLine(order: Order): string {
  return `${order.id}: ${formatCents(orderTotal(order))}`;
}
