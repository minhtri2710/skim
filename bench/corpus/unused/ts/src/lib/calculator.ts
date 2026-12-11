export class Calculator {
  private values: number[] = [];

  push(value: number): void {
    this.values.push(value);
  }

  total(): number {
    return this.values.reduce((sum, v) => sum + v, 0);
  }

  reset(): void {
    this.values = [];
  }
}
