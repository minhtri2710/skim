export class Account {
  constructor(
    public id: string,
    public balance: number,
  ) {}

  deposit(amount: number): void {
    if (amount <= 0) throw new Error("bad amount");
    this.balance += amount;
  }

  withdraw(amount: number): void {
    if (amount > this.balance) {
      throw new Error("insufficient funds");
    }
    this.balance -= amount;
  }
}
