import type { Request, Response } from "express";
import { Pool } from "pg";
import { publishOrderCreated } from "./events";
import { charge } from "./payments";

const pool = new Pool();

export async function createOrder(req: Request, res: Response) {
  await pool.query("INSERT INTO audit_log (event) VALUES ($1)", ["order"]);
  await charge(req.body.id, req.body.total);
  await publishOrderCreated(req.body.id);
  return res.status(201).json({});
}
