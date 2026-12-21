import { Account } from "./accounts";
import { record } from "./journal";

export function transfer(from: Account, to: Account, amount: number): void {
  from.withdraw(amount);
  to.deposit(amount);
  record(from.id, to.id, amount);
}

export function refundTransfer(from: Account, to: Account, amount: number): void {
  transfer(to, from, amount);
}
