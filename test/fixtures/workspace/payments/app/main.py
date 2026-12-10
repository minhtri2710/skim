import sqlite3

from fastapi import FastAPI
from kafka import KafkaProducer

app = FastAPI()
conn = sqlite3.connect("payments.db")
producer = KafkaProducer()


@app.post("/payments")
def create_payment(req: dict):
    conn.execute("INSERT INTO audit_log (event) VALUES (?)", ("payment",))
    producer.send("payments.captured", req)
    return {"ok": True}
