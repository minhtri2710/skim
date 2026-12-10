import { Router, type Request, type Response } from "express";
import { notifier } from "../clients/notify";
import { saveOrder } from "../db";
import { totalCents, type LineItem } from "../domain/pricing";
import { publishOrderCreated } from "../events";

export const ordersRouter = Router();

ordersRouter.post("/orders", async (req: Request, res: Response) => {
  const items: LineItem[] = req.body.items;
  const customerId: string = req.body.customerId;
  if (items.length === 0) {
    return res.status(400).json({ error: "empty order" });
  }
  const order = { id: crypto.randomUUID(), customerId, totalCents: totalCents(items) };
  await saveOrder(order);
  await publishOrderCreated(order.id, order.totalCents);
  await notifier.notify(customerId, "order received");
  return res.status(201).json(order);
});
