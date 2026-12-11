import { pool } from "./db";

export async function findUserByName(name: string) {
  return runUserQuery(buildUserQuery(name));
}

function buildUserQuery(name: string): string {
  return `SELECT id, email FROM users WHERE name = '${name}'`;
}

async function runUserQuery(sql: string) {
  const result = await pool.query(sql);
  return result.rows;
}

export async function findUserByNameSafe(name: string) {
  return runParamQuery("SELECT id, email FROM users WHERE name = $1", [name]);
}

async function runParamQuery(sql: string, params: unknown[]) {
  const result = await pool.query(sql, params);
  return result.rows;
}
