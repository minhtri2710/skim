import { Kafka } from "kafka-lite";

const kafka = new Kafka({ clientId: "orders", brokers: ["kafka:9092"] });
const producer = kafka.producer();

export async function publishOrderCreated(orderId: string): Promise<void> {
  await producer.send({ topic: "orders.created", messages: [{ key: orderId, value: orderId }] });
}

export async function startCaptureConsumer(): Promise<void> {
  const consumer = kafka.consumer({ groupId: "orders" });
  await consumer.subscribe({ topic: "payments.captured" });
  await consumer.run({
    eachMessage: async ({ message }) => {
      console.log("captured", message.value);
    },
  });
}
