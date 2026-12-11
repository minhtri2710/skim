const orders = new Map<string, unknown>();

export function saveOrder(order: { id: string }): void {
  orders.set(order.id, order);
}
