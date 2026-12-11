import express from "express";
import { Pool } from "pg";

const pool = new Pool({ host: "localhost", database: "app" });
const app = express();
app.use(express.json());

app.post("/webhooks/payments", async (req, res) => {
  const event = req.body as { id: string; amount: number };
  await pool.query("INSERT INTO payments (event_id, amount) VALUES ($1, $2)", [event.id, event.amount]);
  res.sendStatus(200);
});

app.post("/webhooks/refunds", async (req, res) => {
  const event = req.body as { id: string; amount: number };
  await pool.query("INSERT INTO refunds (event_id, amount) VALUES ($1, $2) ON CONFLICT (event_id) DO NOTHING", [event.id, event.amount]);
  res.sendStatus(200);
});

app.post("/webhooks/payouts", async (req, res) => {
  const event = req.body as { id: string; amount: number };
  const seen = await pool.query("SELECT 1 FROM payouts WHERE event_id = $1", [event.id]);
  if (seen.rowCount === 0) {
    await pool.query("INSERT INTO payouts (event_id, amount) VALUES ($1, $2)", [event.id, event.amount]);
  }
  res.sendStatus(200);
});

app.listen(3000);
