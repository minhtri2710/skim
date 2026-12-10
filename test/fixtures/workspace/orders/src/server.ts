import express from "express";
import { createOrder } from "./orders";
import { startCaptureConsumer } from "./events";

const app = express();
app.post("/orders", createOrder);
app.listen(3000);
void startCaptureConsumer();
