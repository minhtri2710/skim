import { Pool } from "pg";
import { total, type Line } from "./cart";

const pool = new Pool();
const LIMIT = 100000;

export async function checkout(customer: string, lines: Line[], region: string): Promise<number> {
  const amount = total(lines, region);
  if (amount > LIMIT) {
    throw new Error("over the limit");
  }
  await pool.query("INSERT INTO orders (customer, amount) VALUES ($1, $2)", [customer, amount]);
  await fetch("https://mail.example.invalid/send", { method: "POST", body: customer });
  return amount;
}

export function preview(lines: Line[]): number {
  return total(lines, "de");
}
