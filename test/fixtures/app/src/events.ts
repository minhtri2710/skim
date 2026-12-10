import { Kafka } from "kafka-lite";

export const kafka = new Kafka({ clientId: "app", brokers: ["localhost:9092"] });
const producer = kafka.producer();

export async function publishOrderCreated(orderId: string, totalCents: number): Promise<void> {
  await producer.send({
    topic: "orders.created",
    messages: [{ key: orderId, value: JSON.stringify({ orderId, totalCents }) }],
  });
}
