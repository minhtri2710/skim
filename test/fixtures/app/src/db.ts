import { Pool } from "pg";
import { PrismaClient, type Order } from "prisma-lite";

export const prisma = new PrismaClient();
export const pool = new Pool({ connectionString: "postgres://localhost/app" });

export async function saveOrder(order: Order): Promise<Order> {
  return prisma.order.create({ data: order });
}

export async function findOrder(id: string): Promise<Order | null> {
  return prisma.order.findUnique({ where: { id } });
}
