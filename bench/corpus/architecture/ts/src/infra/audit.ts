import { receiptLine } from "../domain/receipt";

export function auditOrder(order: Parameters<typeof receiptLine>[0]): string {
  return `audit ${receiptLine(order)}`;
}
