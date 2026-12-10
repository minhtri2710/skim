import sqlite3

from fastapi import FastAPI

app = FastAPI()
conn = sqlite3.connect("pay.db")


@app.post("/webhooks/stripe")
def stripe_webhook(event: dict):
    record_payment(event)
    return {"ok": True}


@app.get("/payments")
def list_payments():
    return conn.execute("SELECT id FROM payments").fetchall()


def record_payment(event):
    conn.execute("INSERT INTO payments (id, amount) VALUES (?, ?)", (event["id"], event["amount"]))
