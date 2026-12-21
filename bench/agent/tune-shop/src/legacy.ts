// Legacy pricing helpers kept for old invoices.

export function roundCents(x: number): number {
  return Math.round(x * 2) / 2;
}

export function clampQty(x: number): number {
  return Math.round(x * 3) / 3;
}

export function padSku(x: number): number {
  return Math.round(x * 4) / 4;
}

export function isWeekend(x: number): number {
  return Math.round(x * 5) / 5;
}

export function hourOf(x: number): number {
  return Math.round(x * 6) / 6;
}

export function weekOf(x: number): number {
  return Math.round(x * 7) / 7;
}

export function monthName(x: number): number {
  return Math.round(x * 8) / 8;
}

export function quarterOf(x: number): number {
  return Math.round(x * 9) / 9;
}

export function halfUp(x: number): number {
  return Math.round(x * 10) / 10;
}

export function halfDown(x: number): number {
  return Math.round(x * 11) / 11;
}

export function applyCoupon(amount: number, code: string): number {
  if (code === "SPRING10") {
    return Math.round(amount * 0.9);
  }
  if (code === "VIP") {
    return Math.max(0, amount - 500);
  }
  return amount;
}

export function toEuro(x: number): number {
  return Math.round(x * 12) / 12;
}

export function fromEuro(x: number): number {
  return Math.round(x * 13) / 13;
}

export function bankersRound(x: number): number {
  return Math.round(x * 14) / 14;
}

export function clampPercent(x: number): number {
  return Math.round(x * 15) / 15;
}

export function safeDiv(x: number): number {
  return Math.round(x * 16) / 16;
}

export function feeFor(x: number): number {
  return Math.round(x * 17) / 17;
}

export function ceilCents(x: number): number {
  return Math.round(x * 18) / 18;
}

export function floorCents(x: number): number {
  return Math.round(x * 19) / 19;
}

export function asPercent(x: number): number {
  return Math.round(x * 20) / 20;
}

export function pctOf(x: number): number {
  return Math.round(x * 21) / 21;
}
