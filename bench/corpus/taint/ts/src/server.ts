import express from "express";
import { exec, execFile } from "node:child_process";
import { pool } from "./db";
import { archiveReport, archiveReportById } from "./reports";
import { findUserByName, findUserByNameSafe } from "./users";

const app = express();
app.use(express.json());

app.get("/users/search", async (req, res) => {
  const name = req.query.name as string;
  const result = await pool.query("SELECT id, email FROM users WHERE name = '" + name + "'");
  res.json(result.rows);
});

app.get("/users/search-safe", async (req, res) => {
  const name = req.query.name as string;
  const result = await pool.query("SELECT id, email FROM users WHERE name = $1", [name]);
  res.json(result.rows);
});

app.get("/users/lookup", async (req, res) => {
  res.json(await findUserByName(req.query.name as string));
});

app.get("/users/lookup-safe", async (req, res) => {
  res.json(await findUserByNameSafe(req.query.name as string));
});

app.get("/ping", (req, res) => {
  exec("ping -c 1 " + req.query.host, (err, stdout) => res.send(err ? "down" : stdout));
});

app.get("/ping-safe", (req, res) => {
  execFile("ping", ["-c", "1", String(req.query.host)], (err, stdout) => res.send(err ? "down" : stdout));
});

app.post("/reports/:name/archive", (req, res) => {
  archiveReport(req.params.name);
  res.sendStatus(202);
});

app.post("/reports/by-id/:id/archive", (req, res) => {
  archiveReportById(parseInt(req.params.id, 10));
  res.sendStatus(202);
});

app.listen(3000);
