import express from "express";
import { startPaymentConsumer } from "./consumers/payment";
import { ordersRouter } from "./routes/orders";
import { webhooksRouter } from "./routes/webhooks";

const app = express();
app.use(ordersRouter);
app.use(webhooksRouter);
app.listen(3000);
void startPaymentConsumer();
