import { pool } from "../db";
import { kafka } from "../events";

export async function startPaymentConsumer(): Promise<void> {
  const consumer = kafka.consumer({ groupId: "ledger" });
  await consumer.subscribe({ topic: "payments.captured" });
  await consumer.run({
    eachMessage: async ({ message }) => {
      const captured = JSON.parse(message.value ?? "{}") as { paymentId: string; amountCents: number };
      await pool.query("INSERT INTO ledger_entries (payment_id, amount_cents) VALUES ($1, $2)", [
        captured.paymentId,
        captured.amountCents,
      ]);
    },
  });
}
