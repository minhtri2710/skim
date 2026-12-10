import { findOrder } from "../db";
import { describeCents } from "../util/money";

export async function renderOrder(id: string): Promise<string> {
  const order = await findOrder(id);
  if (!order) return "<p>not found</p>";
  return `<h1>Order ${order.id}</h1><p>${describeCents(order.totalCents)}</p>`;
}
