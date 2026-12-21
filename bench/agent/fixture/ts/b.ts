import { dup as first } from "./a";

export function dup(): number {
  return 2;
}

export function both(): number {
  return first() + dup();
}
