// the payments base URL comes from the environment; the literal is a local default
const PAYMENTS_URL = process.env.PAYMENTS_URL ?? "http://payments.internal";

export async function charge(orderId: string, cents: number): Promise<void> {
  await fetch(`${PAYMENTS_URL}/payments`, { method: "POST", body: JSON.stringify({ orderId, cents }) });
}

export async function refund(paymentId: string): Promise<void> {
  await fetch(`http://payments.internal/payments/${paymentId}/refund`, { method: "POST" });
}

export async function captureV2(paymentId: string): Promise<void> {
  await fetch(`http://payments.internal/v2/captures/${paymentId}`, { method: "POST" });
}
