import { z } from "zod";

export function parseInput(raw: string): number {
  return z.coerce.number().parse(raw);
}
