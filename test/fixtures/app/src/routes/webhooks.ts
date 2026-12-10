import { Router, type Request, type Response } from "express";
import { prisma } from "../db";

interface StripeEvent {
  id: string;
  type: string;
  data: { id: string; amount: number };
}

export const webhooksRouter = Router();

webhooksRouter.post("/webhooks/stripe", async (req: Request, res: Response) => {
  const event = req.body as StripeEvent;
  const payment = { id: event.data.id, eventId: event.id, amountCents: event.data.amount };
  if (event.type === "payment_intent.succeeded") {
    await prisma.payment.create({ data: payment });
  }
  return res.status(200).send();
});

export async function handleRefund(req: Request, res: Response) {
  const event = req.body as StripeEvent;
  const refund = { id: event.data.id, eventId: event.id, amountCents: event.data.amount };
  await prisma.refund.upsert({ where: { eventId: event.id }, create: refund, update: {} });
  return res.status(200).send();
}

webhooksRouter.post("/webhooks/stripe/refunds", handleRefund);
