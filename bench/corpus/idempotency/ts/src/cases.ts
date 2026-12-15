import { randomUUID } from "node:crypto";
import express from "express";
import { Kafka } from "kafkajs";
import { Pool } from "pg";

const pool = new Pool({ host: "localhost", database: "app" });
const producer = new Kafka({ clientId: "cases", brokers: ["localhost:9092"] }).producer();
export const cases = express.Router();

type Evt = { id: string; user: string; amount: number };

// a check on another value: the user exists, nothing says this event was handled
cases.post("/webhooks/unkeyed", async (req, res) => {
  const evt = req.body as Evt;
  const user = await pool.query("SELECT 1 FROM users WHERE id = $1", [evt.user]);
  if (user.rowCount === 0) return res.sendStatus(404);
  await pool.query("INSERT INTO credits (event_id, amount) VALUES ($1, $2)", [evt.id, evt.amount]);
  return res.sendStatus(200);
});

// the duplicate check runs after the write it should prevent
cases.post("/webhooks/late-check", async (req, res) => {
  const evt = req.body as Evt;
  await pool.query("INSERT INTO debits (event_id, amount) VALUES ($1, $2)", [evt.id, evt.amount]);
  const seen = await pool.query("SELECT count(*) AS n FROM debits WHERE event_id = $1", [evt.id]);
  if (seen.rows[0].n > 1) return res.sendStatus(409);
  return res.sendStatus(200);
});

// a transaction makes the attempt atomic; a redelivery after COMMIT still inserts again
cases.post("/webhooks/tx-only", async (req, res) => {
  const evt = req.body as Evt;
  const client = await pool.connect();
  await client.query("BEGIN");
  await client.query("INSERT INTO transfers (event_id, amount) VALUES ($1, $2)", [evt.id, evt.amount]);
  await client.query("COMMIT");
  client.release();
  return res.sendStatus(200);
});

// inbox: the claim and the write commit together; a redelivery finds the claim and stops
cases.post("/webhooks/inbox", async (req, res) => {
  const evt = req.body as Evt;
  const client = await pool.connect();
  try {
    await client.query("BEGIN");
    const claim = await client.query("INSERT INTO inbox (event_id) VALUES ($1) ON CONFLICT DO NOTHING", [evt.id]);
    if (claim.rowCount === 0) {
      await client.query("ROLLBACK");
      return res.sendStatus(200);
    }
    await client.query("INSERT INTO ledger (event_id, amount) VALUES ($1, $2)", [evt.id, evt.amount]);
    await client.query("COMMIT");
  } finally {
    client.release();
  }
  return res.sendStatus(200);
});

// the claim commits before the publish: a crash between them drops the message, the redelivery is deduplicated
cases.post("/webhooks/claim-then-publish", async (req, res) => {
  const evt = req.body as Evt;
  const claim = await pool.query("INSERT INTO inbox (event_id) VALUES ($1) ON CONFLICT DO NOTHING", [evt.id]);
  if (claim.rowCount === 0) return res.sendStatus(200);
  await producer.send({ topic: "credits.granted", messages: [{ key: evt.id, value: String(evt.amount) }] });
  return res.sendStatus(200);
});

// mark after the effect: a crash between the publish and the mark repeats the publish on redelivery
cases.post("/webhooks/mark-after", async (req, res) => {
  const evt = req.body as Evt;
  const done = await pool.query("SELECT 1 FROM processed WHERE event_id = $1", [evt.id]);
  if (done.rowCount) return res.sendStatus(200);
  await producer.send({ topic: "refunds.issued", messages: [{ key: evt.id, value: String(evt.amount) }] });
  await pool.query("INSERT INTO processed (event_id) VALUES ($1)", [evt.id]);
  return res.sendStatus(200);
});

// a key made per delivery is a different key on every retry
cases.post("/webhooks/fresh-key", async (req, res) => {
  const evt = req.body as Evt;
  const idempotencyKey = randomUUID();
  await pool.query("INSERT INTO grants (idempotency_key, amount) VALUES ($1, $2)", [idempotencyKey, evt.amount]);
  return res.sendStatus(200);
});

// an upsert of another table earlier on the path decides nothing about this write
cases.post("/webhooks/unrelated-upsert", async (req, res) => {
  const evt = req.body as Evt;
  await pool.query("INSERT INTO audit (event_id) VALUES ($1) ON CONFLICT DO NOTHING", [evt.id]);
  await pool.query("INSERT INTO bonuses (event_id, amount) VALUES ($1, $2)", [evt.id, evt.amount]);
  return res.sendStatus(200);
});

// an http call inside the claim's transaction: a rollback undoes the claim, not the call, and the retry calls again
cases.post("/webhooks/call-in-tx", async (req, res) => {
  const evt = req.body as Evt;
  const client = await pool.connect();
  try {
    await client.query("BEGIN");
    const claim = await client.query("INSERT INTO inbox (event_id) VALUES ($1) ON CONFLICT DO NOTHING", [evt.id]);
    if (claim.rowCount === 0) return res.sendStatus(200);
    await fetch("https://payouts.example.com/v1/payouts", { method: "POST", body: JSON.stringify({ id: evt.id }) });
    await client.query("COMMIT");
  } catch (err) {
    await client.query("ROLLBACK");
    throw err;
  } finally {
    client.release();
  }
  return res.sendStatus(200);
});

// outbox: the processed mark, the write and the outgoing message commit together; a redelivery finds the mark
cases.post("/webhooks/outbox", async (req, res) => {
  const evt = req.body as Evt;
  const client = await pool.connect();
  try {
    await client.query("BEGIN");
    const done = await client.query("SELECT 1 FROM processed WHERE event_id = $1 FOR UPDATE", [evt.id]);
    if (done.rowCount) {
      await client.query("ROLLBACK");
      return res.sendStatus(200);
    }
    await client.query("INSERT INTO payouts (event_id, amount) VALUES ($1, $2)", [evt.id, evt.amount]);
    await client.query("INSERT INTO processed (event_id) VALUES ($1)", [evt.id]);
    await client.query("COMMIT");
  } finally {
    client.release();
  }
  return res.sendStatus(200);
});

// a consumer is redelivered after a crash before its offset commits: the insert repeats
export async function startCases(): Promise<void> {
  const consumer = new Kafka({ clientId: "cases", brokers: ["localhost:9092"] }).consumer({ groupId: "cases" });
  await consumer.run({
    eachMessage: async ({ message }) => {
      const evt = JSON.parse(String(message.value)) as Evt;
      await pool.query("INSERT INTO deposits (event_id, amount) VALUES ($1, $2)", [evt.id, evt.amount]);
    },
  });
}

// the sender's idempotency key is the primary key: a redelivery conflicts instead of inserting twice
cases.post("/webhooks/header-key", async (req, res) => {
  const key = req.header("Idempotency-Key") ?? "";
  await pool.query("INSERT INTO rebates (id, amount) VALUES ($1, $2)", [key, (req.body as Evt).amount]);
  return res.sendStatus(200);
});
